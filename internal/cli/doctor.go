package cli

import (
	"strings"

	"github.com/himkt/cafleet/internal/doctor"
)

const doctorSummary = "Report independent environment, database and backend checks"
const doctorCommandUsage = "cafleet doctor [OPTIONS]"

var doctorCommand = commandSpec{
	usage:   doctorCommandUsage,
	options: []string{"--json"},
	help: doctorSummary + `

Usage: ` + doctorCommandUsage + `

Options:
      --database-url <URL>  ` + databaseHelp + `
      --json                Output in JSON format
  -h, --help                Print help
`,
	run:      runDoctor,
	validate: validateArguments(parseDoctorArguments),
}

func runDoctor(ctx commandContext, args []string) error {
	jsonOutput, err := parseDoctorArguments(&ctx, args)
	if err != nil {
		return err
	}
	databaseURL, err := ctx.databaseURL()
	if err != nil {
		return err
	}
	line, err := doctor.Report(databaseURL, ctx.explicitDatabaseURL != nil, jsonOutput)
	if line != "" {
		if writeErr := writeOutput(ctx.stdout, line+"\n"); writeErr != nil {
			return writeErr
		}
	}
	return err
}

func parseDoctorArguments(ctx *commandContext, args []string) (bool, error) {
	var jsonOutput bool
	for len(args) > 0 {
		if args[0] == "--" {
			if len(args) > 1 {
				return false, usageError(doctorCommandUsage, "unexpected argument '%s' found", args[1])
			}
			break
		}
		rest, handled, err := ctx.consumeCommon(args)
		if err != nil {
			return false, err
		}
		if handled {
			args = rest
			continue
		}
		name, value, assigned := strings.Cut(args[0], "=")
		if name != "--json" {
			return false, unexpectedOption(doctorCommandUsage, args[0])
		}
		if assigned {
			return false, usageError("cafleet doctor --json", "unexpected value '%s' for '--json' found; no more were expected", value)
		}
		if jsonOutput {
			return false, usageError(doctorCommandUsage, "the argument '--json' cannot be used multiple times")
		}
		jsonOutput = true
		args = args[1:]
	}
	return jsonOutput, nil
}
