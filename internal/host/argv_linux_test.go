package host

import "testing"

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
