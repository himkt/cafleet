package cli

import (
	"bytes"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"testing"

	"github.com/himkt/cafleet"
	"github.com/ncruces/go-sqlite3"
)

const doctorStubDirectory = "backend-stubs"
const doctorFindings = "Error: doctor found errors\n"
const doctorNoCaller = "no supported multiplexer detected: neither HERDR_ENV nor TMUX is set; run cafleet inside a tmux or herdr session"
const doctorAbsentDB = "no cafleet database; run 'cafleet setup'"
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

func doctorReportArguments(s paritySandbox) (defaultJSON, defaultText, currentJSON, currentText []string) {
	current := "sqlite:///" + s.setupDatabase("selected")
	missing := "sqlite:///" + s.setupDatabase("outer")
	return []string{"doctor", "--json"},
		[]string{"doctor"},
		[]string{"--database-url=" + current, "doctor", "--json"},
		[]string{"--database-url", missing, "doctor", "--database-url=" + current}
}

func allowedParityDoctor(s paritySandbox, args []string) bool {
	defaultJSON, defaultText, currentJSON, currentText := doctorReportArguments(s)
	for _, allowed := range [][]string{defaultJSON, defaultText, currentJSON, currentText} {
		if slices.Equal(allowed, args) {
			return true
		}
	}
	for _, tc := range doctorParseCases {
		if slices.Equal(tc.args, args) {
			return true
		}
	}
	return false
}

func newDoctorFixture(t *testing.T) setupFixture {
	t.Helper()
	s := newParitySandbox(t)
	exe := goParityExecutable(t, s)
	bin := filepath.Join(s.root, doctorStubDirectory)
	if err := os.Mkdir(bin, 0o700); err != nil {
		t.Fatal(err)
	}
	const stub = "#!/bin/sh\n[ \"$#\" -eq 1 ] && [ \"$1\" = --version ] || exit 97\n"
	writeSetupFile(t, filepath.Join(bin, "claude"), stub+"printf '%s\\n' '2.1.337 (Claude Code)'\n", 0o700)
	writeSetupFile(t, filepath.Join(bin, "codex"), stub+"printf '<fixture>&\\rprobe\\nsecond line\\n' >&2\nexit 7\n", 0o700)
	return setupFixture{sandbox: s, exe: exe}
}

func doctorImplementations(f setupFixture) []setupFixture {
	if reference, ok := os.LookupEnv("CAFLEET_RUST_REFERENCE"); ok {
		return []setupFixture{{sandbox: f.sandbox, exe: reference}, f}
	}
	return []setupFixture{f}
}

func assertDoctorParity(t *testing.T, args []string, results []processObservation) {
	t.Helper()
	if len(results) == 2 && results[0] != results[1] {
		t.Errorf("%q differs\n Rust %v\n   Go %v", args, results[0], results[1])
	}
}

type doctorCLIRow struct {
	Name   string `json:"name"`
	Status string `json:"status"`
	Detail string `json:"detail"`
}

var doctorSharedCaller = regexp.MustCompile(`\Anot checked: a shared (codex app-server) server \(pid ([1-9][0-9]*)\) supplies the caller environment\z`)

func doctorCallerRows(got []doctorCLIRow) []doctorCLIRow {
	if len(got) > 0 && got[0].Status == "info" {
		if match := doctorSharedCaller.FindStringSubmatch(got[0].Detail); match != nil {
			label, pid := match[1], match[2]
			return []doctorCLIRow{
				{"multiplexer", "info", "not checked: a shared " + label + " server (pid " + pid + ") supplies the caller environment"},
				{"multiplexer.caller_pane", "warn", "cannot verify this session's pane: a shared " + label + " server (pid " + pid + ") runs this command, so its multiplexer environment can belong to another pane; start cafleet launch from the intended Director pane"},
			}
		}
	}
	return []doctorCLIRow{
		{"multiplexer", "error", doctorNoCaller},
		{"multiplexer.caller_pane", "info", "unavailable: the multiplexer is unavailable"},
	}
}

func doctorExpectedRows(f setupFixture, caller []doctorCLIRow, current bool) []doctorCLIRow {
	database := doctorCLIRow{"database", "error", doctorAbsentDB}
	if current {
		database = doctorCLIRow{"database", "ok", "cafleet " + cafleet.Version + " at " + f.sandbox.setupDatabase("selected")}
	}
	rows := append(slices.Clone(caller), database)
	return append(rows,
		doctorCLIRow{"claude.configuration", "ok", f.path("claude")},
		doctorCLIRow{"claude.executable", "ok", "claude is on PATH"},
		doctorCLIRow{"claude.version", "ok", "2.1.337 supports Director PTY delivery"},
		doctorCLIRow{"claude.skills", "warn", "skills not installed at " + f.path("claude/skills") + "; run 'cafleet setup --coding-agent claude'"},
		doctorCLIRow{"codex.configuration", "ok", f.path("codex")},
		doctorCLIRow{"codex.executable", "ok", "codex is on PATH"},
		doctorCLIRow{"codex.version", "warn", "codex --version exited with exit status: 7: <fixture>&\rprobe (minimum Director version: 0.177.3)"},
		doctorCLIRow{"codex.skills", "warn", "skills not installed at " + f.path("codex/skills") + "; run 'cafleet setup --coding-agent codex'"},
		doctorCLIRow{"opencode.configuration", "ok", f.path("opencode")},
		doctorCLIRow{"opencode.executable", "info", "opencode is optional and absent from PATH"},
		doctorCLIRow{"opencode.version", "info", "unavailable: executable is absent"},
		doctorCLIRow{"opencode.preset.cafleet", "info", "unavailable: executable is absent"},
		doctorCLIRow{"opencode.preset", "info", "unavailable: executable is absent"},
		doctorCLIRow{"opencode.extension", "info", "unavailable: executable is absent"},
		doctorCLIRow{"opencode.skills", "info", "unavailable: executable is absent"},
	)
}

func doctorExpectedReport(t *testing.T, rows []doctorCLIRow, jsonOutput bool) processObservation {
	t.Helper()
	var output bytes.Buffer
	if jsonOutput {
		encoder := json.NewEncoder(&output)
		encoder.SetEscapeHTML(false)
		if err := encoder.Encode(rows); err != nil {
			t.Fatal(err)
		}
	} else {
		escaped := strings.NewReplacer("\r", "\\r", "\n", "\\n")
		for _, row := range rows {
			output.WriteString(row.Status + " " + row.Name + ": " + escaped.Replace(row.Detail) + "\n")
		}
	}
	observation := processObservation{Stdout: output.String()}
	for _, row := range rows {
		if row.Status == "error" {
			observation.Status, observation.Stderr = 1, doctorFindings
			break
		}
	}
	return observation
}

func TestDoctorReportsWithoutWritingFixture(t *testing.T) {
	f := newDoctorFixture(t)
	db, err := sqlite3.Open(f.sandbox.setupDatabase("selected"))
	if err != nil {
		t.Fatal(err)
	}
	seed := db.Exec(cafleet.SchemaSQL + "\nINSERT INTO cafleet_database VALUES (1, " + sqlite3.Quote(cafleet.Version) + ");")
	if err := errors.Join(seed, db.Close()); err != nil {
		t.Fatal(err)
	}
	before := setupTree(t, f, false)
	defaultJSON, defaultText, currentJSON, currentText := doctorReportArguments(f.sandbox)
	for _, tc := range []struct {
		name    string
		json    []string
		text    []string
		current bool
	}{
		{"missing default", defaultJSON, defaultText, false},
		{"explicit current database", currentJSON, currentText, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var jsonResults, textResults []processObservation
			for _, impl := range doctorImplementations(f) {
				gotJSON := impl.observe(t, tc.json...)
				gotText := impl.observe(t, tc.text...)
				jsonResults = append(jsonResults, gotJSON)
				textResults = append(textResults, gotText)
				assertSetupTree(t, setupTree(t, f, false), before)
				var decoded []doctorCLIRow
				if err := json.Unmarshal([]byte(gotJSON.Stdout), &decoded); err != nil {
					t.Errorf("%s returned invalid doctor JSON: %v; process %v", filepath.Base(impl.exe), err, gotJSON)
					continue
				}
				rows := doctorExpectedRows(f, doctorCallerRows(decoded), tc.current)
				if want := doctorExpectedReport(t, rows, true); gotJSON != want {
					t.Errorf("%s doctor JSON: got %v, want %v", filepath.Base(impl.exe), gotJSON, want)
				}
				if want := doctorExpectedReport(t, rows, false); gotText != want {
					t.Errorf("%s doctor text: got %v, want %v", filepath.Base(impl.exe), gotText, want)
				}
			}
			assertDoctorParity(t, tc.json, jsonResults)
			assertDoctorParity(t, tc.text, textResults)
		})
	}
}

func TestDoctorRejectsInvalidOptionPlacement(t *testing.T) {
	f := newDoctorFixture(t)
	before := setupTree(t, f, false)
	for _, tc := range doctorParseCases {
		t.Run(tc.name, func(t *testing.T) {
			var results []processObservation
			for _, impl := range doctorImplementations(f) {
				got := impl.observe(t, tc.args...)
				if got != tc.want {
					t.Errorf("%s doctor parse: got %v, want %v", filepath.Base(impl.exe), got, tc.want)
				}
				results = append(results, got)
				assertSetupTree(t, setupTree(t, f, false), before)
			}
			assertDoctorParity(t, tc.args, results)
		})
	}
}

func TestDoctorParityRejectsUnconfinedInputs(t *testing.T) {
	f := newDoctorFixture(t)
	args := []string{"doctor", "--json"}
	env := f.sandbox.parityEnvironment(args)
	if err := f.sandbox.validate(f.sandbox.root, env, args); err != nil {
		t.Fatal(err)
	}
	if err := f.sandbox.validate(f.sandbox.root, append(slices.Clone(env), "TMUX=/outside,1,0"), args); err == nil {
		t.Fatal("doctor accepted inherited multiplexer configuration")
	}
	if err := f.sandbox.validate(f.sandbox.root, append(slices.Clone(env[:len(env)-1]), "PATH=/bin"), args); err == nil {
		t.Fatal("doctor accepted a PATH outside its stub directory")
	}
	outside := []string{"doctor", "--database-url", "sqlite:////outside.db"}
	if err := f.sandbox.validate(f.sandbox.root, env, outside); err == nil {
		t.Fatal("doctor accepted an external database argument")
	}
}
