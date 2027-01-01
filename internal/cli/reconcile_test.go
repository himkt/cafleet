package cli

import (
	"os"
	"testing"
)

func TestInputCLIReconcileParsesRequiredEvidenceAndDisposition(t *testing.T) {
	fixture := cliFixture{root: t.TempDir()}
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
			checkCLI(t, processObservation{Status: 2, Stderr: tc.stderr}, args...)
		})
	}
	if _, err := os.Stat(fixture.path("missing")); !os.IsNotExist(err) {
		t.Fatalf("invalid arguments created or inspected the wrong database: %v", err)
	}
}
