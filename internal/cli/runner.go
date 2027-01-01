package cli

import (
	"context"
	"errors"
	"os"
	"strings"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/runner"
	"github.com/himkt/cafleet/internal/terminal"
	"github.com/ncruces/go-sqlite3"
)

const (
	memberRunnerPath       = "cafleet __member-run"
	memberRunnerDescriptor = "--descriptor <ABSOLUTE_PATH>"
	memberRunnerUsage      = memberRunnerPath + " [OPTIONS] " + memberRunnerDescriptor
)

func memberRunnerCommandWith(service func(*sqlite3.Conn, string, artifact.LaunchDescriptor) (int, error)) commandSpec {
	spec := memberRunnerCommand()
	spec.run = func(ctx commandContext, args []string) error {
		return runMemberRunner(ctx, args, service)
	}
	return spec
}

func memberRunnerCommand() commandSpec {
	return commandSpec{
		usage:   memberRunnerUsage,
		options: []string{"--descriptor"},
		help: "Usage: " + memberRunnerUsage + "\n\nOptions:\n" +
			"      --database-url <URL>          " + databaseHelp + "\n" +
			"      " + memberRunnerDescriptor + "  \n" +
			"  -h, --help                        Print help\n",
		validate: validateArguments(parseMemberRunnerArguments),
		run: func(ctx commandContext, args []string) error {
			return runMemberRunner(ctx, args, func(conn *sqlite3.Conn, path string, _ artifact.LaunchDescriptor) (int, error) {
				return runNativeMember(ctx, conn, path)
			})
		},
	}
}

func parseMemberRunnerArguments(ctx *commandContext, args []string) (string, error) {
	var descriptor string
	var found bool
	for len(args) != 0 {
		if args[0] == "--" {
			if len(args) > 1 {
				return "", usageError(ctx.spec.usage, "unexpected argument '%s' found", args[1])
			}
			break
		}
		rest, handled, err := ctx.consumeCommon(args)
		if err != nil {
			return "", err
		}
		if handled {
			args = rest
			continue
		}
		name, value, assigned := strings.Cut(args[0], "=")
		if name != "--descriptor" {
			return "", unexpectedOption(ctx.spec.usage, args[0])
		}
		if !assigned {
			if len(args) < 2 || !optionValue(args[1]) {
				return "", ctx.missingOptionValue(args[1:], memberRunnerDescriptor, "")
			}
			value = args[1]
			args = args[1:]
		}
		if found {
			return "", usageError(ctx.spec.usage, "the argument '%s' cannot be used multiple times", memberRunnerDescriptor)
		}
		descriptor, found = value, true
		args = args[1:]
	}
	if !found {
		usage := memberRunnerPath
		if ctx.databaseAtLevel {
			usage += " " + brokerDatabaseOption
		}
		return "", usageError(usage+" "+memberRunnerDescriptor, "the following required arguments were not provided: %s", memberRunnerDescriptor)
	}
	return descriptor, ctx.ancestorDatabaseError
}

func runMemberRunner(ctx commandContext, args []string, service func(*sqlite3.Conn, string, artifact.LaunchDescriptor) (int, error)) error {
	path, err := parseMemberRunnerArguments(&ctx, args)
	if err != nil {
		return err
	}
	var status int
	err = withBrokerDatabase(ctx, func(conn *sqlite3.Conn) error {
		descriptor, err := artifact.LoadDescriptor(conn, path)
		if err != nil {
			return err
		}
		status, err = service(conn, path, descriptor)
		return err
	})
	return nativeExit(status, err)
}

func runNativeMember(ctx commandContext, conn *sqlite3.Conn, path string) (_ int, err error) {
	input, inputOK := ctx.stdin.(*os.File)
	output, outputOK := ctx.stdout.(*os.File)
	if !inputOK || !outputOK {
		return 0, errors.New("member runner requires native stdin and stdout")
	}
	outer, err := terminal.NewAttachedTerminal(input)
	if err != nil {
		return 0, err
	}
	defer func() { err = errors.Join(err, outer.Close()) }()
	if err := outer.ConfigureNonblocking(output); err != nil {
		return 0, err
	}
	return runner.RunMember(context.Background(), conn, path, outer)
}
