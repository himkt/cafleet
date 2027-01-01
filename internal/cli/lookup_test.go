package cli

import (
	"strings"
	"testing"
)

func TestLookupCLIParsesHiddenHookWithoutLoadingSettings(t *testing.T) {
	t.Setenv("HOME", "relative")
	const hint = "\n\nFor more information, try '--help'.\n"
	const usage = "cafleet internal-lookup <BACKEND>"
	const optionUsage = "cafleet internal-lookup [OPTIONS] <BACKEND>"
	const help = `Usage: cafleet internal-lookup [OPTIONS] <BACKEND>

Arguments:
` + "  <BACKEND>  \n" + `
Options:
      --database-url <URL>  SQLite database URL ` + "`sqlite:///<path>`" + ` [default: the running version's database under ~/.local/share/cafleet]
  -h, --help                Print help
`
	for _, tc := range []struct {
		name string
		args []string
		want processObservation
	}{
		{"missing backend", []string{"internal-lookup"}, processObservation{Status: 2, Stderr: "error: the following required arguments were not provided: <BACKEND>\n\nUsage: " + usage + hint}},
		{"extra backend argument", []string{"internal-lookup", "codex", "extra"}, processObservation{Status: 2, Stderr: "error: unexpected argument 'extra' found\n\nUsage: " + optionUsage + hint}},
		{"unknown flag", []string{"internal-lookup", "codex", "--unexpected"}, processObservation{Status: 2, Stderr: "error: unexpected argument '--unexpected' found\n\n  tip: to pass '--unexpected' as a value, use '-- --unexpected'\n\nUsage: " + usage + hint}},
		{"duplicate leaf database option", []string{"internal-lookup", "codex", "--database-url", "bad", "--database-url", "other"}, processObservation{Status: 2, Stderr: "error: the argument '--database-url <URL>' cannot be used multiple times\n\nUsage: " + optionUsage + hint}},
		{"explicit help", []string{"internal-lookup", "--help"}, processObservation{Stdout: help}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			got := observeCLI(tc.args...)
			if got != tc.want {
				t.Fatalf("got %s\nwant %s", got, tc.want)
			}
		})
	}
	rootHelp := observeCLI("--help")
	if rootHelp.Status != 0 || rootHelp.Stderr != "" || strings.Contains(rootHelp.Stdout, "internal-lookup") {
		t.Fatalf("hidden hook exposed in root help or help failed: %s", rootHelp)
	}
}
