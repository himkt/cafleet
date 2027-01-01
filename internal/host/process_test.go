//go:build darwin || linux

package host

import "testing"

func TestProcessInspectionRejectsUnrepresentablePID(t *testing.T) {
	pid := int(1) << 31
	if info, err := InspectProcess(pid); info != nil || err == nil {
		t.Fatalf("inspect out-of-range pid %d: %+v, %v", pid, info, err)
	}
	identity := ProcessIdentity{PID: pid, StartIdentity: "unknown"}
	if matches, err := identity.Matches(); matches || err == nil {
		t.Fatalf("match out-of-range pid %d: %v, %v", pid, matches, err)
	}
}
