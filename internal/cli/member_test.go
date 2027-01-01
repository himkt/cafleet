package cli

import "testing"

func TestMemberCLIRejectsMissingAndInvalidIDs(t *testing.T) {
	fixture := cliFixture{root: t.TempDir()}
	database := fixture.url("missing")
	const help = "\n\nFor more information, try '--help'.\n"
	wantMissingID := processObservation{Status: 2,
		Stderr: "error: the following required arguments were not provided: <MEMBER_ID>\n\nUsage: cafleet member show <MEMBER_ID>" + help}
	for _, tc := range []struct {
		name string
		args []string
		want processObservation
	}{
		{"omitted member ID", []string{"show"}, wantMissingID},
		{"invalid fleet ID", []string{"list", "nope"}, processObservation{Status: 2,
			Stderr: "error: invalid value 'nope' for '<FLEET_ID>': invalid digit found in string" + help}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			checkCLI(t, tc.want, append([]string{"--database-url", database, "member"}, tc.args...)...)
		})
	}
	for _, tc := range []struct {
		name string
		args []string
	}{
		{"omitted member ID precedes repeated root database flag",
			[]string{"--database-url", database, "--database-url", database, "member", "show"}},
		{"omitted member ID precedes repeated group database flag",
			[]string{"member", "--database-url", database, "--database-url", database, "show"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			checkCLI(t, wantMissingID, tc.args...)
		})
	}
}
