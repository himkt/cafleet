package cli

import "testing"

func TestEventCLIShowRejectsInvalidID(t *testing.T) {
	fixture := cliFixture{root: t.TempDir()}
	const help = "\n\nFor more information, try '--help'.\n"
	checkCLI(t, processObservation{Status: 2,
		Stderr: "error: invalid value '0' for '<EVENT_ID>': a positive assigned ID is required" + help,
	}, "--database-url", fixture.url("missing"), "event", "show", "0")
}
