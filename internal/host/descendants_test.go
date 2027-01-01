//go:build darwin || linux

package host

import (
	"slices"
	"testing"
	"time"
)

func TestRecoverDescendantsWithoutRecordedChildCompletes(t *testing.T) {
	now := time.Now()
	outcome, err := RecoverDescendants(nil, now, now)
	descendantsTestOutcome(t, outcome, err, true, "")
}

func TestLiveProcessGroupMembersRequiresPositiveGroup(t *testing.T) {
	for _, pid := range []int{-1, 0} {
		if got, err := LiveProcessGroupMembers(pid); err == nil || len(got) != 0 {
			t.Errorf("invalid group %d returned %v, %v; want validation error", pid, got, err)
		}
	}
}

func descendantsTestOutcome(t *testing.T, outcome DescendantRecovery, err error, complete bool, diagnostic string) {
	t.Helper()
	var want []string
	if diagnostic != "" {
		want = []string{diagnostic}
	}
	if err != nil || outcome.Complete != complete || !slices.Equal(outcome.Diagnostics, want) {
		t.Fatalf("recovery outcome = %+v, %v; want complete=%t diagnostics=%q", outcome, err, complete, want)
	}
}
