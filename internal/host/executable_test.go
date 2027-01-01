//go:build darwin || linux

package host

import (
	"strconv"
	"testing"
)

func TestProcessExecutableRejectsInvalidPID(t *testing.T) {
	pids := []int{0, -1}
	if strconv.IntSize == 64 {
		overflow := int64(1) << 31
		pids = append(pids, int(overflow))
	}
	for _, pid := range pids {
		t.Run(strconv.Itoa(pid), func(t *testing.T) {
			if path, same, err := ProcessExecutable(pid); path != "" || same || err == nil {
				t.Fatalf("invalid pid %d returned executable %q, same=%v, err=%v", pid, path, same, err)
			}
		})
	}
}
