package cli

import (
	"os"
	"testing"
)

func TestDeleteCLIParseRefusesInvalidArgumentsBeforeLookup(t *testing.T) {
	fixture := cliFixture{root: t.TempDir()}
	const help = "\n\nFor more information, try '--help'.\n"
	for _, tc := range []struct {
		name, diagnostic string
		args             []string
	}{
		{"missing member", "the following required arguments were not provided: <MEMBER_ID>\n\nUsage: cafleet member delete <MEMBER_ID>", []string{"member", "delete"}},
		{"invalid member", "invalid value 'bad' for '<MEMBER_ID>': invalid digit found in string", []string{"member", "delete", "bad"}},
		{"overflowing member", "invalid value '9223372036854775808' for '<MEMBER_ID>': number too large to fit in target type", []string{"member", "delete", "9223372036854775808"}},
		{"repeated JSON", "the argument '--json' cannot be used multiple times\n\nUsage: cafleet member delete [OPTIONS] <MEMBER_ID>", []string{"member", "delete", "1", "--json", "--json"}},
		{"missing fleet after JSON", "the following required arguments were not provided: <FLEET_ID>\n\nUsage: cafleet fleet delete --json <FLEET_ID>", []string{"fleet", "delete", "--json"}},
		{"extra fleet ID", "unexpected argument '2' found\n\nUsage: cafleet fleet delete [OPTIONS] <FLEET_ID>", []string{"fleet", "delete", "1", "2"}},
		{"valued JSON flag", "unexpected value 'true' for '--json' found; no more were expected\n\nUsage: cafleet fleet delete --json <FLEET_ID>", []string{"fleet", "delete", "--json=true", "1"}},
		{"member delete has no sender assertion", "unexpected argument '--from-member-id' found\n\n  tip: to pass '--from-member-id' as a value, use '-- --from-member-id'\n\nUsage: cafleet member delete <MEMBER_ID>", []string{"member", "delete", "1", "--from-member-id", "1"}},
		{"fleet delete has no sender assertion", "unexpected argument '--from-member-id' found\n\n  tip: to pass '--from-member-id' as a value, use '-- --from-member-id'\n\nUsage: cafleet fleet delete <FLEET_ID>", []string{"fleet", "delete", "1", "--from-member-id", "1"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			checkCLI(t, processObservation{Status: 2, Stderr: "error: " + tc.diagnostic + help},
				append([]string{"--database-url", fixture.url("must-not-open")}, tc.args...)...)
		})
	}
	if _, err := os.Stat(fixture.path("must-not-open")); !os.IsNotExist(err) {
		t.Fatalf("invalid delete arguments opened or created a database: %v", err)
	}
}
