//go:build darwin || linux

package lifecycle

import (
	"strings"
	"testing"

	"github.com/himkt/cafleet/internal/broker"
)

func TestValidateRecoveryCompletionFencesStableIdentityAndOwnerAdvance(t *testing.T) {
	expected := broker.RunRecord{
		RunID: 21, MemberID: 12, FleetID: 1, DirectorMemberID: 11,
		Backend: "codex", LaunchNonce: strings.Repeat("a", 64), Status: "running", OwnerEpoch: 2,
		OwnerKind: "runner", OwnerPID: 1003, OwnerStartIdentity: "prior-runner",
	}
	for _, tc := range []struct {
		name   string
		valid  bool
		mutate func(*RecoveryCompletion)
	}{
		{"same owner with settled status", true, func(c *RecoveryCompletion) {
			c.Run.Status, c.Report.Status = "exited", "exited"
		}},
		{"single reconciler advance", true, func(c *RecoveryCompletion) {
			c.Run.OwnerEpoch, c.Run.OwnerKind, c.Run.OwnerPID, c.Run.OwnerStartIdentity = 3, "reconciler", 1004, "recovery"
		}},
		{"epoch gap", false, func(c *RecoveryCompletion) {
			c.Run.OwnerEpoch, c.Run.OwnerKind = 4, "reconciler"
		}},
		{"wrong owner kind", false, func(c *RecoveryCompletion) { c.Run.OwnerEpoch++ }},
		{"different launch nonce", false, func(c *RecoveryCompletion) { c.Run.LaunchNonce = strings.Repeat("b", 64) }},
		{"different child generation", false, func(c *RecoveryCompletion) {
			pid, start := int64(1005), "replacement-child"
			c.Run.ChildPID, c.Run.ChildStartIdentity = &pid, &start
		}},
		{"mismatched report member", false, func(c *RecoveryCompletion) { c.Report.MemberID++ }},
		{"mismatched report status", false, func(c *RecoveryCompletion) { c.Report.Status = "lost" }},
	} {
		t.Run(tc.name, func(t *testing.T) {
			result := RecoveryCompletion{
				Run: expected, Report: RecoveryReport{RunID: expected.RunID, MemberID: expected.MemberID, Status: expected.Status},
			}
			tc.mutate(&result)
			if err := ValidateRecoveryCompletion(expected, result); (err == nil) != tc.valid {
				t.Fatalf("completion verdict=%v, want accepted=%t", err, tc.valid)
			}
		})
	}
}
