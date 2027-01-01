package cli

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"slices"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/director"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/terminal"
)

const (
	directorLaunchSummary = "Run a command in an interactive PTY inside tmux or herdr"
	directorLaunchUsage   = "cafleet launch [--database-url URL] -- COMMAND [ARG...]"
)

type directorLaunchRequest struct {
	databaseURL    *string
	cwd            string
	argv           []string
	stdin          io.Reader
	stdout, stderr io.Writer
}

type directorLaunchInputs struct {
	isTerminal        func(any) bool
	detectMultiplexer func() error
	workingDirectory  func() (string, error)
	runLoop           func(directorLaunchRequest) (int, error)
}

var directorLaunchCommand = commandSpec{
	usage: directorLaunchUsage,
	help: directorLaunchSummary + "\n\nUsage: " + directorLaunchUsage + `

Arguments:
  <COMMAND>...  Command followed by the arguments to forward literally

Options:
` + brokerDatabaseHelp + brokerHelpOption + `
Example
  cafleet launch -- codex resume
  cafleet launch -- codex --no-daemon --model MODEL

Director delivery waits for verified empty chat. Editing a staged notification cancels automatic Enter.
`,
	run:      runDirectorLaunch,
	validate: validateArguments(parseLaunchArguments),
}

func runDirectorLaunch(ctx commandContext, args []string) error {
	argv, err := parseLaunchArguments(&ctx, args)
	if err != nil {
		return err
	}
	if argv[0] == "" {
		return commandResult{2, "Error: cafleet launch requires a command after --\n"}
	}
	launch := ctx.directorLaunch
	if !launch.isTerminal(ctx.stdin) || !launch.isTerminal(ctx.stdout) {
		return errors.New("cafleet launch requires interactive stdin and stdout")
	}
	if err := launch.detectMultiplexer(); err != nil {
		return err
	}
	cwd, err := launch.workingDirectory()
	if err != nil {
		return fmt.Errorf("member runtime: %w", err)
	}
	executable, err := host.ResolveLaunchExecutable(argv[0], cwd)
	if err != nil {
		return err
	}
	if !utf8.ValidString(executable) {
		return errors.New("native executable path is not UTF-8")
	}
	argv = slices.Clone(argv)
	argv[0] = executable
	status, err := launch.runLoop(directorLaunchRequest{
		databaseURL: ctx.explicitDatabaseURL, cwd: cwd, argv: argv,
		stdin: ctx.stdin, stdout: ctx.stdout, stderr: ctx.stderr,
	})
	return nativeExit(status, err)
}

func systemDirectorLaunch() directorLaunchInputs {
	return directorLaunchInputs{
		isTerminal: func(stream any) bool {
			file, ok := stream.(*os.File)
			return ok && terminal.IsTerminal(file)
		},
		detectMultiplexer: detectDirectorLaunchMultiplexer,
		workingDirectory:  os.Getwd,
		runLoop:           runDirectorRelay,
	}
}

func detectDirectorLaunchMultiplexer() error {
	env, err := mux.ReadCallerEnvironment()
	if err != nil {
		return err
	}
	_, err = mux.DetectCallerBackend(env)
	return err
}

func runDirectorRelay(request directorLaunchRequest) (int, error) {
	return director.RunRelayTransport(context.Background(), director.RelayTransportOptions{
		Input: request.stdin.(*os.File), Output: request.stdout.(*os.File), Diagnostics: request.stderr,
		Native:            &exec.Cmd{Path: request.argv[0], Args: request.argv, Dir: request.cwd},
		ResolveAttachment: director.NewRelayAttachmentResolverWithParser(request.databaseURL, isLaunchArgv),
	})
}
