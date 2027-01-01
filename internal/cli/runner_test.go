package cli

import (
	"errors"
	"os"
	"strings"
	"testing"
)

const runnerCLIUsage = "Usage: cafleet __member-run [OPTIONS] --descriptor <ABSOLUTE_PATH>"
const runnerCLIHelpHint = "\n\nFor more information, try '--help'.\n"

func TestRunnerCLIValidatesDescriptorArgumentsBeforeOpeningDatabase(t *testing.T) {
	fixture := cliFixture{root: t.TempDir()}
	for _, tc := range []struct {
		name string
		args []string
		want string
	}{
		{"required flag", nil, "error: the following required arguments were not provided: --descriptor <ABSOLUTE_PATH>\n\nUsage: cafleet __member-run --descriptor <ABSOLUTE_PATH>" + runnerCLIHelpHint},
		{"required value", []string{"--descriptor"}, "error: invalid value '' for '--descriptor <ABSOLUTE_PATH>'" + runnerCLIHelpHint},
		{"repeated descriptor", []string{"--descriptor", "/fixture/a", "--descriptor", "/fixture/b"},
			"error: the argument '--descriptor <ABSOLUTE_PATH>' cannot be used multiple times\n\n" + runnerCLIUsage + runnerCLIHelpHint},
		{"trailing positional", []string{"--descriptor", "/fixture/a", "extra"},
			"error: unexpected argument 'extra' found\n\n" + runnerCLIUsage + runnerCLIHelpHint},
	} {
		t.Run(tc.name, func(t *testing.T) {
			args := append([]string{"--database-url", fixture.url("missing"), "__member-run"}, tc.args...)
			checkCLI(t, processObservation{Status: 2, Stderr: tc.want}, args...)
		})
	}
	if _, err := os.Lstat(fixture.path("missing")); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("invalid argv created or touched the missing database: %v", err)
	}
	help := observeCLI("--help")
	if help.Status != 0 || help.Stderr != "" || strings.Contains(help.Stdout, "__member-run") {
		t.Fatalf("root help exposed the hidden runner: %v", help)
	}
	const runnerHelp = runnerCLIUsage + "\n\nOptions:\n" +
		"      --database-url <URL>          SQLite database URL `sqlite:///<path>` [default: the running version's database under ~/.local/share/cafleet]\n" +
		"      --descriptor <ABSOLUTE_PATH>  \n" +
		"  -h, --help                        Print help\n"
	checkCLI(t, processObservation{Stdout: runnerHelp}, "__member-run", "--help")
}
