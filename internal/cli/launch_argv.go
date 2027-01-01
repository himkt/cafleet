package cli

import (
	"errors"
	"strings"
	"unicode/utf8"
)

var errAncestorCommand = errors.New("cannot identify ancestor CAFleet command")

func ancestorCommand() commandSpec {
	root := rootCommand()
	root.children["launch"] = commandSpec{
		usage:    "cafleet launch [--database-url URL] -- COMMAND [ARG...]",
		validate: validateArguments(parseLaunchArguments),
	}
	root.children["internal-lookup"] = commandSpec{
		usage:    "cafleet internal-lookup [OPTIONS] <BACKEND>",
		validate: validateLookupArguments,
	}
	return root
}

func isLaunchArgv(argv []string) (bool, error) {
	for _, arg := range argv {
		if !utf8.ValidString(arg) {
			return false, errAncestorCommand
		}
	}
	if len(argv) == 0 {
		return false, errAncestorCommand
	}
	var launch bool
	err := routeCommand(ancestorCommand(), commandContext{}, argv[1:], "", func(path string, ctx commandContext, args []string) error {
		if ctx.spec.validate == nil {
			return errAncestorCommand
		}
		if err := ctx.spec.validate(&ctx, args); err != nil {
			return err
		}
		launch = path == "launch"
		return ctx.ancestorDatabaseError
	})
	if err != nil {
		return false, errAncestorCommand
	}
	return launch, nil
}

func parseLaunchArguments(ctx *commandContext, args []string) ([]string, error) {
	for len(args) > 0 {
		if args[0] == "--" {
			break
		}
		rest, handled, err := ctx.consumeCommon(args)
		if err != nil {
			return nil, err
		}
		if !handled {
			return nil, unexpectedOption(ctx.spec.usage, args[0])
		}
		args = rest
	}
	if len(args) < 2 {
		return nil, usageError(ctx.spec.usage, "the following required arguments were not provided: <COMMAND>")
	}
	return args[1:], nil
}

func validateLookupArguments(ctx *commandContext, args []string) error {
	var seenBackend, literal bool
	for len(args) > 0 {
		if !literal {
			if args[0] == "--" {
				literal = true
				args = args[1:]
				continue
			}
			rest, handled, err := ctx.consumeCommon(args)
			if err != nil {
				return err
			}
			if handled {
				args = rest
				continue
			}
		}
		if seenBackend || !literal && args[0] != "-" && strings.HasPrefix(args[0], "-") {
			return errAncestorCommand
		}
		seenBackend = true
		args = args[1:]
	}
	if !seenBackend {
		return errAncestorCommand
	}
	return nil
}
