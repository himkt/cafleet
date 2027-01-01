package cli

import (
	"strings"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/lookup"
)

const (
	lookupCLIPath     = "cafleet internal-lookup"
	lookupCLIArgument = "<BACKEND>"
	lookupCLIUsage    = lookupCLIPath + " [OPTIONS] " + lookupCLIArgument
)

var lookupCommand = commandSpec{
	usage: lookupCLIUsage,
	help: "Usage: " + lookupCLIUsage + "\n\nArguments:\n  " + lookupCLIArgument + "  \n\nOptions:\n" +
		brokerDatabaseHelp + brokerHelpOption,
	run:      runLookup,
	validate: validateArguments(parseLookupArguments),
}

func parseLookupArguments(ctx *commandContext, args []string) (string, error) {
	var backend string
	var found, literal bool
	for len(args) != 0 {
		arg := args[0]
		if !literal {
			if arg == "--" {
				literal = true
				args = args[1:]
				continue
			}
			rest, handled, err := ctx.consumeCommon(args)
			if err != nil {
				return "", err
			}
			if handled {
				args = rest
				continue
			}
			if arg != "-" && strings.HasPrefix(arg, "-") {
				name, _, _ := strings.Cut(arg, "=")
				if !strings.HasPrefix(name, "--") && len(name) > 1 {
					_, size := utf8.DecodeRuneInString(name[1:])
					name = name[:1+size]
				}
				usage := lookupCLIUsage
				if found || ctx.databaseAtLevel {
					usage = lookupUsedArguments(ctx)
				}
				return "", usageError(usage, "unexpected argument '%s' found\n\n  tip: to pass '%s' as a value, use '-- %s'", name, name, name)
			}
		}
		if found {
			return "", usageError(lookupCLIUsage, "unexpected argument '%s' found", arg)
		}
		if !utf8.ValidString(arg) {
			return "", usageError("", "invalid UTF-8 was detected in one or more arguments")
		}
		backend, found = arg, true
		args = args[1:]
	}
	if !found {
		return "", usageError(lookupUsedArguments(ctx), "the following required arguments were not provided: %s", lookupCLIArgument)
	}
	return backend, ctx.ancestorDatabaseError
}

func lookupUsedArguments(ctx *commandContext) string {
	usage := lookupCLIPath
	if ctx.databaseAtLevel {
		usage += " " + brokerDatabaseOption
	}
	return usage + " " + lookupCLIArgument
}

func runLookup(ctx commandContext, args []string) error {
	backend, err := parseLookupArguments(&ctx, args)
	if err != nil {
		return err
	}
	return writeBrokerJSON(ctx.stdout, lookup.Hook(backend, ctx.stdin))
}
