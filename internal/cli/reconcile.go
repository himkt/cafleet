package cli

import (
	"errors"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/storage"
)

const (
	inputReconcileSummary       = "Record an evidence-based input disposition under synchronized ownership"
	inputReconcileName          = "input reconcile"
	inputReconcilePath          = "cafleet " + inputReconcileName
	reconcileDirectorFlag       = "--from-member-id"
	reconcileDispositionFlag    = "--disposition"
	reconcileEvidenceFlag       = "--evidence-ref"
	reconcileDirectorOption     = reconcileDirectorFlag + " <DIRECTOR_MEMBER_ID>"
	reconcileDispositionOption  = reconcileDispositionFlag + " <DISPOSITION>"
	reconcileEvidenceOption     = reconcileEvidenceFlag + " <EVIDENCE_REF>"
	reconcileDispositionChoices = "submitted, not-submitted, abandoned-uncertain"
	inputReconcileArguments     = " " + reconcileDirectorOption + " " + reconcileDispositionOption + " " + reconcileEvidenceOption
	inputReconcileUsage         = inputReconcilePath + " [OPTIONS]" + inputReconcileArguments + " " + inputIDArgument
)

var inputReconcileCommand = commandSpec{
	usage:   inputReconcileUsage,
	options: []string{reconcileDirectorFlag, reconcileDispositionFlag, reconcileEvidenceFlag, "--json"},
	help: inputReconcileSummary + `

Usage: ` + inputReconcileUsage + `

Arguments:
  <INPUT_ID>  The programmatic-input receipt to settle

Options:
      --database-url <URL>
          ` + databaseHelp + `
      --from-member-id <DIRECTOR_MEMBER_ID>
          The root Director issuing this Director-only command
      --disposition <DISPOSITION>
          The observed input disposition to record [possible values: ` + reconcileDispositionChoices + `]
      --evidence-ref <EVIDENCE_REF>
          Reference to the Director's recorded evidence for the disposition
      --json
          Output in JSON format
  -h, --help
          Print help
`,
	run:      runInputReconcile,
	validate: validateArguments(parseInputReconcile),
}

type inputReconcileOptions struct {
	inputID, directorID int64
	disposition         broker.InputDisposition
	evidenceRef         string
	jsonOutput          bool
	usedOptions         []string
}

func parseInputReconcile(ctx *commandContext, args []string) (inputReconcileOptions, error) {
	var options inputReconcileOptions
	literal := false
	for len(args) != 0 {
		arg := args[0]
		if !literal && arg == "--" {
			literal = true
			args = args[1:]
			continue
		}
		if !literal {
			rest, handled, err := ctx.consumeCommon(args)
			if err != nil {
				return options, err
			}
			if handled {
				options.usedOptions = append(options.usedOptions, brokerDatabaseOption)
				args = rest
				continue
			}
			if strings.HasPrefix(arg, "-") && arg != "-" {
				args, err = options.parseOption(*ctx, args)
				if err != nil {
					return options, err
				}
				continue
			}
		}
		if options.inputID != 0 {
			return options, usageError(inputReconcileUsage, "unexpected argument '%s' found", arg)
		}
		if !utf8.ValidString(arg) {
			return options, usageError("", "invalid UTF-8 was detected in one or more arguments")
		}
		id, err := parseAssignedID(arg, inputIDArgument)
		if err != nil {
			return options, err
		}
		options.inputID = id
		args = args[1:]
	}
	return options, options.missingArguments()
}

func (options *inputReconcileOptions) parseOption(ctx commandContext, args []string) ([]string, error) {
	name, value, assigned := strings.Cut(args[0], "=")
	var label, choices string
	var present bool
	switch name {
	case reconcileDirectorFlag:
		label, present = reconcileDirectorOption, options.directorID != 0
	case reconcileDispositionFlag:
		label, present, choices = reconcileDispositionOption, options.disposition != "", reconcileDispositionChoices
	case reconcileEvidenceFlag:
		label, present = reconcileEvidenceOption, options.evidenceRef != ""
	case "--json":
		if assigned {
			usage := inputReconcilePath + inputReconcileArguments + " --json " + inputIDArgument
			if ctx.databaseAtLevel {
				usage = inputReconcilePath + " <" + strings.Join([]string{
					strings.Trim(inputIDArgument, "<>"), reconcileDirectorOption, reconcileDispositionOption, reconcileEvidenceOption, "--json",
				}, "|") + ">"
			}
			return nil, usageError(usage,
				"unexpected value '%s' for '--json' found; no more were expected", value)
		}
		if options.jsonOutput {
			return nil, usageError(inputReconcileUsage, "the argument '--json' cannot be used multiple times")
		}
		options.jsonOutput = true
		options.usedOptions = append(options.usedOptions, name)
		return args[1:], nil
	default:
		usage := inputReconcileUsage
		if options.inputID != 0 || options.directorID != 0 || options.disposition != "" || options.evidenceRef != "" || len(options.usedOptions) != 0 {
			usage = options.compactUsage()
		}
		if !strings.HasPrefix(name, "--") && len(name) > 1 {
			_, size := utf8.DecodeRuneInString(name[1:])
			name = name[:1+size]
		}
		return nil, usageError(usage, "unexpected argument '%s' found\n\n  tip: to pass '%s' as a value, use '-- %s'", name, name, name)
	}
	args = args[1:]
	if !assigned {
		if len(args) == 0 || !optionValue(args[0]) {
			return nil, ctx.missingOptionValue(args, label, choices)
		}
		value, args = args[0], args[1:]
	}
	if present {
		return nil, usageError(inputReconcileUsage, "the argument '%s' cannot be used multiple times", label)
	}
	if !utf8.ValidString(value) {
		return nil, usageError("", "invalid UTF-8 was detected in one or more arguments")
	}
	return args, options.setOption(name, value)
}

func (options *inputReconcileOptions) setOption(name, value string) error {
	switch name {
	case reconcileDirectorFlag:
		id, err := parseBrokerID(value, reconcileDirectorOption)
		if err != nil {
			return err
		}
		if id <= 0 {
			return usageError("", "invalid value '%s' for '%s': %d is not in 1..9223372036854775807", value, reconcileDirectorOption, id)
		}
		options.directorID = id
	case reconcileDispositionFlag:
		switch value {
		case "submitted":
			options.disposition = "submitted"
		case "not-submitted":
			options.disposition = "not_submitted"
		case "abandoned-uncertain":
			options.disposition = "abandoned_uncertain"
		default:
			return invalidOptionValue(reconcileDispositionOption, value, reconcileDispositionChoices)
		}
	case reconcileEvidenceFlag:
		if strings.TrimSpace(value) == "" {
			return usageError("", "invalid value '%s' for '%s': a nonempty evidence reference is required", value, reconcileEvidenceOption)
		}
		options.evidenceRef = value
	default:
		panic("unexpected input reconcile option: " + name)
	}
	return nil
}

func (options inputReconcileOptions) missingArguments() error {
	var missing []string
	if options.directorID == 0 {
		missing = append(missing, reconcileDirectorOption)
	}
	if options.disposition == "" {
		missing = append(missing, reconcileDispositionOption)
	}
	if options.evidenceRef == "" {
		missing = append(missing, reconcileEvidenceOption)
	}
	if options.inputID == 0 {
		missing = append(missing, inputIDArgument)
	}
	if len(missing) == 0 {
		return nil
	}
	return usageError(options.compactUsage(), "the following required arguments were not provided: %s", strings.Join(missing, ", "))
}

func (options inputReconcileOptions) compactUsage() string {
	usage := inputReconcilePath + inputReconcileArguments
	if len(options.usedOptions) != 0 {
		usage += " " + strings.Join(options.usedOptions, " ")
	}
	return usage + " " + inputIDArgument
}

func runInputReconcile(ctx commandContext, args []string) (err error) {
	options, err := parseInputReconcile(&ctx, args)
	if err != nil {
		return err
	}
	deadline := time.Now().Add(brokerDBBudget)
	databaseURL, err := ctx.databaseURL()
	if err != nil {
		return err
	}
	path, err := config.DatabasePath(databaseURL)
	if err != nil {
		return err
	}
	conn, err := storage.Invocation(path, deadline)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, conn.Close()) }()
	if err := storage.WithBudget(conn, deadline, func() error {
		return requireDirector(conn, inputReconcileName, directorInputSubject, options.inputID, options.directorID)
	}); err != nil {
		return err
	}
	settings := lifecycle.InputSettings{DatabaseURL: databaseURL, ExplicitDatabaseURL: ctx.explicitDatabaseURL}
	input, err := lifecycle.ReconcileInput(conn, settings, options.inputID, options.disposition, options.evidenceRef, deadline)
	if errors.Is(err, lifecycle.ErrInvalidEvidence) {
		return commandResult{status: 2, text: "Error: " + err.Error() + "\n"}
	}
	if err != nil {
		return err
	}
	return writeInputOperation(ctx.stdout, input, options.jsonOutput)
}
