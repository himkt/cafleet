package cli

import (
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"

	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/install"
	"github.com/himkt/cafleet/internal/storage"
)

const setupSummary = "Initialize the version's database and install embedded coding-agent skills/presets"
const setupCommandUsage = "cafleet setup [OPTIONS]"
const setupAgentFlag = "--coding-agent"
const setupAgentOption = setupAgentFlag + " <AGENT>..."

var setupCommand = commandSpec{
	usage:   setupCommandUsage,
	options: []string{setupAgentFlag},
	help: setupSummary + `

Usage: ` + setupCommandUsage + `

Options:
      ` + setupAgentOption + `  Install selected backends' assets (repeatable; default: every backend) [possible values: ` + strings.Join(install.Agents(), ", ") + `]
      --database-url <URL>       ` + databaseHelp + `
  -h, --help                     Print help
`,
	run:      runSetup,
	validate: validateArguments(parseSetupArguments),
}

func runSetup(ctx commandContext, args []string) error {
	selected, err := parseSetupArguments(&ctx, args)
	if err != nil {
		return err
	}
	return executeSetup(ctx, selected)
}

func parseSetupArguments(ctx *commandContext, args []string) ([]string, error) {
	var selected []string
	agents := install.Agents()
	choices := strings.Join(agents, ", ")
	for len(args) > 0 {
		if args[0] == "--" {
			if len(args) > 1 {
				return nil, usageError(setupCommandUsage, "unexpected argument '%s' found", args[1])
			}
			break
		}
		rest, handled, err := ctx.consumeCommon(args)
		if err != nil {
			return nil, err
		}
		if handled {
			args = rest
			continue
		}
		name, inline, assigned := strings.Cut(args[0], "=")
		if name != setupAgentFlag {
			return nil, unexpectedOption(setupCommandUsage, args[0])
		}
		args = args[1:]
		var values []string
		if assigned {
			values = []string{inline}
		} else {
			count := 0
			for count < len(args) && optionValue(args[count]) {
				count++
			}
			values, args = args[:count], args[count:]
			if len(values) == 0 {
				return nil, ctx.missingOptionValue(args, setupAgentOption, choices)
			}
		}
		for _, agent := range values {
			if !slices.Contains(agents, agent) {
				return nil, invalidOptionValue(setupAgentOption, agent, choices)
			}
			selected = append(selected, agent)
		}
	}
	return selected, nil
}

func executeSetup(ctx commandContext, selected []string) error {
	url, err := ctx.databaseURL()
	if err != nil {
		return err
	}
	home, err := config.Home()
	if err != nil {
		return err
	}
	path, err := config.DatabasePath(url)
	if err != nil {
		return err
	}
	applied, err := storage.Prepare(path)
	if err != nil {
		return err
	}
	prefix := "Database already initialized at"
	if applied {
		prefix = "Initialized database at"
	}
	if err := writeOutput(ctx.stdout, prefix+" "+path+".\n"); err != nil {
		return err
	}
	executable, err := os.Executable()
	if err != nil {
		return err
	}
	executable, err = filepath.EvalSymlinks(executable)
	if err != nil {
		return err
	}
	if !filepath.IsAbs(executable) {
		return fmt.Errorf("current executable path is not absolute: %q", executable)
	}
	return install.Selected(home, executable, selected, ctx.stdout)
}
