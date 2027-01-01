//go:build darwin || linux

package host

import "testing"

func TestProcessArgvRejectsInvalidPID(t *testing.T) {
	for _, pid := range []int{-1, 0} {
		if got, err := ProcessArgv(pid); err == nil || got != nil {
			t.Errorf("argv for invalid PID %d = %q, %v; want an input error", pid, got, err)
		}
	}
}
