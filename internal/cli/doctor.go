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
	run: runDoctor,
}

func runDoctor(ctx commandContext, args []string) error {
	var jsonOutput bool
	for len(args) > 0 {
		if args[0] == "--" {
			if len(args) > 1 {
				return usageError(doctorCommandUsage, "unexpected argument '%s' found", args[1])
			}
			break
		}
		rest, handled, err := ctx.consumeCommon(args)
		if err != nil {
			return err
		}
		if handled {
			args = rest
			continue
		}
		name, value, assigned := strings.Cut(args[0], "=")
		if name != "--json" {
			return unexpectedOption(doctorCommandUsage, args[0])
		}
		if assigned {
			return usageError("cafleet doctor --json", "unexpected value '%s' for '--json' found; no more were expected", value)
		}
		if jsonOutput {
			return usageError(doctorCommandUsage, "the argument '--json' cannot be used multiple times")
		}
		jsonOutput = true
		args = args[1:]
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
