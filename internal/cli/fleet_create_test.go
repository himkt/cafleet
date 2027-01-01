package cli

import (
	"errors"
	"os"
	"path/filepath"
	"testing"
)

func TestFleetCreateCLIRejectsInvalidAgentBeforeDiscovery(t *testing.T) {
	fixture := cliFixture{root: t.TempDir()}
	t.Setenv("PATH", filepath.Join(fixture.root, "empty-path"))
	const diagnostic = "error: invalid value 'unavailable' for '--coding-agent <CODING_AGENT>' (possible values: claude, codex, opencode)\n\nFor more information, try '--help'.\n"
	checkCLI(t, processObservation{Status: 2, Stderr: diagnostic}, "fleet", "create", "--name", "fixture", "--coding-agent", "unavailable", "--json", "--database-url", fixture.url("missing"))
	if _, err := os.Stat(fixture.path("missing")); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("invalid command affected the missing database: %v", err)
	}
}
