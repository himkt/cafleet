package cli

import (
	"context"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"os"
	"strconv"
	"strings"
	"syscall"
	"time"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const (
	brokerDatabaseOption = "--database-url <URL>"
	brokerFromOption     = "--from-member-id <FROM_MEMBER_ID>"
	brokerToOption       = "--to-member-id <TO_MEMBER_ID>"
	brokerFileOption     = "--file <PATH>"
	brokerMessageBody    = "<TEXT|--file <PATH>>"
	brokerFleetID        = "<FLEET_ID>"
	brokerMessageID      = "<MESSAGE_ID>"

	brokerDatabaseHelp = "      --database-url <URL>  " + databaseHelp + "\n"
	brokerHelpOption   = "  -h, --help                Print help\n"
	brokerFleetList    = "cafleet fleet list"
	brokerFleetShow    = "cafleet fleet show"
	brokerMessageSend  = "cafleet message send"
	brokerMessageShow  = "cafleet message show"
	brokerDBBudget     = 5 * time.Second
)

func brokerCommands() map[string]commandSpec {
	return map[string]commandSpec{
		"fleet": {
			usage: "cafleet fleet [OPTIONS] <COMMAND>",
			help: `Fleet lifecycle

Usage: cafleet fleet [OPTIONS] <COMMAND>

Commands:
  create  ` + fleetCreateSummary + `
  list    List non-deleted fleets
  show    Show a fleet, including a deleted one
  delete  End a fleet's ordinary members, then deregister the fleet
  help    Print this message or the help of the given subcommand(s)

Options:
` + brokerDatabaseHelp + brokerHelpOption,
			children: map[string]commandSpec{
				"create": fleetCreateCommand,
				"delete": fleetDeleteCommand,
				"list": {
					usage: brokerFleetList + " [OPTIONS]",
					help: "List non-deleted fleets\n\nUsage: " + brokerFleetList + " [OPTIONS]\n\nOptions:\n" +
						brokerDatabaseHelp + "      --json                \n" + brokerHelpOption,
					run:      runBrokerFleetList,
					validate: validateBrokerArguments(brokerFleetList, "", parseBrokerID),
				},
				"show": {
					usage: brokerFleetShow + " [OPTIONS] " + brokerFleetID,
					help: "Show a fleet, including a deleted one\n\nUsage: " + brokerFleetShow + " [OPTIONS] " + brokerFleetID +
						"\n\nArguments:\n  <FLEET_ID>  \n\nOptions:\n" + brokerDatabaseHelp + "      --json                \n" + brokerHelpOption,
					run:      runBrokerFleetShow,
					validate: validateBrokerArguments(brokerFleetShow, brokerFleetID, parseBrokerID),
				},
			},
		},
		"message": {
			usage: "cafleet message [OPTIONS] <COMMAND>",
			help: `Durable point-to-point messages

Usage: cafleet message [OPTIONS] <COMMAND>

Commands:
  send  Queue a message for automatic delivery to one recipient
  show  Read the original message body and PTY write state
  help  Print this message or the help of the given subcommand(s)

Options:
` + brokerDatabaseHelp + brokerHelpOption,
			children: map[string]commandSpec{
				"send": {
					usage: brokerMessageSend + " [OPTIONS] " + brokerFromOption + " " + brokerToOption + " " + brokerMessageBody,
					help: `Queue a message for automatic delivery to one recipient

Usage: cafleet message send [OPTIONS] --from-member-id <FROM_MEMBER_ID> --to-member-id <TO_MEMBER_ID> <TEXT|--file <PATH>>

Arguments:
  [TEXT]  Inline message body. Exactly one of TEXT / --file

Options:
      --database-url <URL>
          ` + databaseHelp + `
      --from-member-id <FROM_MEMBER_ID>
          Sender's member ID
      --to-member-id <TO_MEMBER_ID>
          Recipient member ID
      --file <PATH>
          UTF-8 file carrying the body (` + "`-`" + ` = stdin)
      --json
          Output in JSON format
  -h, --help
          Print help
`,
					run:      runBrokerMessageSend,
					validate: validateBrokerArguments(brokerMessageSend, brokerMessageBody, parseBrokerID),
				},
				"show": {
					usage: brokerMessageShow + " [OPTIONS] " + brokerMessageID,
					help: "Read the original message body and PTY write state\n\nUsage: " + brokerMessageShow + " [OPTIONS] " + brokerMessageID +
						"\n\nArguments:\n  <MESSAGE_ID>  Message to fetch\n\nOptions:\n" +
						brokerDatabaseHelp + "      --json                Output in JSON format\n" + brokerHelpOption,
					run:      runBrokerMessageShow,
					validate: validateBrokerArguments(brokerMessageShow, brokerMessageID, parseBrokerID),
				},
			},
		},
	}
}

type brokerArguments struct {
	jsonOutput       bool
	position         *string
	file             *string
	inlineBeforeFile bool
	positionID       int64
	from, to         *int64
	used             []string
}

func (a *brokerArguments) usage(ctx commandContext, command, positional string, required bool) string {
	if !required && len(a.used) == 0 {
		return ctx.spec.usage
	}
	var parts []string
	parts = append(parts, command)
	if command == brokerMessageSend {
		parts = append(parts, brokerFromOption, brokerToOption)
	}
	parts = append(parts, a.used...)
	if positional != "" {
		parts = append(parts, positional)
	}
	return strings.Join(parts, " ")
}

func parseBrokerArguments(ctx *commandContext, args []string, command, positional string) (brokerArguments, error) {
	return parseBrokerArgumentsWithID(ctx, args, command, positional, parseBrokerID)
}

func validateBrokerArguments(command, positional string, parseID func(string, string) (int64, error)) func(*commandContext, []string) error {
	return func(ctx *commandContext, args []string) error {
		_, err := parseBrokerArgumentsWithID(ctx, args, command, positional, parseID)
		return err
	}
}

func parseBrokerArgumentsWithID(ctx *commandContext, args []string, command, positional string,
	parseID func(string, string) (int64, error),
) (brokerArguments, error) {
	var parsed brokerArguments
	afterDelimiter := false
	for len(args) > 0 {
		arg := args[0]
		if !afterDelimiter {
			if arg == "--" {
				afterDelimiter = true
				args = args[1:]
				continue
			}
			rest, handled, err := ctx.consumeCommon(args)
			if err != nil {
				return parsed, err
			}
			if handled {
				args = rest
				parsed.used = append(parsed.used, brokerDatabaseOption)
				continue
			}
			if strings.HasPrefix(arg, "-") && arg != "-" {
				args, err = parsed.consumeOption(*ctx, args, command, positional)
				if err != nil {
					return parsed, err
				}
				continue
			}
		}
		if positional == "" || parsed.position != nil {
			return parsed, usageError(parsed.usage(*ctx, command, positional, false), "unexpected argument '%s' found", arg)
		}
		if !utf8.ValidString(arg) {
			return parsed, usageError("", "invalid UTF-8 was detected in one or more arguments")
		}
		parsed.position = &arg
		if command != brokerMessageSend {
			id, err := parseID(arg, positional)
			if err != nil {
				return parsed, err
			}
			parsed.positionID = id
		}
		args = args[1:]
	}
	var missing []string
	if command == brokerMessageSend {
		if parsed.file != nil && parsed.position != nil {
			first, second := brokerFileOption, "[TEXT]"
			if parsed.inlineBeforeFile {
				first, second = second, first
			}
			return parsed, usageError(parsed.usage(*ctx, command, positional, true),
				"the argument '%s' cannot be used with '%s'", first, second)
		}
		if parsed.from == nil {
			missing = append(missing, brokerFromOption)
		}
		if parsed.to == nil {
			missing = append(missing, brokerToOption)
		}
	}
	if positional != "" && parsed.position == nil && parsed.file == nil {
		missing = append(missing, positional)
	}
	if len(missing) != 0 {
		return parsed, usageError(parsed.usage(*ctx, command, positional, true),
			"the following required arguments were not provided: %s", strings.Join(missing, ", "))
	}
	return parsed, nil
}

func (a *brokerArguments) consumeOption(ctx commandContext, args []string, command, positional string) ([]string, error) {
	name, value, assigned := strings.Cut(args[0], "=")
	if name == "--json" {
		if assigned {
			jsonArg := brokerArguments{used: []string{"--json"}}
			return nil, usageError(jsonArg.usage(ctx, command, positional, true),
				"unexpected value '%s' for '--json' found; no more were expected", value)
		}
		if a.jsonOutput {
			return nil, usageError(ctx.spec.usage, "the argument '--json' cannot be used multiple times")
		}
		a.jsonOutput = true
		a.used = append(a.used, name)
		return args[1:], nil
	}
	var label string
	var duplicate bool
	if command == brokerMessageSend {
		switch name {
		case "--from-member-id":
			label, duplicate = brokerFromOption, a.from != nil
		case "--to-member-id":
			label, duplicate = brokerToOption, a.to != nil
		case "--file":
			label, duplicate = brokerFileOption, a.file != nil
		}
	}
	if label == "" {
		usage := a.usage(ctx, command, positional,
			a.from != nil || a.to != nil || a.file != nil || command == fleetDelete || command == memberDelete)
		if positional != "" {
			return nil, usageError(usage, "unexpected argument '%s' found\n\n  tip: to pass '%s' as a value, use '-- %s'", args[0], args[0], args[0])
		}
		return nil, usageError(usage, "unexpected argument '%s' found", args[0])
	}
	if !assigned {
		if len(args) < 2 || !optionValue(args[1]) {
			return nil, usageError("", "invalid value '' for '%s'", label)
		}
		value, args = args[1], args[1:]
	}
	if duplicate {
		return nil, usageError(ctx.spec.usage, "the argument '%s' cannot be used multiple times", label)
	}
	if !utf8.ValidString(value) {
		return nil, usageError("", "invalid UTF-8 was detected in one or more arguments")
	}
	if name == "--file" {
		a.file = &value
		a.inlineBeforeFile = a.position != nil
		return args[1:], nil
	}
	id, err := parseBrokerID(value, label)
	if err != nil {
		return nil, err
	}
	if name == "--from-member-id" {
		a.from = &id
	} else {
		a.to = &id
	}
	return args[1:], nil
}

func parseBrokerID(value, label string) (int64, error) {
	id, err := strconv.ParseInt(value, 10, 64)
	if err == nil {
		return id, nil
	}
	description := "invalid digit found in string"
	switch {
	case value == "":
		description = "cannot parse integer from empty string"
	case errors.Is(err, strconv.ErrRange) && strings.HasPrefix(value, "-"):
		description = "number too small to fit in target type"
	case errors.Is(err, strconv.ErrRange):
		description = "number too large to fit in target type"
	}
	return 0, usageError("", "invalid value '%s' for '%s': %s", value, label, description)
}

func withBrokerDatabase(ctx commandContext, work func(*sqlite3.Conn) error) (err error) {
	path, err := ctx.databasePath()
	if err != nil {
		return err
	}
	conn, err := storage.Invocation(path, time.Now().Add(brokerDBBudget))
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, conn.Close()) }()
	return work(conn)
}

func writeBrokerJSON(out io.Writer, value any) error {
	result, err := json.Marshal(value)
	if err != nil {
		return err
	}
	return writeOutput(out, string(result)+"\n")
}

func brokerReadCommand(command, arg, summary, description string, parseID func(string, string) (int64, error), run func(commandContext, []string) error) commandSpec {
	usage := command + " [OPTIONS] " + arg
	return commandSpec{
		usage: usage, options: []string{"--json"},
		help: summary + "\n\nUsage: " + usage + "\n\nArguments:\n  " + arg + "  " + description + "\n\nOptions:\n" +
			brokerDatabaseHelp + "      --json                Output in JSON format\n" + brokerHelpOption,
		run:      run,
		validate: validateBrokerArguments(command, arg, parseID),
	}
}

func runBrokerFleetList(ctx commandContext, args []string) error {
	parsed, err := parseBrokerArguments(&ctx, args, brokerFleetList, "")
	if err != nil {
		return err
	}
	return withBrokerDatabase(ctx, func(conn *sqlite3.Conn) error {
		fleets, err := broker.ListFleets(conn)
		if err != nil {
			return err
		}
		if parsed.jsonOutput {
			type fleetSummaryJSON struct {
				FleetID          int64  `json:"fleet_id"`
				Name             string `json:"name"`
				CreatedAt        string `json:"created_at"`
				DirectorMemberID int64  `json:"director_member_id"`
				MemberCount      int64  `json:"member_count"`
			}
			rows := make([]fleetSummaryJSON, 0, len(fleets))
			for _, fleet := range fleets {
				rows = append(rows, fleetSummaryJSON{
					FleetID: fleet.FleetID, Name: fleet.Name, CreatedAt: fleet.CreatedAt,
					DirectorMemberID: fleet.DirectorMemberID, MemberCount: fleet.ActiveMemberCount,
				})
			}
			return writeBrokerJSON(ctx.stdout, rows)
		}
		if len(fleets) == 0 {
			return writeOutput(ctx.stdout, "No fleets found.\n")
		}
		var text strings.Builder
		text.WriteString("FLEET_ID DIRECTOR NAME MEMBERS CREATED_AT\n")
		for _, fleet := range fleets {
			fmt.Fprintf(&text, "%d %d %s %d %s\n", fleet.FleetID, fleet.DirectorMemberID,
				fleet.Name, fleet.ActiveMemberCount, fleet.CreatedAt)
		}
		return writeOutput(ctx.stdout, text.String())
	})
}

func runBrokerFleetShow(ctx commandContext, args []string) error {
	parsed, err := parseBrokerArguments(&ctx, args, brokerFleetShow, brokerFleetID)
	if err != nil {
		return err
	}
	return withBrokerDatabase(ctx, func(conn *sqlite3.Conn) error {
		fleet, err := broker.RequireFleet(conn, parsed.positionID)
		if err != nil {
			return err
		}
		if parsed.jsonOutput {
			return writeBrokerJSON(ctx.stdout, struct {
				FleetID          int64   `json:"fleet_id"`
				Name             string  `json:"name"`
				CreatedAt        string  `json:"created_at"`
				DeletedAt        *string `json:"deleted_at"`
				DirectorMemberID int64   `json:"director_member_id"`
			}{
				FleetID: fleet.FleetID, Name: fleet.Name, CreatedAt: fleet.CreatedAt,
				DeletedAt: fleet.DeletedAt, DirectorMemberID: fleet.DirectorMemberID,
			})
		}
		text := fmt.Sprintf("fleet_id: %d\nname: %s\ncreated_at: %s\n", fleet.FleetID, fleet.Name, fleet.CreatedAt)
		if fleet.DeletedAt != nil {
			text += "deleted_at: " + *fleet.DeletedAt + "\n"
		}
		return writeOutput(ctx.stdout, text)
	})
}

func runBrokerMessageSend(ctx commandContext, args []string) error {
	parsed, err := parseBrokerArguments(&ctx, args, brokerMessageSend, brokerMessageBody)
	if err != nil {
		return err
	}
	return withBrokerDatabase(ctx, func(conn *sqlite3.Conn) error {
		body, err := parsed.readBody(ctx.stdin)
		if err != nil {
			return err
		}
		var message broker.Message
		err = storage.WithBudget(conn, time.Now().Add(brokerDBBudget), func() error {
			var sendErr error
			message, sendErr = broker.SendMessage(conn, *parsed.from, *parsed.to, body)
			return sendErr
		})
		if errors.Is(err, context.DeadlineExceeded) {
			return errors.New("operation exceeded its deadline")
		}
		if err != nil {
			return err
		}
		if parsed.jsonOutput {
			return writeBrokerMessageJSON(ctx.stdout, message, nil)
		}
		return writeOutput(ctx.stdout, "Message sent.\n"+brokerMessageHeader(message)+"\n")
	})
}

func (a brokerArguments) readBody(stdin io.Reader) (string, error) {
	if a.file == nil {
		if strings.TrimSpace(*a.position) == "" {
			return "", commandResult{2, "Error: text may not be empty.\n"}
		}
		return *a.position, nil
	}
	path := *a.file
	var data []byte
	var err error
	emptySource := "file"
	if path == "-" {
		emptySource = "stdin"
		data, err = io.ReadAll(stdin)
		if err != nil {
			return "", fmt.Errorf("--file -: %s", brokerFileDiagnostic(err))
		}
	} else {
		data, err = os.ReadFile(path)
		if err != nil {
			text := "file is not readable."
			if errors.Is(err, os.ErrNotExist) || errors.Is(err, syscall.EISDIR) {
				text = "file does not exist or is not a regular file."
			}
			return "", fmt.Errorf("--file %s: %s (%s)", path, text, brokerFileDiagnostic(err))
		}
	}
	if !utf8.Valid(data) {
		return "", fmt.Errorf("--file %s: file is not valid UTF-8.", path)
	}
	body := string(data)
	if strings.TrimSpace(body) == "" {
		return "", fmt.Errorf("--file %s: %s is empty.", path, emptySource)
	}
	return body, nil
}

func brokerFileDiagnostic(err error) string {
	var errno syscall.Errno
	if errors.As(err, &errno) {
		text := errno.Error()
		return fmt.Sprintf("%s%s (os error %d)", strings.ToUpper(text[:1]), text[1:], errno)
	}
	return err.Error()
}

func runBrokerMessageShow(ctx commandContext, args []string) error {
	parsed, err := parseBrokerArguments(&ctx, args, brokerMessageShow, brokerMessageID)
	if err != nil {
		return err
	}
	return withBrokerDatabase(ctx, func(conn *sqlite3.Conn) error {
		message, eventID, err := readBrokerMessage(conn, parsed.positionID)
		if err != nil {
			return err
		}
		if parsed.jsonOutput {
			return writeBrokerMessageJSON(ctx.stdout, message, &eventID)
		}
		display := message.Text
		var scalars int
		for offset := range display {
			if scalars == 200 {
				display = display[:offset] + "…"
				break
			}
			scalars++
		}
		return writeOutput(ctx.stdout, brokerMessageHeader(message)+"\n"+display+"\n")
	})
}

func readBrokerMessage(conn *sqlite3.Conn, id int64) (_ broker.Message, _ *int64, err error) {
	if err := conn.Exec("BEGIN DEFERRED"); err != nil {
		return broker.Message{}, nil, fmt.Errorf("database error: %w", err)
	}
	defer func() {
		if !conn.GetAutocommit() {
			if rollbackErr := conn.Exec("ROLLBACK"); rollbackErr != nil {
				err = errors.Join(err, fmt.Errorf("failed to roll back message read transaction: %w", rollbackErr))
			}
		}
	}()
	message, err := broker.GetMessage(conn, id)
	if err != nil {
		return broker.Message{}, nil, err
	}
	eventID, err := broker.VerifiedMessageEventID(conn, message)
	if err != nil {
		return broker.Message{}, nil, err
	}
	if err := conn.Exec("COMMIT"); err != nil {
		return broker.Message{}, nil, fmt.Errorf("database error: %w", err)
	}
	return message, eventID, nil
}

func brokerMessageHeader(message broker.Message) string {
	return fmt.Sprintf("[%d | from:%d | %s]", message.MessageID, message.FromMemberID, message.StatusTimestamp)
}

func writeBrokerMessageJSON(out io.Writer, message broker.Message, eventID **int64) error {
	type messageJSON struct {
		MessageID       int64   `json:"message_id"`
		FromMemberID    int64   `json:"from_member_id"`
		ToMemberID      int64   `json:"to_member_id"`
		CreatedAt       string  `json:"created_at"`
		StatusState     string  `json:"status_state"`
		StatusTimestamp string  `json:"status_timestamp"`
		Text            string  `json:"text"`
		EventID         **int64 `json:"event_id,omitzero"`
	}
	return writeBrokerJSON(out, struct {
		Message messageJSON `json:"message"`
	}{
		Message: messageJSON{
			MessageID: message.MessageID, FromMemberID: message.FromMemberID, ToMemberID: message.ToMemberID,
			CreatedAt: message.CreatedAt, StatusState: message.StatusState, StatusTimestamp: message.StatusTimestamp,
			Text: message.Text, EventID: eventID,
		},
	})
}
