package cli

import (
	"crypto/sha256"
	"errors"
	"fmt"
	"regexp"
	"slices"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const (
	paneDirectorFlag   = "--from-member-id"
	paneDirectorOption = paneDirectorFlag + " <DIRECTOR_MEMBER_ID>"
	paneKeysArgument   = "<KEY>..."
	paneLinesOption    = "--lines <LINES>"
	panePressPath      = "cafleet member press"
	paneCapturePath    = "cafleet member capture"
	panePressUsage     = panePressPath + " [OPTIONS] " + paneDirectorOption + " " + memberID + " " + paneKeysArgument
	paneCaptureUsage   = paneCapturePath + " [OPTIONS] " + memberID
)

var panePressCommand = commandSpec{
	usage:   panePressUsage,
	options: []string{paneDirectorFlag, "--json"},
	help: `Send an ordered vector of explicit native keys to a member pane

Usage: ` + panePressUsage + `

Arguments:
  <MEMBER_ID>  The target member
  <KEY>...     One to 64 keys sent in order, with no implicit Escape or Enter

Options:
      --database-url <URL>
          ` + databaseHelp + `
      --from-member-id <DIRECTOR_MEMBER_ID>
          The root Director issuing this Director-only command
      --json
          Output in JSON format
  -h, --help
          Print help
`,
	run:      runPanePress,
	validate: validateArguments(parsePanePress),
}

var paneCaptureCommand = commandSpec{
	usage:   paneCaptureUsage,
	options: []string{"--lines", "--ansi", "--json"},
	help: `Capture the tail of a member's pane

Usage: ` + paneCaptureUsage + `

Arguments:
  <MEMBER_ID>  The target member

Options:
` + brokerDatabaseHelp + `      --lines <LINES>       Number of trailing lines to capture [default: 20]
      --ansi                Preserve terminal escape sequences
      --json                Output in JSON format
` + brokerHelpOption,
	run:      runPaneCapture,
	validate: validateArguments(parsePaneCapture),
}

type paneArguments struct {
	member, director, lines int64
	memberSet               bool
	keys                    []string
	jsonOutput, ansi        bool
}

type paneParser struct {
	opts           paneArguments
	command, usage string
	press          bool
	used           []string
}

func parsePanePress(ctx *commandContext, args []string) (paneArguments, error) {
	return parsePaneArguments(ctx, args, paneParser{command: panePressPath, usage: panePressUsage, press: true})
}

func parsePaneCapture(ctx *commandContext, args []string) (paneArguments, error) {
	return parsePaneArguments(ctx, args, paneParser{opts: paneArguments{lines: 20}, command: paneCapturePath, usage: paneCaptureUsage})
}

func parsePaneArguments(ctx *commandContext, args []string, parser paneParser) (paneArguments, error) {
	literal := false
	for len(args) > 0 {
		arg := args[0]
		if !literal {
			if arg == "--" {
				literal = true
				args = args[1:]
				continue
			}
			remaining, handled, err := ctx.consumeCommon(args)
			if err != nil {
				return paneArguments{}, err
			}
			if handled {
				parser.used = append(parser.used, brokerDatabaseOption)
				args = remaining
				continue
			}
			if strings.HasPrefix(arg, "-") && arg != "-" {
				args, err = parser.consumeOption(*ctx, args)
				if err != nil {
					return paneArguments{}, err
				}
				continue
			}
		}
		if err := parser.consumePositional(arg); err != nil {
			return paneArguments{}, err
		}
		args = args[1:]
	}
	var missing []string
	if parser.press && parser.opts.director == 0 {
		missing = append(missing, paneDirectorOption)
	}
	if !parser.opts.memberSet {
		missing = append(missing, memberID)
	}
	if parser.press && len(parser.opts.keys) == 0 {
		missing = append(missing, paneKeysArgument)
	}
	if len(missing) > 0 {
		return paneArguments{}, usageError(parser.usedUsage(), "the following required arguments were not provided: %s", strings.Join(missing, ", "))
	}
	return parser.opts, nil
}

func (p *paneParser) consumePositional(arg string) error {
	if !utf8.ValidString(arg) {
		return usageError(p.usage, "invalid UTF-8 was detected in one or more arguments")
	}
	if !p.opts.memberSet {
		parseID := parseBrokerID
		if p.press {
			parseID = parsePanePositiveID
		}
		id, err := parseID(arg, memberID)
		if err != nil {
			return err
		}
		p.opts.member, p.opts.memberSet = id, true
		return nil
	}
	if !p.press {
		return usageError(p.usage, "unexpected argument '%s' found", arg)
	}
	if len(p.opts.keys) == 64 {
		return usageError(p.usage, "unexpected value '%s' for '%s' found; no more were expected", arg, paneKeysArgument)
	}
	p.opts.keys = append(p.opts.keys, arg)
	return nil
}

func (p paneParser) usedUsage() string {
	parts := []string{p.command}
	if p.press {
		parts = append(parts, paneDirectorOption)
	}
	parts = append(parts, p.used...)
	parts = append(parts, memberID)
	if p.press {
		parts = append(parts, paneKeysArgument)
	}
	return strings.Join(parts, " ")
}

func (p *paneParser) consumeOption(ctx commandContext, args []string) ([]string, error) {
	arg := args[0]
	name, value, assigned := strings.Cut(arg, "=")
	args = args[1:]
	if name == "--json" || name == "--ansi" && !p.press {
		return args, p.consumeSwitch(name, value, assigned)
	}
	var label string
	switch {
	case name == paneDirectorFlag && p.press:
		label = paneDirectorOption
	case name == "--lines" && !p.press:
		label = paneLinesOption
	default:
		return nil, p.unexpectedOption(arg)
	}
	if !assigned {
		if len(args) == 0 || !optionValue(args[0]) {
			if len(args) > 0 && len(args[0]) > 1 && args[0][0] == '-' && args[0][1] >= '0' && args[0][1] <= '9' {
				return nil, p.unexpectedOption(args[0])
			}
			return nil, ctx.missingOptionValue(args, label, "")
		}
		value, args = args[0], args[1:]
	}
	if !utf8.ValidString(value) {
		return nil, usageError(p.usage, "invalid UTF-8 was detected in one or more arguments")
	}
	if p.press && p.opts.director != 0 || slices.Contains(p.used, label) {
		return nil, usageError(p.usage, "the argument '%s' cannot be used multiple times", label)
	}
	var err error
	if p.press {
		p.opts.director, err = parsePanePositiveID(value, label)
	} else {
		p.opts.lines, err = parseBrokerID(value, label)
		p.used = append(p.used, label)
	}
	return args, err
}

func (p *paneParser) consumeSwitch(name, value string, assigned bool) error {
	if assigned {
		usage := p.command + " " + name + " " + memberID
		if p.press {
			usage = panePressPath + " <MEMBER_ID|--from-member-id <DIRECTOR_MEMBER_ID>|KEY|--json>"
		}
		return usageError(usage, "unexpected value '%s' for '%s' found; no more were expected", value, name)
	}
	if slices.Contains(p.used, name) {
		return usageError(p.usage, "the argument '%s' cannot be used multiple times", name)
	}
	if name == "--json" {
		p.opts.jsonOutput = true
	} else {
		p.opts.ansi = true
	}
	p.used = append(p.used, name)
	return nil
}

func (p paneParser) unexpectedOption(arg string) error {
	usage := p.usage
	if len(p.used) > 0 || p.opts.director != 0 {
		usage = p.usedUsage()
	}
	label, _, _ := strings.Cut(arg, "=")
	return usageError(usage, "unexpected argument '%s' found\n\n  tip: to pass '%s' as a value, use '-- %s'", label, label, label)
}

func parsePanePositiveID(value, label string) (int64, error) {
	id, err := parseBrokerID(value, label)
	if err != nil {
		return 0, err
	}
	if id < 1 {
		return 0, usageError("", "invalid value '%s' for '%s': %d is not in 1..9223372036854775807", value, label, id)
	}
	return id, nil
}

type directorSubject uint8

const (
	directorMemberSubject directorSubject = iota + 1
	directorInputSubject
	directorInteractionSubject
)

func requireDirector(conn *sqlite3.Conn, command string, subject directorSubject, subjectID, directorID int64) (err error) {
	var fleetQuery string
	switch subject {
	case directorMemberSubject:
		fleetQuery = "SELECT fleet_id FROM members WHERE member_id=?1 AND status='active'"
	case directorInputSubject:
		fleetQuery = "SELECT r.fleet_id FROM member_input_operations i JOIN member_runs r ON r.run_id=i.run_id WHERE i.input_id=?1"
	case directorInteractionSubject:
		fleetQuery = "SELECT r.fleet_id FROM member_interactions i JOIN member_runs r ON r.run_id=i.run_id WHERE i.interaction_id=?1"
	default:
		panic("unknown Director authority subject")
	}
	stmt, _, err := conn.Prepare(`SELECT subject.fleet_id, EXISTS(
		SELECT 1 FROM fleets f WHERE f.fleet_id=subject.fleet_id AND f.deleted_at IS NULL AND f.director_member_id=?2)
		FROM (` + fleetQuery + `) AS subject`)
	if err != nil {
		return fmt.Errorf("database error: %w", err)
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := errors.Join(stmt.BindInt64(1, subjectID), stmt.BindInt64(2, directorID)); err != nil {
		return fmt.Errorf("database error: %w", err)
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return fmt.Errorf("database error: %w", err)
		}
		return nil
	}
	if stmt.ColumnType(0) != sqlite3.INTEGER {
		return errors.New("database error: Director authority subject requires an integer fleet ID")
	}
	if !stmt.ColumnBool(1) {
		return fmt.Errorf("'cafleet %s' is a Director-only command and member %d is not the root Director of fleet %d; send the request to your Director.",
			command, directorID, stmt.ColumnInt64(0))
	}
	return nil
}

func runPanePress(ctx commandContext, args []string) (err error) {
	options, err := parsePanePress(&ctx, args)
	if err != nil {
		return err
	}
	databaseURL, err := ctx.databaseURL()
	if err != nil {
		return err
	}
	deadline := time.Now().Add(brokerDBBudget)
	keys, err := mux.ParsePressKeys(options.keys)
	if err != nil {
		return commandResult{2, "Error: " + err.Error() + "\n"}
	}
	path, err := config.DatabasePath(databaseURL)
	if err != nil {
		return fmt.Errorf("%w\nkeys were not dispatched to member %d.", err, options.member)
	}
	conn, err := storage.Invocation(path, deadline)
	if err != nil {
		return fmt.Errorf("%w\nkeys were not dispatched to member %d.", err, options.member)
	}
	defer func() { err = errors.Join(err, conn.Close()) }()
	if err := requireDirector(conn, "member press", directorMemberSubject, options.member, options.director); err != nil {
		return err
	}
	ack, err := lifecycle.PressMember(conn, databaseURL, options.member, keys, deadline)
	if err != nil {
		return err
	}
	if options.jsonOutput {
		return writeBrokerJSON(ctx.stdout, struct {
			MemberID int64    `json:"member_id"`
			PaneID   string   `json:"pane_id"`
			Keys     []string `json:"keys"`
			Status   string   `json:"status"`
		}{ack.MemberID, ack.PaneID, ack.Keys, "acknowledged"})
	}
	return writeOutput(ctx.stdout, fmt.Sprintf("Acknowledged keys for member %d (%s).\n", ack.MemberID, ack.PaneID))
}

func runPaneCapture(ctx commandContext, args []string) error {
	options, err := parsePaneCapture(&ctx, args)
	if err != nil {
		return err
	}
	return withBrokerDatabase(ctx, func(conn *sqlite3.Conn) error {
		member, err := broker.ActiveMember(conn, options.member)
		if err != nil {
			return err
		}
		if member.Placement.MuxPaneID == nil {
			return fmt.Errorf("member %d has no pane yet (pending placement) — nothing to capture.", options.member)
		}
		pane := *member.Placement.MuxPaneID
		target, err := lifecycle.MuxForFleet(conn, member.FleetID, nil)
		if err != nil {
			return err
		}
		content, err := mux.CapturePane(target, pane, options.lines)
		if err != nil {
			return fmt.Errorf("capture failed: %w", err)
		}
		capturedAt := time.Now().UTC()
		if !options.ansi {
			content = cleanPaneCapture(content)
		}
		if options.jsonOutput {
			return writeBrokerJSON(ctx.stdout, struct {
				MemberID      int64  `json:"member_id"`
				PaneID        string `json:"pane_id"`
				Lines         int64  `json:"lines"`
				Content       string `json:"content"`
				CapturedAt    string `json:"captured_at"`
				ContentSHA256 string `json:"content_sha256"`
			}{
				MemberID: member.MemberID, PaneID: pane, Lines: options.lines, Content: content,
				CapturedAt:    capturedAt.Format("2006-01-02T15:04:05.000000+00:00"),
				ContentSHA256: fmt.Sprintf("%x", sha256.Sum256([]byte(content))),
			})
		}
		return writeOutput(ctx.stdout, content)
	})
}

var paneCSI = regexp.MustCompile(`\x1b\[[0-?]*[ -/]*[@-~]`)

func cleanPaneCapture(raw string) string {
	lines := strings.Split(paneCSI.ReplaceAllString(raw, ""), "\n")
	for i, line := range lines {
		line = strings.TrimRight(line, "\r")
		lines[i] = line[strings.LastIndexByte(line, '\r')+1:]
	}
	return strings.Join(lines, "\n")
}
