package cli

import (
	"errors"
	"fmt"
	"io"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const (
	permissionSummary        = "Inspect / answer the current native permission request"
	permissionInspectSummary = "Read the current native permission request and its answer capability"
	permissionRespondSummary = "Answer the inspected native permission request with a semantic decision, or the inspected question with a tested choice"
	permissionInteractionArg = "<INTERACTION_ID>"
	permissionAnswerArg      = "<--decision <DECISION>|--choice <CHOICE>>"
	permissionEventOption    = "--event-id <EVENT_ID>"
	permissionRunOption      = "--expected-run-id <EXPECTED_RUN_ID>"
	permissionEpochOption    = "--expected-owner-epoch <EXPECTED_OWNER_EPOCH>"
	permissionTokenOption    = "--request-token <REQUEST_TOKEN>"
	permissionDecisionOption = "--decision <DECISION>"
	permissionChoiceOption   = "--choice <CHOICE>"
	permissionInspectPath    = "cafleet permission inspect"
	permissionRespondPath    = "cafleet permission respond"
	permissionInspectPins    = " " + permissionEventOption + " " + paneDirectorOption
	permissionRespondPins    = permissionInspectPins + " " + permissionRunOption + " " + permissionEpochOption + " " + permissionTokenOption
	permissionInspectUsage   = permissionInspectPath + " [OPTIONS]" + permissionInspectPins + " " + permissionInteractionArg
	permissionRespondUsage   = permissionRespondPath + " [OPTIONS]" + permissionRespondPins + " " + permissionAnswerArg + " " + permissionInteractionArg
)

var permissionCommand = commandSpec{
	usage: "cafleet permission [OPTIONS] <COMMAND>",
	help: permissionSummary + `

Usage: cafleet permission [OPTIONS] <COMMAND>

Commands:
  inspect  ` + permissionInspectSummary + `
  respond  ` + permissionRespondSummary + `
  help     Print this message or the help of the given subcommand(s)

Options:
` + brokerDatabaseHelp + brokerHelpOption,
	children: map[string]commandSpec{
		"inspect": {
			usage: permissionInspectUsage, options: []string{"--event-id", paneDirectorFlag, "--json"},
			help:     permissionInspectSummary + "\n\nUsage: " + permissionInspectUsage + permissionHelpHeader + permissionHelpFooter,
			run:      runPermissionInspect,
			validate: validateArguments(parsePermissionInspect),
		},
		"respond": {
			usage:   permissionRespondUsage,
			options: []string{"--event-id", paneDirectorFlag, "--expected-run-id", "--expected-owner-epoch", "--request-token", "--decision", "--choice", "--json"},
			help: permissionRespondSummary + "\n\nUsage: " + permissionRespondUsage + permissionHelpHeader + `      --expected-run-id <EXPECTED_RUN_ID>
          The run ID reported by inspection
      --expected-owner-epoch <EXPECTED_OWNER_EPOCH>
          The owner epoch reported by inspection
      --request-token <REQUEST_TOKEN>
          The request token reported by inspection
      --decision <DECISION>
          The semantic answer to a permission request [possible values: allow, deny]
      --choice <CHOICE>
          The tested choice that answers a question
` + permissionHelpFooter,
			run:      runPermissionRespond,
			validate: validateArguments(parsePermissionRespond),
		},
	},
}

const permissionHelpHeader = `

Arguments:
  <INTERACTION_ID>  The interaction carrying the request

Options:
      --database-url <URL>
          ` + databaseHelp + `
      --event-id <EVENT_ID>
          The runtime event delivered to the Director's inbox
      --from-member-id <DIRECTOR_MEMBER_ID>
          The pinned Director's member ID
`

const permissionHelpFooter = `      --json
          Output in JSON format
  -h, --help
          Print help
`

type permissionArguments struct {
	input      lifecycle.PermissionRespondInput
	jsonOutput bool
}

func parsePermissionInspect(ctx *commandContext, args []string) (permissionArguments, error) {
	return parsePermission(ctx, args, false)
}

func parsePermissionRespond(ctx *commandContext, args []string) (permissionArguments, error) {
	return parsePermission(ctx, args, true)
}

func parsePermission(ctx *commandContext, args []string, respond bool) (permissionArguments, error) {
	var result permissionArguments
	var used []string
	flags := permissionFlags(&result.input, respond)
	seen := make(map[string]bool, len(flags))
	firstAnswer := ""
	literal := false
	for len(args) > 0 {
		arg := args[0]
		if !literal {
			if arg == "--" {
				literal = true
				args = args[1:]
				continue
			}
			rest, handled, err := ctx.consumeCommon(args)
			if err != nil {
				return result, err
			}
			if handled {
				used = append(used, brokerDatabaseOption)
				args = rest
				continue
			}
		}
		args = args[1:]
		if literal || arg == "-" || !strings.HasPrefix(arg, "-") {
			if result.input.InteractionID != 0 {
				return result, usageError(ctx.spec.usage, "unexpected argument '%s' found", arg)
			}
			if !utf8.ValidString(arg) {
				return result, usageError(ctx.spec.usage, "invalid UTF-8 was detected in one or more arguments")
			}
			id, err := parseAssignedID(arg, permissionInteractionArg)
			if err != nil {
				return result, err
			}
			result.input.InteractionID = id
			continue
		}
		name, value, assigned := strings.Cut(arg, "=")
		if name == "--json" {
			if assigned {
				return result, usageError(permissionUsedUsage(respond, []string{"--json"}),
					"unexpected value '%s' for '--json' found; no more were expected", value)
			}
			if result.jsonOutput {
				return result, usageError(ctx.spec.usage, "the argument '--json' cannot be used multiple times")
			}
			result.jsonOutput = true
			used = append(used, name)
			continue
		}
		index := slices.IndexFunc(flags, func(flag permissionFlag) bool { return flag.name() == name })
		if index < 0 {
			return result, unexpectedPermissionOption(ctx.spec.usage, name, respond, used, len(seen) > 0)
		}
		flag := flags[index]
		if !assigned {
			if len(args) == 0 || !optionValue(args[0]) {
				if len(args) > 0 && len(args[0]) > 1 && args[0][0] == '-' && args[0][1] >= '0' && args[0][1] <= '9' {
					return result, unexpectedPermissionOption(ctx.spec.usage, args[0], respond, used, len(seen) > 0)
				}
				return result, ctx.missingOptionValue(args, flag.label, flag.choices)
			}
			value, args = args[0], args[1:]
		}
		if !utf8.ValidString(value) {
			return result, usageError(ctx.spec.usage, "invalid UTF-8 was detected in one or more arguments")
		}
		if seen[name] {
			return result, usageError(ctx.spec.usage, "the argument '%s' cannot be used multiple times", flag.label)
		}
		if err := flag.set(value); err != nil {
			return result, err
		}
		seen[name] = true
		if !flag.required && firstAnswer == "" {
			firstAnswer = flag.label
		}
	}
	if result.input.Decision != nil && result.input.Choice != nil {
		second := permissionChoiceOption
		if firstAnswer == permissionChoiceOption {
			second = permissionDecisionOption
		}
		return result, usageError(permissionUsedUsage(respond, used), "the argument '%s' cannot be used with '%s'", firstAnswer, second)
	}
	var missing []string
	for _, flag := range flags {
		if flag.required && !seen[flag.name()] {
			missing = append(missing, flag.label)
		}
	}
	if respond && firstAnswer == "" {
		missing = append(missing, permissionAnswerArg)
	}
	if result.input.InteractionID == 0 {
		missing = append(missing, permissionInteractionArg)
	}
	if len(missing) > 0 {
		return result, usageError(permissionUsedUsage(respond, used),
			"the following required arguments were not provided: %s", strings.Join(missing, ", "))
	}
	return result, nil
}

func unexpectedPermissionOption(usage, name string, respond bool, optional []string, pinned bool) error {
	if len(optional) > 0 || pinned {
		usage = permissionUsedUsage(respond, optional)
	}
	return usageError(usage, "unexpected argument '%s' found\n\n  tip: to pass '%s' as a value, use '-- %s'", name, name, name)
}

type permissionFlag struct {
	label, choices string
	required       bool
	set            func(string) error
}

func (flag permissionFlag) name() string {
	name, _, _ := strings.Cut(flag.label, " ")
	return name
}

func permissionFlags(input *lifecycle.PermissionRespondInput, respond bool) []permissionFlag {
	flags := []permissionFlag{
		permissionIDFlag(permissionEventOption, &input.EventID),
		permissionIDFlag(paneDirectorOption, &input.DirectorMemberID),
	}
	if !respond {
		return flags
	}
	return append(flags,
		permissionIDFlag(permissionRunOption, &input.ExpectedRunID),
		permissionIDFlag(permissionEpochOption, &input.ExpectedOwnerEpoch),
		permissionFlag{label: permissionTokenOption, required: true, set: func(value string) error {
			if !permissionTokenPattern.MatchString(value) {
				return usageError("", "invalid value '%s' for '%s': a lowercase 64-hex request token is required", value, permissionTokenOption)
			}
			input.RequestToken = value
			return nil
		}},
		permissionFlag{label: permissionDecisionOption, choices: "allow, deny", set: func(value string) error {
			if value != "allow" && value != "deny" {
				return invalidOptionValue(permissionDecisionOption, value, "allow, deny")
			}
			input.Decision = &value
			return nil
		}},
		permissionFlag{label: permissionChoiceOption, set: func(value string) error {
			if len(value) > 64 || !permissionChoicePattern.MatchString(value) {
				return usageError("", "invalid value '%s' for '%s': a choice id is 1-64 bytes of lowercase hyphen-separated words", value, permissionChoiceOption)
			}
			input.Choice = &value
			return nil
		}},
	)
}

var (
	permissionTokenPattern  = regexp.MustCompile(`^[0-9a-f]{64}$`)
	permissionChoicePattern = regexp.MustCompile(`^[a-z0-9]+(?:-[a-z0-9]+)*$`)
)

func permissionIDFlag(label string, target *int64) permissionFlag {
	return permissionFlag{label: label, required: true, set: func(value string) error {
		id, err := parseAssignedID(value, label)
		if err == nil {
			*target = id
		}
		return err
	}}
}

func permissionUsedUsage(respond bool, optional []string) string {
	parts := []string{permissionInspectPath + permissionInspectPins}
	if respond {
		parts[0] = permissionRespondPath + permissionRespondPins
	}
	parts = append(parts, optional...)
	if respond {
		parts = append(parts, permissionAnswerArg)
	}
	return strings.Join(append(parts, permissionInteractionArg), " ")
}

func runPermissionInspect(ctx commandContext, args []string) error {
	options, err := parsePermissionInspect(&ctx, args)
	if err != nil {
		return err
	}
	in := options.input
	failure := lifecycle.InputContext{InteractionID: &in.InteractionID}
	return withPermissionDatabase(ctx, failure, func(conn *sqlite3.Conn, settings lifecycle.InputSettings, deadline time.Time) error {
		inspection, missing, err := lifecycle.InspectPermission(conn, settings, lifecycle.PermissionInspectInput{
			InteractionID: in.InteractionID, EventID: in.EventID, DirectorMemberID: in.DirectorMemberID,
		}, deadline)
		if err != nil {
			return err
		}
		return emitPermissionInspection(ctx.stdout, inspection, missing, options.jsonOutput)
	})
}

func runPermissionRespond(ctx commandContext, args []string) error {
	options, err := parsePermissionRespond(&ctx, args)
	if err != nil {
		return err
	}
	in := options.input
	failure := lifecycle.InputContext{RunID: &in.ExpectedRunID, InteractionID: &in.InteractionID}
	return withPermissionDatabase(ctx, failure, func(conn *sqlite3.Conn, settings lifecycle.InputSettings, deadline time.Time) error {
		if err := requireDirector(conn, "permission respond", directorInteractionSubject, in.InteractionID, in.DirectorMemberID); err != nil {
			return err
		}
		response, err := lifecycle.RespondPermission(conn, settings, in, deadline)
		if err != nil {
			return err
		}
		if response.Reason != nil && strings.Contains(*response.Reason, in.RequestToken) {
			reason := strings.ReplaceAll(*response.Reason, in.RequestToken, "[redacted]")
			response.Reason = &reason
		}
		return emitPermissionResponse(ctx.stdout, response, options.jsonOutput)
	})
}

func withPermissionDatabase(ctx commandContext, failure lifecycle.InputContext,
	work func(*sqlite3.Conn, lifecycle.InputSettings, time.Time) error,
) (err error) {
	url, err := ctx.databaseURL()
	if err != nil {
		return err
	}
	deadline := time.Now().Add(brokerDBBudget)
	path, err := config.DatabasePath(url)
	if err != nil {
		return failure.Failure(err)
	}
	conn, err := storage.Invocation(path, deadline)
	if err != nil {
		return failure.Failure(err)
	}
	defer func() { err = errors.Join(err, conn.Close()) }()
	return work(conn, lifecycle.InputSettings{DatabaseURL: url, ExplicitDatabaseURL: ctx.explicitDatabaseURL}, deadline)
}

func emitPermissionInspection(out io.Writer, inspection control.InputInspection, missing []lifecycle.MissingEvidence, jsonOutput bool) error {
	if jsonOutput {
		type requestJSON struct {
			control.InputInspection
			MissingEvidence []lifecycle.MissingEvidence `json:"missing_evidence"`
		}
		return writeBrokerJSON(out, struct {
			Request requestJSON `json:"request"`
		}{Request: requestJSON{InputInspection: inspection, MissingEvidence: missing}})
	}
	answers := slices.Clone(inspection.SupportedDecisions)
	for _, choice := range inspection.SupportedChoices {
		answers = append(answers, choice.ChoiceID)
	}
	answerText := "-"
	if len(answers) != 0 {
		answerText = strings.Join(answers, ",")
	}
	var text strings.Builder
	fmt.Fprintf(&text, "Permission: interaction=%d event=%d member=%d run=%d epoch=%d visibility=%s answers=%s\n",
		inspection.InteractionID, inspection.EventID, inspection.MemberID, inspection.RunID, inspection.OwnerEpoch, inspection.Visibility, answerText)
	fmt.Fprintf(&text, "Request: token=%s output_seq=%d rule=%s\n", permissionOptional(inspection.RequestToken),
		inspection.OutputSeq, permissionOptional(inspection.AnswerRuleID))
	if inspection.CapabilityReason != nil {
		fmt.Fprintf(&text, "Capability: %s\n", *inspection.CapabilityReason)
	}
	if len(missing) > 0 {
		names := make([]string, len(missing))
		for i, field := range missing {
			names[i] = string(field)
		}
		fmt.Fprintf(&text, "Missing evidence: %s\n", strings.Join(names, ","))
	}
	return writeOutput(out, text.String())
}

func emitPermissionResponse(out io.Writer, response control.InputPermissionResponse, jsonOutput bool) error {
	var err error
	if jsonOutput {
		err = writeBrokerJSON(out, struct {
			Response control.InputPermissionResponse `json:"response"`
		}{Response: response})
	} else {
		sequence := "-"
		if response.OutputSeq != nil {
			sequence = strconv.FormatUint(*response.OutputSeq, 10)
		}
		text := fmt.Sprintf("Permission response: interaction=%d run=%d decision=%s choice=%s status=%s stage=%s output_seq=%s\n",
			response.InteractionID, response.RunID, permissionOptional(response.Decision), permissionOptional(response.Choice),
			response.Status, response.Stage, sequence)
		if response.Reason != nil {
			text += "Reason: " + *response.Reason + "\n"
		}
		err = writeOutput(out, text)
	}
	if err != nil || response.Status == "accepted" {
		return err
	}
	if response.Reason == nil {
		return errors.New("nonaccepted permission response requires a reason")
	}
	return fmt.Errorf("permission response %s for interaction %d: %s", response.Status, response.InteractionID, *response.Reason)
}

func permissionOptional(value *string) string {
	if value == nil {
		return "-"
	}
	return *value
}
