package cli

import "testing"

const doctorUsage = "\n\nUsage: cafleet doctor [OPTIONS]"
const doctorHelpHint = "\n\nFor more information, try '--help'.\n"

type doctorInvocation struct {
	name string
	args []string
	want processObservation
}

var doctorParseCases = []doctorInvocation{
	{"duplicate JSON", []string{"doctor", "--json", "--json"}, processObservation{
		Status: 2, Stderr: "error: the argument '--json' cannot be used multiple times" + doctorUsage + doctorHelpHint,
	}},
	{"JSON takes no value", []string{"doctor", "--json=true"}, processObservation{
		Status: 2, Stderr: "error: unexpected value 'true' for '--json' found; no more were expected\n\nUsage: cafleet doctor --json" + doctorHelpHint,
	}},
	{"JSON belongs to doctor", []string{"--json", "doctor"}, processObservation{
		Status: 2, Stderr: "error: unexpected argument '--json' found\n\n  tip: 'doctor --json' exists\n\nUsage: cafleet [OPTIONS] <COMMAND>" + doctorHelpHint,
	}},
}

func TestDoctorRejectsInvalidOptionPlacement(t *testing.T) {
	for _, tc := range doctorParseCases {
		t.Run(tc.name, func(t *testing.T) {
			got := observeCLI(tc.args...)
			if got != tc.want {
				t.Errorf("doctor parse: got %v, want %v", got, tc.want)
			}
		})
	}
}
