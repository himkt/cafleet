package cli

import (
	"errors"
	"fmt"
	"io"
	"maps"
	"os"
	"slices"
	"strings"
	"syscall"
	"unicode/utf8"

	"github.com/himkt/cafleet"
	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/lifecycle"
)

const databaseHelp = "SQLite database URL `sqlite:///<path>` [default: the running version's database under ~/.local/share/cafleet]"

type commandSpec struct {
	usage    string
	help     string
	options  []string
	children map[string]commandSpec
	run      func(commandContext, []string) error
	validate func(*commandContext, []string) error
}

func (spec commandSpec) isLeaf() bool { return spec.run != nil || spec.validate != nil }

func validateArguments[T any](parse func(*commandContext, []string) (T, error)) func(*commandContext, []string) error {
	return func(ctx *commandContext, args []string) error {
		_, err := parse(ctx, args)
		return err
	}
}

func rootCommand() commandSpec {
	return commandSpec{
		usage:   "cafleet [OPTIONS] <COMMAND>",
		options: []string{"--version", "-V"},
		help: `CAFleet — CLI for the message broker and member registry.

Usage: cafleet [OPTIONS] <COMMAND>

Commands:
  launch      ` + directorLaunchSummary + `
  setup       ` + setupSummary + `
  doctor      ` + doctorSummary + `
  fleet       Fleet lifecycle
  member      ` + memberSummary + `
  message     Durable point-to-point messages
  event       ` + eventSummary + `
  input       ` + inputSummary + `
  permission  ` + permissionSummary + `
  help        Print this message or the help of the given subcommand(s)

Options:
      --database-url <URL>  ` + databaseHelp + `
  -h, --help                Print help
  -V, --version             Print version
`,
		children: rootCommands(),
	}
}

func rootCommands() map[string]commandSpec {
	commands := brokerCommands()
	maps.Copy(commands, memberCommands())
	commands["launch"] = directorLaunchCommand
	commands["__member-run"] = memberRunnerCommand()
	commands["internal-lookup"] = lookupCommand
	commands["event"] = eventCommand
	commands["input"] = inputCommand
	commands["permission"] = permissionCommand
	commands["setup"] = setupCommand
	commands["doctor"] = doctorCommand
	return commands
}

type commandContext struct {
	explicitDatabaseURL   *string
	stdin                 io.Reader
	stdout                io.Writer
	stderr                io.Writer
	submitMemberInput     memberInputSubmit
	directorLaunch        directorLaunchInputs
	spec                  commandSpec
	databaseAtLevel       bool
	repeatedDatabaseURL   bool
	ancestorDatabaseError error
}

func (ctx commandContext) databaseURL() (string, error) {
	if ctx.ancestorDatabaseError != nil {
		return "", ctx.ancestorDatabaseError
	}
	return config.DatabaseURL(ctx.explicitDatabaseURL)
}

func (ctx commandContext) databasePath() (string, error) {
	url, err := ctx.databaseURL()
	if err != nil {
		return "", err
	}
	return config.DatabasePath(url)
}

type commandResult struct {
	status int
	text   string
}

func (r commandResult) Error() string { return r.text }

func nativeExit(status int, err error) error {
	if err != nil {
		return err
	}
	if status != 0 {
		return commandResult{status: status}
	}
	return nil
}

func usageError(usage, format string, args ...any) error {
	text := "error: " + fmt.Sprintf(format, args...)
	if usage != "" {
		text += "\n\nUsage: " + usage
	}
	return commandResult{2, text + "\n\nFor more information, try '--help'.\n"}
}

func writeOutput(out io.Writer, text string) error {
	n, err := io.WriteString(out, text)
	if err == nil && n != len(text) {
		err = io.ErrShortWrite
	}
	if err == nil || errors.Is(err, syscall.EPIPE) {
		return nil
	}
	return fmt.Errorf("failed to write output: %w", err)
}

func Run(args []string, stdout, stderr io.Writer) int {
	return runWithMemberInput(args, os.Stdin, stdout, stderr, lifecycle.SubmitWrappedInput)
}

func runWithMemberInput(args []string, stdin io.Reader, stdout, stderr io.Writer, submit memberInputSubmit) int {
	return runCommand(args, commandContext{
		stdin: stdin, stdout: stdout, stderr: stderr, submitMemberInput: submit,
		directorLaunch: systemDirectorLaunch(),
	})
}

func runWithDirectorLaunch(args []string, stdin io.Reader, stdout, stderr io.Writer, launch directorLaunchInputs) int {
	return runCommand(args, commandContext{
		stdin: stdin, stdout: stdout, stderr: stderr, submitMemberInput: lifecycle.SubmitWrappedInput,
		directorLaunch: launch,
	})
}

func runCommand(args []string, ctx commandContext) int {
	err := routeCommand(rootCommand(), ctx, args, "", func(_ string, ctx commandContext, args []string) error {
		return ctx.spec.run(ctx, args)
	})
	var result commandResult
	if errors.As(err, &result) {
		if result.status != 0 {
			if result.text != "" {
				fmt.Fprint(ctx.stderr, result.text)
			}
			return result.status
		}
		err = writeOutput(ctx.stdout, result.text)
	}
	if err != nil {
		fmt.Fprintf(ctx.stderr, "Error: %v\n", err)
		return 1
	}
	return 0
}

func routeCommand(spec commandSpec, ctx commandContext, args []string, path string, leaf func(string, commandContext, []string) error) error {
	ctx.spec = spec
	ctx.databaseAtLevel = false
	ctx.repeatedDatabaseURL = false
	if spec.isLeaf() {
		return leaf(path, ctx, args)
	}
	for len(args) > 0 {
		rest, handled, err := ctx.consumeCommon(args)
		if err != nil {
			return err
		}
		if handled {
			args = rest
			continue
		}
		switch {
		case path == "" && (args[0] == "--version" || args[0] == "-V"):
			if ctx.repeatedDatabaseURL {
				return ctx.databaseRepeatError()
			}
			return commandResult{0, "cafleet " + cafleet.Version + "\n"}
		case args[0] == "help":
			return commandHelp(spec, args[1:])
		default:
			if child, ok := spec.children[args[0]]; ok {
				if ctx.repeatedDatabaseURL {
					ctx.ancestorDatabaseError = ctx.databaseRepeatError()
				}
				childPath := args[0]
				if path != "" {
					childPath = path + " " + childPath
				}
				return routeCommand(child, ctx, args[1:], childPath, leaf)
			}
			if strings.HasPrefix(args[0], "-") {
				if len(args) > 1 {
					name, _, _ := strings.Cut(args[0], "=")
					if child, ok := spec.children[args[1]]; ok && slices.Contains(child.options, name) {
						return usageError(spec.usage, "unexpected argument '%s' found\n\n  tip: '%s %s' exists", name, args[1], name)
					}
				}
				return unexpectedOption(spec.usage, args[0])
			}
			return usageError(spec.usage, "unrecognized subcommand '%s'", args[0])
		}
	}
	if ctx.repeatedDatabaseURL {
		return ctx.databaseRepeatError()
	}
	return commandResult{2, spec.help}
}

func commandHelp(spec commandSpec, names []string) error {
	for _, name := range names {
		child, ok := spec.children[name]
		if !ok {
			return usageError(spec.usage, "unrecognized subcommand '%s'", name)
		}
		spec = child
	}
	return commandResult{0, spec.help}
}

func (ctx *commandContext) consumeCommon(args []string) ([]string, bool, error) {
	name, inline, assigned := strings.Cut(args[0], "=")
	switch name {
	case "--database-url":
		if !assigned {
			if len(args) < 2 || !optionValue(args[1]) {
				return nil, true, ctx.missingOptionValue(args[1:], "--database-url <URL>", "")
			}
			inline = args[1]
			args = args[1:]
		}
		if !utf8.ValidString(inline) {
			return nil, true, usageError(ctx.spec.usage, "invalid UTF-8 was detected in one or more arguments")
		}
		if ctx.databaseAtLevel {
			if ctx.spec.isLeaf() {
				return nil, true, ctx.databaseRepeatError()
			}
			ctx.repeatedDatabaseURL = true
			return args[1:], true, nil
		}
		ctx.explicitDatabaseURL = &inline
		ctx.databaseAtLevel = true
		return args[1:], true, nil
	case "--help":
		if assigned {
			command, arguments, _ := strings.Cut(ctx.spec.usage, " [OPTIONS]")
			if ctx.databaseAtLevel {
				command += " --database-url <URL>"
			}
			return nil, true, usageError(command+" --help"+arguments, "unexpected value '%s' for '--help' found; no more were expected", inline)
		}
		return nil, true, ctx.optionHelp()
	default:
		if strings.HasPrefix(args[0], "-h") {
			return nil, true, ctx.optionHelp()
		}
		return args, false, nil
	}
}

func (ctx commandContext) databaseRepeatError() error {
	return usageError(ctx.spec.usage, "the argument '--database-url <URL>' cannot be used multiple times")
}

func (ctx commandContext) optionHelp() error {
	if ctx.repeatedDatabaseURL {
		return ctx.databaseRepeatError()
	}
	return commandResult{0, ctx.spec.help}
}

func optionValue(arg string) bool { return arg == "-" || !strings.HasPrefix(arg, "-") }

func (ctx commandContext) missingOptionValue(next []string, option, choices string) error {
	if len(next) > 0 {
		name, _, _ := strings.Cut(next[0], "=")
		if name == "--" && len(next) > 1 {
			return usageError(ctx.spec.usage, "unexpected argument '%s' found", next[1])
		}
		if ctx.spec.options != nil && name != "--" && name != "--help" && name != "--database-url" &&
			!strings.HasPrefix(name, "-h") && !slices.Contains(ctx.spec.options, name) {
			return unexpectedOption(ctx.spec.usage, name)
		}
	}
	return invalidOptionValue(option, "", choices)
}

func unexpectedOption(usage, argument string) error {
	if strings.HasPrefix(argument, "--") {
		argument, _, _ = strings.Cut(argument, "=")
	} else if strings.HasPrefix(argument, "-") && len(argument) > 1 {
		_, size := utf8.DecodeRuneInString(argument[1:])
		argument = argument[:1+size]
	}
	return usageError(usage, "unexpected argument '%s' found", argument)
}

func invalidOptionValue(option, value, choices string) error {
	if choices != "" {
		return usageError("", "invalid value '%s' for '%s' (possible values: %s)", value, option, choices)
	}
	return usageError("", "invalid value '%s' for '%s'", value, option)
}
