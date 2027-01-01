package cli

import (
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/himkt/cafleet"
	"github.com/ncruces/go-sqlite3"
)

type setupCase struct {
	name string
	args func(paritySandbox) []string
	want processObservation
}

const setupHelp = `Initialize the version's database and install embedded coding-agent skills/presets

Usage: cafleet setup [OPTIONS]

Options:
      --coding-agent <AGENT>...  Install selected backends' assets (repeatable; default: every backend) [possible values: claude, codex, opencode]
      --database-url <URL>       SQLite database URL ` + "`sqlite:///<path>`" + ` [default: the running version's database under ~/.local/share/cafleet]
  -h, --help                     Print help
`

const setupUsage = "\n\nUsage: cafleet setup [OPTIONS]"
const setupHelpHint = "\n\nFor more information, try '--help'.\n"

var setupReadOnlyCases = []setupCase{
	{"help", func(paritySandbox) []string { return []string{"setup", "--help"} }, processObservation{Stdout: setupHelp}},
	{"short help", func(paritySandbox) []string { return []string{"setup", "-h"} }, processObservation{Stdout: setupHelp}},
	{"setup version", func(paritySandbox) []string { return []string{"setup", "--version"} },
		processObservation{Status: 2, Stderr: "error: unexpected argument '--version' found" + setupUsage + setupHelpHint}},
	{"invalid backend", func(paritySandbox) []string { return []string{"setup", "--coding-agent", "bogus"} },
		processObservation{Status: 2, Stderr: "error: invalid value 'bogus' for '--coding-agent <AGENT>...' (possible values: claude, codex, opencode)" + setupHelpHint}},
	{"duplicate database flag", func(s paritySandbox) []string {
		return []string{"setup", "--database-url", "sqlite:///" + s.setupDatabase("outer"), "--database-url", "sqlite:///" + s.setupDatabase("selected")}
	}, processObservation{Status: 2, Stderr: "error: the argument '--database-url <URL>' cannot be used multiple times" + setupUsage + setupHelpHint}},
}

func (s paritySandbox) defaultSetupDatabase() string {
	return filepath.Join(s.root, parityDatabaseDirectory, "cafleet_"+cafleet.Version+".db")
}

func (s paritySandbox) setupDatabase(name string) string {
	return filepath.Join(s.root, "databases", name+".db")
}

func selectedSetupArgs(s paritySandbox) []string {
	return []string{
		"--database-url", "sqlite:///" + s.setupDatabase("outer"),
		"setup", "--coding-agent", "opencode", "codex", "--coding-agent", "codex",
		"--database-url", "sqlite:///" + s.setupDatabase("selected"),
	}
}

func allowedParitySetup(s paritySandbox, args []string) bool {
	if slices.Equal(args, []string{"setup"}) || slices.Equal(args, selectedSetupArgs(s)) {
		return true
	}
	for _, tc := range setupReadOnlyCases {
		if slices.Equal(args, tc.args(s)) {
			return true
		}
	}
	return false
}

type setupFixture struct {
	sandbox paritySandbox
	exe     string
}

func setupFixtures(t *testing.T) []setupFixture {
	t.Helper()
	var fixtures []setupFixture
	if reference, ok := os.LookupEnv("CAFLEET_RUST_REFERENCE"); ok {
		rustSandbox := newParitySandbox(t)
		rustExe := copyParityExecutable(t, reference, filepath.Join(rustSandbox.root, "cafleet"))
		fixtures = append(fixtures, setupFixture{rustSandbox, rustExe})
	}
	goSandbox := newParitySandbox(t)
	fixtures = append(fixtures, setupFixture{goSandbox, goParityExecutable(t, goSandbox)})
	return fixtures
}

func (f setupFixture) path(relative string) string {
	return filepath.Join(f.sandbox.root, relative)
}

func (f setupFixture) observe(t *testing.T, args ...string) processObservation {
	t.Helper()
	return observeParity(t, f.sandbox, f.exe, args...)
}

type setupFile struct {
	mode fs.FileMode
	data string
}

func setupTree(t *testing.T, f setupFixture, compareInstall bool) map[string]setupFile {
	t.Helper()
	tree := make(map[string]setupFile)
	err := filepath.WalkDir(f.sandbox.root, func(path string, entry fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if path == f.exe {
			return nil
		}
		rel, err := filepath.Rel(f.sandbox.root, path)
		if err != nil {
			return err
		}
		if compareInstall && (rel == parityDatabaseDirectory || rel == "databases") {
			return fs.SkipDir
		}
		info, err := entry.Info()
		if err != nil {
			return err
		}
		record := setupFile{mode: info.Mode()}
		if !entry.IsDir() {
			data, err := os.ReadFile(path)
			if err != nil {
				return err
			}
			record.data = string(data)
			if compareInstall {
				switch filepath.Base(rel) {
				case "lookup-hook.json", "settings.json", "hooks.json":
					quoted, err := json.Marshal(setupShellWord(f.exe))
					if err != nil {
						return err
					}
					record.data = strings.ReplaceAll(record.data, string(quoted[1:len(quoted)-1]), "<executable>")
				case "cafleet.executable":
					record.data = strings.ReplaceAll(record.data, f.exe, "<executable>")
				}
			}
		}
		tree[rel] = record
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	return tree
}

func assertSetupTree(t *testing.T, got, want map[string]setupFile) {
	t.Helper()
	for _, path := range slices.Sorted(maps.Keys(want)) {
		file, exists := got[path]
		if !exists || file != want[path] {
			t.Errorf("setup tree differs at %q: got mode %v and %d bytes, want mode %v and %d bytes",
				path, file.mode, len(file.data), want[path].mode, len(want[path].data))
		}
	}
	for _, path := range slices.Sorted(maps.Keys(got)) {
		if _, exists := want[path]; !exists {
			t.Errorf("unexpected setup path %q", path)
		}
	}
}

func writeSetupFile(t *testing.T, path, data string, mode fs.FileMode) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(data), mode); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(path, mode); err != nil {
		t.Fatal(err)
	}
}

func assertSetupFile(t *testing.T, path, want string, mode fs.FileMode) {
	t.Helper()
	info, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if string(data) != want || (mode != 0 && info.Mode().Perm() != mode) {
		t.Errorf("unexpected contents or permissions at %q: mode %v, %d bytes", path, info.Mode(), len(data))
	}
}

func setupShellWord(executable string) string {
	return "'" + strings.ReplaceAll(executable, "'", `'\''`) + "'"
}

func setupHook(t *testing.T, f setupFixture, agent string) string {
	t.Helper()
	word := setupShellWord(f.exe)
	command, err := json.Marshal(`[ "$CAFLEET_LOOKUP_EXE" = ` + word + " ] || exit 0; exec " + word + " internal-lookup " + agent)
	if err != nil {
		t.Fatal(err)
	}
	return fmt.Sprintf(`{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":%s,"timeout":2}]}]}}`+"\n", command)
}

func assertSetupAssets(t *testing.T, f setupFixture, agents ...string) {
	t.Helper()
	for _, agent := range agents {
		skillBase := agent + "/skills"
		if agent == "opencode" {
			skillBase = "home/.config/opencode/skills"
		}
		for _, path := range slices.Sorted(maps.Keys(cafleet.Skills)) {
			root, _, ok := strings.Cut(path, "/")
			if _, installed := cafleet.Skills[root+"/SKILL.md"]; ok && installed {
				assertSetupFile(t, f.path(filepath.Join(skillBase, path)), cafleet.Skills[path], 0)
			}
		}
		for source, contents := range cafleet.Presets {
			backend, file, _ := strings.Cut(source, "/")
			if backend != agent {
				continue
			}
			presetDir := "codex/rules"
			if agent == "opencode" {
				presetDir = "opencode/agents"
			}
			assertSetupFile(t, f.path(filepath.Join(presetDir, file)), contents, 0)
		}
		if agent == "opencode" {
			for path, contents := range cafleet.Extensions {
				if file, ok := strings.CutPrefix(path, "opencode/"); ok {
					assertSetupFile(t, f.path(filepath.Join("opencode/plugins", file)), contents, 0)
				}
			}
			assertSetupFile(t, f.path("opencode/plugins/cafleet.executable"), f.exe+"\n", 0)
		} else {
			assertSetupFile(t, f.path(filepath.Join(skillBase, "cafleet/lookup-hook.json")), setupHook(t, f, agent), 0)
		}
	}
}

func setupSQLValues(t *testing.T, db *sqlite3.Conn, query string, columns int) []string {
	t.Helper()
	stmt, _, err := db.Prepare(query)
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := stmt.Close(); err != nil {
			t.Error(err)
		}
	}()
	var result []string
	for stmt.Step() {
		for column := 0; column < columns; column++ {
			result = append(result, stmt.ColumnText(column))
		}
	}
	if err := stmt.Err(); err != nil {
		t.Fatal(err)
	}
	return result
}

func setupDatabaseState(t *testing.T, path string) ([]string, string) {
	t.Helper()
	db, err := sqlite3.OpenFlags(path, sqlite3.OPEN_READONLY)
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := db.Close(); err != nil {
			t.Error(err)
		}
	}()
	for _, check := range []struct{ query, want string }{
		{"PRAGMA application_id", "1128351299"},
		{"PRAGMA integrity_check", "ok"},
		{"SELECT cafleet_version FROM cafleet_database WHERE singleton_id=1", cafleet.Version},
	} {
		if got := setupSQLValues(t, db, check.query, 1); !slices.Equal(got, []string{check.want}) {
			t.Errorf("%s = %q, want %q", check.query, got, check.want)
		}
	}
	identity := setupSQLValues(t, db, "SELECT instance_id FROM runtime_database_identity WHERE singleton_id=1", 1)
	if len(identity) != 1 || len(identity[0]) != 32 {
		t.Fatalf("setup database has invalid instance identity %q", identity)
	}
	catalog := setupSQLValues(t, db, "SELECT type, name, sql FROM sqlite_schema ORDER BY type, name", 3)
	return catalog, identity[0]
}

func assertSetupOutput(t *testing.T, f setupFixture, result processObservation, db, prefix string, agents ...string) string {
	t.Helper()
	if result.Status != 0 || result.Stderr != "" {
		t.Fatalf("setup failed: %v", result)
	}
	lines := strings.Split(strings.TrimSuffix(result.Stdout, "\n"), "\n")
	if lines[0] != prefix+" "+db+"." {
		t.Errorf("first setup line = %q, want %q", lines[0], prefix+" "+db+".")
	}
	var order []string
	for _, line := range lines[1:] {
		agent, _, ok := strings.Cut(line, ": ")
		if !ok || !strings.Contains(line, "(v"+cafleet.Version+")") {
			t.Errorf("unexpected setup install line %q", line)
		}
		if len(order) == 0 || agent != order[len(order)-1] {
			order = append(order, agent)
		}
	}
	if !slices.Equal(order, agents) {
		t.Errorf("setup installation order = %v, want %v", order, agents)
	}
	return strings.ReplaceAll(result.Stdout, f.sandbox.root, "<scratch>")
}

func TestSetupDefaultAndRerun(t *testing.T) {
	const claudeConfig = "{\"operator\":\"preserve this formatting\"}\n"
	const operatorSkill = "# Operator skill\n"
	var baseline []string
	var baselineTree map[string]setupFile
	for i, f := range setupFixtures(t) {
		writeSetupFile(t, f.path("claude/settings.json"), claudeConfig, 0o640)
		writeSetupFile(t, f.path("codex/skills/operator/SKILL.md"), operatorSkill, 0o640)
		db := f.sandbox.defaultSetupDatabase()
		agents := []string{"claude", "codex", "opencode"}
		first := assertSetupOutput(t, f, f.observe(t, "setup"), db, "Initialized database at", agents...)
		assertSetupAssets(t, f, agents...)
		assertSetupFile(t, f.path("claude/settings.json"), claudeConfig, 0o640)
		assertSetupFile(t, f.path("codex/hooks.json"), setupHook(t, f, "codex"), 0o600)
		catalog, identity := setupDatabaseState(t, db)
		firstTree := setupTree(t, f, true)

		stale := f.path("codex/skills/cafleet/stale-file")
		writeSetupFile(t, stale, "old CAFleet asset", 0o600)
		second := assertSetupOutput(t, f, f.observe(t, "setup"), db, "Database already initialized at", agents...)
		nextCatalog, nextIdentity := setupDatabaseState(t, db)
		if nextIdentity != identity || !slices.Equal(nextCatalog, catalog) {
			t.Error("setup rerun changed the database identity or schema")
		}
		assertSetupFile(t, f.path("codex/skills/operator/SKILL.md"), operatorSkill, 0o640)
		assertSetupTree(t, setupTree(t, f, true), firstTree)
		observation := append([]string{first, second}, catalog...)
		if i == 0 {
			baseline, baselineTree = observation, firstTree
		} else {
			if !slices.Equal(observation, baseline) {
				t.Error("Go and Rust setup stdout or SQLite schema differ")
			}
			assertSetupTree(t, firstTree, baselineTree)
		}
	}
}

func TestSetupChoosesDeepestDatabaseAndSelectedBackends(t *testing.T) {
	var baselineTree map[string]setupFile
	var baseline []string
	for i, f := range setupFixtures(t) {
		s := f.sandbox
		db := s.setupDatabase("selected")
		output := assertSetupOutput(t, f, f.observe(t, selectedSetupArgs(s)...), db, "Initialized database at", "codex", "opencode")
		assertSetupAssets(t, f, "codex", "opencode")
		assertSetupFile(t, f.path("codex/hooks.json"), setupHook(t, f, "codex"), 0o600)
		claude, err := os.ReadDir(f.path("claude"))
		if err != nil || len(claude) != 0 {
			t.Errorf("unselected Claude configuration contents = %v, error %v", claude, err)
		}
		for _, path := range []string{s.defaultSetupDatabase(), s.setupDatabase("outer")} {
			if _, err := os.Lstat(path); !errors.Is(err, fs.ErrNotExist) {
				t.Errorf("unselected database %q: want absent, got %v", path, err)
			}
		}
		catalog, _ := setupDatabaseState(t, db)
		tree, observation := setupTree(t, f, true), append([]string{output}, catalog...)
		if i == 0 {
			baselineTree, baseline = tree, observation
		} else {
			if !slices.Equal(observation, baseline) {
				t.Error("Go and Rust selected setup stdout or SQLite schema differ")
			}
			assertSetupTree(t, tree, baselineTree)
		}
	}
}

func TestSetupHelpAndParseFailuresHaveNoEffects(t *testing.T) {
	for _, tc := range setupReadOnlyCases {
		t.Run(tc.name, func(t *testing.T) {
			for _, f := range setupFixtures(t) {
				before := setupTree(t, f, false)
				if result := f.observe(t, tc.args(f.sandbox)...); result != tc.want {
					t.Errorf("setup: %v, want %v", result, tc.want)
				}
				assertSetupTree(t, setupTree(t, f, false), before)
			}
		})
	}
}

func TestSetupRefusesIncompatibleReleaseWithoutEffects(t *testing.T) {
	for _, f := range setupFixtures(t) {
		path := f.sandbox.defaultSetupDatabase()
		db, err := sqlite3.Open(path)
		if err != nil {
			t.Fatal(err)
		}
		seed := db.Exec(cafleet.SchemaSQL + "\nINSERT INTO cafleet_database VALUES (1, '0.0.0');")
		if err := errors.Join(seed, db.Close()); err != nil {
			t.Fatal(err)
		}
		before := setupTree(t, f, false)
		want := processObservation{
			Status: 1,
			Stderr: fmt.Sprintf("Error: database format is incompatible at '%s'; choose an empty database path and run 'cafleet setup'.\n", path),
		}
		if result := f.observe(t, "setup"); result != want {
			t.Errorf("setup on incompatible database: %v, want %v", result, want)
		}
		assertSetupTree(t, setupTree(t, f, false), before)
	}
}
