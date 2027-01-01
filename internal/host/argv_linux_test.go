package host

import (
	"context"
	"errors"
	"os"
	"syscall"
	"testing"
	"time"
)

func TestParseNSpidNested(t *testing.T) {
	for _, tc := range []struct {
		name, status string
		nested       bool
		wantError    string
	}{
		{"nested", "Name:\tcafleet\nNSpid:\t4242\t17\nPPid:\t1\n", true, ""},
		{"single", "NSpid:\t17\n", false, ""},
		{"absent", "Name:\tcafleet\nNStgid:\t4242\t17\n", false, ""},
		{"empty", "NSpid:\t\n", false, ""},
		{"malformed", "NSpid:\t4242 nope\n", false, "malformed /proc/self/status NSpid line: NSpid:\t4242 nope"},
		{"overflow", "NSpid:\t9223372036854775808\n", false, "malformed /proc/self/status NSpid line: NSpid:\t9223372036854775808"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			got, err := parseNSpidNested(tc.status)
			if tc.wantError != "" {
				if err == nil || err.Error() != tc.wantError {
					t.Fatalf("error = %v, want %q", err, tc.wantError)
				}
				return
			}
			if err != nil || got != tc.nested {
				t.Fatalf("nested = %t, %v; want %t", got, err, tc.nested)
			}
		})
	}
}

func TestNestedPIDNamespacePrivateLinuxChild(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	cmd := reexecHostTest(t, ctx, "TestHostArgvNamespaceHelper", "CAFLEET_TEST_HOST_NAMESPACE_MODE=new-pid-namespace")
	cmd.SysProcAttr = &syscall.SysProcAttr{
		Cloneflags:  syscall.CLONE_NEWUSER | syscall.CLONE_NEWPID,
		UidMappings: []syscall.SysProcIDMap{{ContainerID: 0, HostID: os.Getuid(), Size: 1}},
		GidMappings: []syscall.SysProcIDMap{{ContainerID: 0, HostID: os.Getgid(), Size: 1}},
	}
	output, err := cmd.CombinedOutput()
	if errors.Is(err, syscall.EPERM) || errors.Is(err, syscall.EACCES) || errors.Is(err, syscall.ENOSYS) || errors.Is(err, syscall.EINVAL) {
		t.Skipf("host cannot create private user and PID namespaces: %v", err)
	}
	if err != nil || string(output) != "true\n" {
		t.Fatalf("nested namespace child = %q, %v; want true", output, err)
	}
}
