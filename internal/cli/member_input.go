package cli

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"strings"
	"syscall"
	"time"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const (
	memberPromptUsage = "cafleet member prompt [OPTIONS] " + paneDirectorOption + " " + memberID + " <TEXT>"
	memberExecUsage   = "cafleet member exec [OPTIONS] " + paneDirectorOption + " " + memberID + " <COMMAND|--file <PATH>>"
	memberInputFile   = "--file <PATH>"
)

type memberInputSubmit func(*sqlite3.Conn, lifecycle.InputSettings, broker.RunRecord,
	broker.Placement, lifecycle.SubmitInput, time.Time) (control.InputSubmission, error)

func memberPromptCommand() commandSpec {
	return memberInputCommand("prompt", memberPromptUsage, "Keystroke a prompt into a member's pane",
		"  <TEXT>       Single line of text to dispatch", "")
}

func memberExecCommand() commandSpec {
	return memberInputCommand("exec", memberExecUsage, "Submit or queue a native shell command through the member's runner",
		"  [COMMAND]    The command to run. Exactly one of COMMAND / --file", "      --file <PATH>\n          UTF-8 file whose contents are the command (`-` = stdin)\n")
}

func memberInputCommand(kind broker.InputKind, usage, summary, argument, fileHelp string) commandSpec {
	options := []string{paneDirectorFlag, "--json"}
	if kind == "exec" {
		options = append(options, "--file")
	}
	parse := func(ctx *commandContext, args []string) (memberInputArgs, error) {
		return parseMemberInput(ctx, kind, args)
	}
	return commandSpec{
		usage: usage, options: options,
		help: summary + "\n\nUsage: " + usage + "\n\nArguments:\n  <MEMBER_ID>  The target member\n" + argument + `

Options:
      --database-url <URL>
          ` + databaseHelp + `
      --from-member-id <DIRECTOR_MEMBER_ID>
          The root Director issuing this Director-only command
` + fileHelp + `      --json
          Output in JSON format
  -h, --help
          Print help
`,
		validate: validateArguments(parse),
		run: func(ctx commandContext, args []string) error {
			parsed, err := parse(&ctx, args)
			if err != nil {
				return err
			}
			return runMemberInput(ctx, kind, parsed)
		},
	}
}

type memberInputArgs struct {
	member, director int64
	text, file       *string
	json             bool
	fileFirst        bool
}

func parseMemberInput(ctx *commandContext, kind broker.InputKind, args []string) (memberInputArgs, error) {
	var parsed memberInputArgs
	var memberSet, endOptions bool
	for len(args) > 0 {
		arg := args[0]
		if !endOptions {
			if arg == "--" {
				endOptions, args = true, args[1:]
				continue
			}
			rest, handled, err := ctx.consumeCommon(args)
			if err != nil {
				return memberInputArgs{}, err
			}
			if handled {
				args = rest
				continue
			}
			if strings.HasPrefix(arg, "-") && arg != "-" {
				args, err = parsed.option(*ctx, kind, args)
				if err != nil {
					return memberInputArgs{}, err
				}
				continue
			}
		}
		if !utf8.ValidString(arg) {
			return memberInputArgs{}, usageError(ctx.spec.usage, "invalid UTF-8 was detected in one or more arguments")
		}
		if !memberSet {
			id, err := parseBrokerID(arg, memberID)
			if err != nil {
				return memberInputArgs{}, err
			}
			parsed.member, memberSet = id, true
		} else if parsed.text == nil {
			parsed.text = new(arg)
		} else {
			return memberInputArgs{}, usageError(ctx.spec.usage, "unexpected argument '%s' found", arg)
		}
		args = args[1:]
	}
	if parsed.text != nil && parsed.file != nil {
		first, second := "[COMMAND]", memberInputFile
		if parsed.fileFirst {
			first, second = second, first
		}
		return memberInputArgs{}, usageError(ctx.spec.usage, "the argument '%s' cannot be used with '%s'", first, second)
	}
	var missing []string
	if parsed.director == 0 {
		missing = append(missing, paneDirectorOption)
	}
	if !memberSet {
		missing = append(missing, memberID)
	}
	if parsed.text == nil && parsed.file == nil {
		body := "<TEXT>"
		if kind == "exec" {
			body = "<COMMAND|--file <PATH>>"
		}
		missing = append(missing, body)
	}
	if len(missing) > 0 {
		usage := ctx.spec.usage
		if kind == "prompt" {
			usage = strings.Replace(usage, " [OPTIONS]", "", 1)
		}
		return memberInputArgs{}, usageError(usage, "the following required arguments were not provided: %s", strings.Join(missing, ", "))
	}
	return parsed, nil
}

func (parsed *memberInputArgs) option(ctx commandContext, kind broker.InputKind, args []string) ([]string, error) {
	name, value, assigned := strings.Cut(args[0], "=")
	args = args[1:]
	if name == "--json" {
		if assigned {
			usage := ctx.spec.usage
			if kind == "prompt" {
				usage = "cafleet member prompt <MEMBER_ID|--from-member-id <DIRECTOR_MEMBER_ID>|TEXT|--json>"
			}
			return nil, usageError(usage, "unexpected value '%s' for '--json' found; no more were expected", value)
		}
		if parsed.json {
			return nil, usageError(ctx.spec.usage, "the argument '--json' cannot be used multiple times")
		}
		parsed.json = true
		return args, nil
	}
	var label string
	switch {
	case name == paneDirectorFlag:
		label = paneDirectorOption
	case kind == "exec" && name == "--file":
		label = memberInputFile
	default:
		return nil, unexpectedMemberInputOption(ctx, name)
	}
	if !assigned {
		if len(args) == 0 || !optionValue(args[0]) {
			if len(args) > 0 && len(args[0]) > 1 && args[0][0] == '-' && args[0][1] >= '0' && args[0][1] <= '9' {
				return nil, unexpectedMemberInputOption(ctx, args[0])
			}
			return nil, ctx.missingOptionValue(args, label, "")
		}
		value, args = args[0], args[1:]
	}
	if !utf8.ValidString(value) {
		return nil, usageError("", "invalid UTF-8 was detected in one or more arguments")
	}
	if name == "--file" {
		if parsed.file != nil {
			return nil, usageError(ctx.spec.usage, "the argument '%s' cannot be used multiple times", label)
		}
		parsed.file, parsed.fileFirst = &value, parsed.text == nil
	} else {
		if parsed.director != 0 {
			return nil, usageError(ctx.spec.usage, "the argument '%s' cannot be used multiple times", label)
		}
		id, err := parsePanePositiveID(value, label)
		if err != nil {
			return nil, err
		}
		parsed.director = id
	}
	return args, nil
}

func unexpectedMemberInputOption(ctx commandContext, name string) error {
	return usageError(ctx.spec.usage, "unexpected argument '%s' found\n\n  tip: to pass '%s' as a value, use '-- %s'", name, name, name)
}

func runMemberInput(ctx commandContext, kind broker.InputKind, args memberInputArgs) (err error) {
	url, err := ctx.databaseURL()
	if err != nil {
		return err
	}
	path, err := config.DatabasePath(url)
	if err != nil {
		return err
	}
	conn, err := storage.Invocation(path, time.Now().Add(brokerDBBudget))
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, conn.Close()) }()
	if err := requireDirector(conn, "member "+string(kind), directorMemberSubject, args.member, args.director); err != nil {
		return err
	}
	literal, err := args.literal(kind, ctx.stdin)
	if err != nil {
		return err
	}
	deadline := time.Now().Add(brokerDBBudget)
	var member broker.MemberRecord
	err = storage.WithBudget(conn, deadline, func() (err error) {
		member, err = broker.ActiveMember(conn, args.member)
		return err
	})
	if errors.Is(err, context.DeadlineExceeded) {
		return errors.New("operation exceeded its deadline")
	}
	if err != nil {
		return err
	}
	if member.Kind == "director" {
		if kind == "prompt" {
			return errors.New("cannot prompt the Director's own pane")
		}
		return errors.New("cannot exec in the Director's own pane")
	}
	if member.Placement.MuxPaneID == nil {
		return fmt.Errorf("member %d has no pane yet (pending placement) — nothing to %s.", member.MemberID, kind)
	}
	settings := lifecycle.InputSettings{DatabaseURL: url, ExplicitDatabaseURL: ctx.explicitDatabaseURL}
	result, err := submitMemberLiteral(ctx.submitMemberInput, conn, settings, member, kind, literal, deadline)
	if err != nil {
		return err
	}
	return writeMemberInputReceipt(ctx, member, kind, literal, result, args.json)
}

func (args memberInputArgs) literal(kind broker.InputKind, stdin io.Reader) (string, error) {
	var literal string
	if args.file == nil {
		literal = *args.text
	} else {
		data, err := readMemberCommandFile(*args.file, stdin)
		if err != nil {
			return "", err
		}
		literal = string(data)
		if base, ok := strings.CutSuffix(literal, "\r\n"); ok {
			literal = base
		} else {
			literal = strings.TrimSuffix(literal, "\n")
		}
	}
	if !panelock.ValidInput(literal) {
		label := "text"
		if kind == "exec" {
			label = "command"
		}
		return "", commandResult{2, "Error: " + label + " must be one non-empty line without control characters.\n"}
	}
	return literal, nil
}

func readMemberCommandFile(path string, stdin io.Reader) ([]byte, error) {
	var data []byte
	var err error
	if path == "-" {
		data, err = io.ReadAll(stdin)
		if err != nil {
			return nil, fmt.Errorf("--file -: %s", brokerFileDiagnostic(err))
		}
	} else {
		data, err = os.ReadFile(path)
		if err != nil {
			message := "file is not readable."
			if errors.Is(err, os.ErrNotExist) || errors.Is(err, syscall.EISDIR) {
				message = "file does not exist or is not a regular file."
			}
			return nil, fmt.Errorf("--file %s: %s (%s)", path, message, brokerFileDiagnostic(err))
		}
	}
	if !utf8.Valid(data) {
		return nil, fmt.Errorf("--file %s: file is not valid UTF-8.", path)
	}
	return data, nil
}

func submitMemberLiteral(submit memberInputSubmit, conn *sqlite3.Conn, settings lifecycle.InputSettings, member broker.MemberRecord,
	kind broker.InputKind, literal string, deadline time.Time,
) (control.InputSubmission, error) {
	if member.Runtime == nil {
		return control.InputSubmission{}, fmt.Errorf("member %d has no recorded runtime", member.MemberID)
	}
	var nonce [32]byte
	if _, err := rand.Read(nonce[:]); err != nil {
		return control.InputSubmission{}, fmt.Errorf("cannot generate input operation key: %w", err)
	}
	run := member.Runtime.Run
	key := fmt.Sprintf("%s:%d:%s", kind, run.RunID, hex.EncodeToString(nonce[:]))
	result, err := submit(conn, settings, run, member.Placement, lifecycle.SubmitInput{OperationKey: key, Kind: kind, Literal: literal}, deadline)
	if err != nil {
		return control.InputSubmission{}, err
	}
	ctx := lifecycle.InputContext{RunID: &run.RunID, InteractionID: member.Runtime.CurrentInteractionID, InputID: result.InputID, OperationKey: &key}
	if result.Status != "accepted" && result.Status != "queued" {
		return control.InputSubmission{}, ctx.Failure(memberInputRefusal(kind, member.MemberID, result))
	}
	if result.Delivery == nil {
		return control.InputSubmission{}, ctx.Failure(errors.New("input submission did not include its delivery"))
	}
	return result, nil
}

func memberInputRefusal(kind broker.InputKind, id int64, result control.InputSubmission) error {
	noun := memberInputNoun(kind)
	if result.Status == "rejected" && result.Stage == "zero_bytes" && result.Reason != nil {
		return fmt.Errorf("%s was not dispatched to member %d: %s", noun, id, *result.Reason)
	}
	detail := fmt.Sprintf("%s delivery to member %d is %s", noun, id, result.Status)
	if result.Reason != nil {
		detail += ": " + *result.Reason
	}
	if result.Delivery != nil && result.Delivery.Method != nil {
		detail += " (method=" + string(*result.Delivery.Method) + ")"
	}
	return errors.New(detail)
}

func memberInputNoun(kind broker.InputKind) string {
	if kind == "exec" {
		return "native command"
	}
	return "prompt"
}

func writeMemberInputReceipt(ctx commandContext, member broker.MemberRecord, kind broker.InputKind, literal string, result control.InputSubmission, jsonOutput bool) error {
	pane, id, delivery := *member.Placement.MuxPaneID, member.MemberID, *result.Delivery
	if jsonOutput {
		if kind == "prompt" {
			return writeBrokerJSON(ctx.stdout, struct {
				MemberID int64                     `json:"member_id"`
				PaneID   string                    `json:"pane_id"`
				Text     string                    `json:"text"`
				InputID  *int64                    `json:"input_id"`
				Delivery broker.DeliveryProjection `json:"delivery"`
			}{id, pane, literal, result.InputID, delivery})
		}
		return writeBrokerJSON(ctx.stdout, struct {
			MemberID    int64                     `json:"member_id"`
			PaneID      string                    `json:"pane_id"`
			CodingAgent string                    `json:"coding_agent"`
			Command     string                    `json:"command"`
			Dispatched  bool                      `json:"dispatched"`
			InputID     *int64                    `json:"input_id"`
			Delivery    broker.DeliveryProjection `json:"delivery"`
		}{id, pane, member.Placement.CodingAgent, literal, delivery.Status == "submitted", result.InputID, delivery})
	}
	var text strings.Builder
	switch {
	case delivery.Status == "queued":
		fmt.Fprintf(&text, "Queued %s for member %d (%s).\n", memberInputNoun(kind), id, pane)
	case kind == "prompt":
		fmt.Fprintf(&text, "Sent prompt to member %s (%s).\n", member.Name, pane)
	default:
		fmt.Fprintf(&text, "Dispatched native command to member %d (%s). Inspect the pane for its result.\n", id, pane)
	}
	method, reason := "-", "-"
	if delivery.Method != nil {
		method = string(*delivery.Method)
	}
	if delivery.Reason != nil {
		reason = *delivery.Reason
	}
	fmt.Fprintf(&text, "Delivery: status=%s method=%s reason=%s\n", delivery.Status, method, reason)
	if result.InputID != nil {
		fmt.Fprintf(&text, "Input: %d\n", *result.InputID)
		if delivery.Status == "queued" {
			fmt.Fprintf(&text, "The member's runner will retry it after the blocking work ends; run cafleet input show %d --json%s for its result.\n",
				*result.InputID, memberInputDatabaseOption(ctx.explicitDatabaseURL))
		}
	}
	return writeOutput(ctx.stdout, text.String())
}

func memberInputDatabaseOption(url *string) string {
	if url == nil {
		return ""
	}
	value := *url
	if strings.ContainsAny(value, "\r\n") {
		escape := strings.NewReplacer(`\`, `\\`, `'`, `\'`, "\r", `\r`, "\n", `\n`)
		return " --database-url $'" + escape.Replace(value) + "'"
	}
	if value == "" || strings.ContainsFunc(value, func(r rune) bool {
		return !(r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9' || strings.ContainsRune("_./:~@%+=,-", r))
	}) {
		value = "'" + strings.ReplaceAll(value, "'", `'\''`) + "'"
	}
	return " --database-url " + value
}
