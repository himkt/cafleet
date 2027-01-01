package cli

import (
	"fmt"
	"os"
	"strings"
	"testing"

	"github.com/ncruces/go-sqlite3"
)

func TestInputCLIReconcileParsesRequiredEvidenceAndDisposition(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		const hint = "\n\nFor more information, try '--help'.\n"
		const arguments = "--from-member-id <DIRECTOR_MEMBER_ID> --disposition <DISPOSITION> --evidence-ref <EVIDENCE_REF> <INPUT_ID>"
		const usage = "\n\nUsage: cafleet input reconcile " + arguments
		const optionalUsage = "\n\nUsage: cafleet input reconcile [OPTIONS] " + arguments
		for _, tc := range []struct {
			name, stderr string
			args         []string
		}{
			{"invalid input ID precedes database selection", "error: invalid value '0' for '<INPUT_ID>': a positive assigned ID is required" + hint, []string{"0", "--from-member-id", "1", "--disposition", "submitted", "--evidence-ref", "audit"}},
			{"nonpositive Director ID", "error: invalid value '0' for '--from-member-id <DIRECTOR_MEMBER_ID>': 0 is not in 1..9223372036854775807" + hint, []string{"74", "--from-member-id", "0", "--disposition", "submitted", "--evidence-ref", "audit"}},
			{"stored spelling is not a CLI value", "error: invalid value 'not_submitted' for '--disposition <DISPOSITION>' (possible values: submitted, not-submitted, abandoned-uncertain)" + hint, []string{"74", "--from-member-id", "1", "--disposition", "not_submitted", "--evidence-ref", "audit"}},
			{"blank evidence", "error: invalid value '   ' for '--evidence-ref <EVIDENCE_REF>': a nonempty evidence reference is required" + hint, []string{"74", "--from-member-id", "1", "--disposition", "submitted", "--evidence-ref", "   "}},
			{"missing disposition and evidence", "error: the following required arguments were not provided: --disposition <DISPOSITION>, --evidence-ref <EVIDENCE_REF>" + usage + hint, []string{"74", "--from-member-id", "1"}},
			{"missing Director ID", "error: the following required arguments were not provided: --from-member-id <DIRECTOR_MEMBER_ID>" + usage + hint, []string{"74", "--disposition", "submitted", "--evidence-ref", "audit"}},
			{"repeated evidence flag", "error: the argument '--evidence-ref <EVIDENCE_REF>' cannot be used multiple times" + optionalUsage + hint, []string{"74", "--from-member-id", "1", "--disposition", "submitted", "--evidence-ref", "audit", "--evidence-ref", "other"}},
		} {
			t.Run(tc.name, func(t *testing.T) {
				args := append([]string{"--database-url", fixture.url("missing"), "input", "reconcile"}, tc.args...)
				fixture.check(t, processObservation{Status: 2, Stderr: tc.stderr}, args...)
			})
		}
		if _, err := os.Stat(fixture.path("missing")); !os.IsNotExist(err) {
			t.Fatalf("invalid arguments created or inspected the wrong database: %v", err)
		}
	})
}

func TestInputCLIReconcileRendersDurableSettledReplay(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		url, conn := seedInputReconcileCLI(t, fixture)
		for _, tc := range []struct {
			id                               int
			flag, stored, status, diagnostic string
		}{
			{74, "submitted", "submitted", "submitted", "NULL"},
			{75, "not-submitted", "not_submitted", "not_submitted", "NULL"},
			{76, "abandoned-uncertain", "abandoned_uncertain", "uncertain", "'write_failed'"},
		} {
			t.Run(tc.flag, func(t *testing.T) {
				stop := "null"
				if tc.diagnostic != "NULL" {
					stop = `"write_failed"`
				}
				row := inputShowCLICase{
					id: tc.id, key: "original " + tc.flag, kind: "exec", state: "settled", disposition: tc.stored,
					storedFields: sqlite3.Quote(tc.stored) + "," + sqlite3.Quote(inputCLIEvidence) + ",'profile',NULL,NULL,NULL," + tc.diagnostic,
					jsonTail:     fmt.Sprintf(`"disposition":%q,"evidence_ref":%q,"delivery":{"status":%q,"method":"profile","reason":null},"deferred_at":null,"defer_reason":null,"stop_cause":%s`, tc.stored, inputCLIEvidence, tc.status, stop),
				}
				row.seed(t, conn)
				scratch := setupFixture{sandbox: fixture.paritySandbox}
				before := setupTree(t, scratch, false)
				args := []string{"input", "reconcile", fmt.Sprint(tc.id), "--from-member-id=1", "--disposition", tc.flag, "--evidence-ref", "ignored retry\nreference"}
				fixture.check(t, processObservation{Stdout: row.text()}, append([]string{"--database-url", url}, args...)...)
				fixture.check(t, processObservation{Stdout: row.json()}, append(append([]string{"--database-url", fixture.url("missing")}, args...), "--database-url", url, "--json")...)
				assertSetupTree(t, setupTree(t, scratch, false), before)
			})
		}
	})
}

func TestInputCLIReconcileRejectsAuthorityAndConflictingDisposition(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		url, conn := seedInputReconcileCLI(t, fixture)
		const key = "op \"from pane\""
		row := inputShowCLICase{id: 74, key: key, kind: "exec", state: "settled",
			storedFields: "'submitted','audit:original','profile',NULL,NULL,NULL,NULL"}
		row.seed(t, conn)
		scratch := setupFixture{sandbox: fixture.paritySandbox}
		before := setupTree(t, scratch, false)
		for _, tc := range []struct{ name, id, director, disposition, stderr string }{
			{"ordinary member cannot reconcile", "74", "2", "submitted", "Error: 'cafleet input reconcile' is a Director-only command and member 2 is not the root Director of fleet 1; send the request to your Director.\n"},
			{"different settled disposition", "74", "1", "not-submitted", fmt.Sprintf("Error: settled input disposition changed\nrun_id=31 input_id=74 operation_key=%q\n", key)},
			{"unknown receipt", "99", "1", "submitted", "Error: Input 99 not found\ninput_id=99\n"},
		} {
			t.Run(tc.name, func(t *testing.T) {
				fixture.check(t, processObservation{Status: 1, Stderr: tc.stderr}, "--database-url", url,
					"input", "reconcile", tc.id, "--from-member-id", tc.director, "--disposition", tc.disposition, "--evidence-ref", "audit:new", "--json")
			})
		}
		assertSetupTree(t, setupTree(t, scratch, false), before)
	})
}

func TestInputCLIReconcileChecksLiveEvidenceWithoutChangingReceipt(t *testing.T) {
	withBrokerCLI(t, func(t *testing.T, fixture brokerCLI) {
		url, conn := seedInputReconcileCLI(t, fixture)
		const key = "stopped input"
		row := inputShowCLICase{id: 74, key: key, kind: "exec", state: "uncertain", storedFields: "NULL,NULL,'profile',NULL,NULL,NULL,'write_failed'"}
		row.seed(t, conn)
		scratch := setupFixture{sandbox: fixture.paritySandbox}
		before := setupTree(t, scratch, false)
		context := fmt.Sprintf("\nrun_id=31 input_id=74 operation_key=%q\n", key)
		const evidenceError = "Error: a nonblank evidence reference of 1-2048 UTF-8 bytes without control characters is required"
		for _, tc := range []struct {
			name, evidence, message string
			status                  int
		}{
			{"control character", "audit\nunsafe", evidenceError, 2},
			{"over byte limit", strings.Repeat("雪", 683), evidenceError, 2},
			{"no live target", "audit:valid", "Error: receipt reconciliation requires the member's live runner; the input stays uncertain", 1},
		} {
			t.Run(tc.name, func(t *testing.T) {
				fixture.check(t, processObservation{Status: tc.status, Stderr: tc.message + context}, "--database-url", url,
					"input", "reconcile", "74", "--from-member-id", "1", "--disposition", "abandoned-uncertain", "--evidence-ref", tc.evidence)
			})
		}
		assertSetupTree(t, setupTree(t, scratch, false), before)
	})
}

func seedInputReconcileCLI(t *testing.T, fixture brokerCLI) (string, *sqlite3.Conn) {
	t.Helper()
	url, conn := seedInputShowCLI(t, fixture)
	execBrokerSQL(t, conn, "UPDATE fleets SET deleted_at=NULL WHERE fleet_id=1; UPDATE members SET status='active' WHERE member_id=1;")
	return url, conn
}
