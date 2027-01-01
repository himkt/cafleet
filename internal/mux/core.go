package mux

import (
	"errors"
	"fmt"
	"regexp"
	"strings"
	"time"
)

type PaneTarget interface{ paneTarget() }

type NewWindowTarget struct {
	Session, WindowName string
}

func (NewWindowTarget) paneTarget() {}

type ColumnTarget struct {
	Session, WindowID string
	ManagedPanes      []string
	DirectorPane      *string
	Split             ColumnSplit
}

func (ColumnTarget) paneTarget() {}

type ColumnSplit struct {
	Direction SplitDirection
	Anchor    string
}

type SplitDirection string

const (
	SplitRightOf SplitDirection = "right_of"
	SplitBelow   SplitDirection = "below"
)

type SpawnedPane struct {
	PaneID, WindowID string
}

type CommandRunner interface {
	BinaryExists(name string) bool
	Run(argv []string) (string, error)
	RunFor(argv []string, timeout time.Duration) (string, error)
}

type RunFailureKind string

const (
	RunBinaryNotFound RunFailureKind = "binary not found"
	RunNotStarted     RunFailureKind = "command was not started"
	RunTimeout        RunFailureKind = "command timed out at the pane input deadline"
	RunFailed         RunFailureKind = "command failed"
)

type RunFailure struct {
	Kind   RunFailureKind
	Detail string
}

func (err *RunFailure) Error() string {
	if err.Detail == "" {
		return string(err.Kind)
	}
	return string(err.Kind) + ": " + err.Detail
}

type PaneCleanupKind string

const (
	CleanupAttempted                    PaneCleanupKind = "attempted"
	CleanupClosedWithRestorationFailure PaneCleanupKind = "closed_with_restoration_failure"
	CleanupUnknown                      PaneCleanupKind = "unknown"
)

type PaneCleanup struct {
	Kind           PaneCleanupKind
	PaneID, Detail string
}

type Error struct {
	Message           string
	Cleanup           *PaneCleanup
	SubmissionStarted bool
}

func (err *Error) Error() string {
	if err.Cleanup == nil {
		return err.Message
	}
	cleanup := err.Cleanup
	switch cleanup.Kind {
	case CleanupAttempted:
		if cleanup.Detail != "" {
			return fmt.Sprintf("%s\ncleanup failed for pane %s: %s", err.Message, cleanup.PaneID, cleanup.Detail)
		}
		return err.Message
	case CleanupClosedWithRestorationFailure:
		return fmt.Sprintf("%s\npane %s was closed; layout restoration failed: %s", err.Message, cleanup.PaneID, cleanup.Detail)
	case CleanupUnknown:
		return err.Message + "\npane ID unknown; pane cleanup unconfirmed"
	default:
		panic("unknown pane cleanup kind: " + cleanup.Kind)
	}
}

type Core struct {
	server   CallerServer
	flag     string
	runner   CommandRunner
	paneGone func(string) bool
	now      func() time.Time
}

func NewCore(server CallerServer, runner CommandRunner, paneGone func(string) bool, now func() time.Time) Core {
	var flag string
	switch server.Backend {
	case tmux:
		flag = "-S"
	case herdr:
		flag = "--session"
	default:
		panic("unknown multiplexer backend: " + server.Backend)
	}
	return Core{server: server, flag: flag, runner: runner, paneGone: paneGone, now: now}
}

func (core Core) Argv(binary string, args ...string) []string {
	return append([]string{binary, core.flag, core.server.Name}, args...)
}

func (core Core) EnsureAvailable() error {
	if !core.runner.BinaryExists(core.server.Backend) {
		return &Error{Message: core.server.Backend + " binary not found on PATH"}
	}
	return nil
}

func (core Core) Run(argv []string) (string, error) {
	out, err := core.runner.Run(argv)
	if err != nil {
		cause, _ := core.commandError(argv, err)
		return "", cause
	}
	return out, nil
}

func (core Core) RunCreatingPane(argv []string) (string, error) {
	out, err := core.runner.Run(argv)
	if err == nil {
		return out, nil
	}
	cause, started := core.commandError(argv, err)
	if started {
		cause.Cleanup = &PaneCleanup{Kind: CleanupUnknown}
	}
	return "", cause
}

func (core Core) RunToleratingMissing(argv []string) error {
	_, err := core.runner.Run(argv)
	if err == nil {
		return nil
	}
	var failure *RunFailure
	if core.paneGone != nil && errors.As(err, &failure) && failure.Kind == RunFailed && core.paneGone(failure.Detail) {
		return nil
	}
	cause, _ := core.commandError(argv, err)
	return cause
}

func (core Core) SendKeys(argv []string, deadline time.Time) error {
	remaining := deadline.Sub(core.now())
	if remaining <= 0 {
		return &Error{Message: "operation exceeded its deadline"}
	}
	output, err := core.runner.RunFor(argv, remaining)
	if err != nil {
		cause, started := core.commandError(argv, err)
		cause.SubmissionStarted = started
		return cause
	}
	if strings.TrimSpace(output) != "" {
		return &Error{Message: core.server.Backend + " key acknowledgment was unreadable", SubmissionStarted: true}
	}
	return nil
}

func (core Core) commandError(argv []string, err error) (cause *Error, started bool) {
	var failure *RunFailure
	if !errors.As(err, &failure) {
		return &Error{Message: err.Error()}, true
	}
	name := core.server.Backend
	command := strings.Join(argv, " ")
	switch failure.Kind {
	case RunBinaryNotFound:
		return &Error{Message: fmt.Sprintf("%s binary not found: %s", name, failure.Detail)}, false
	case RunNotStarted:
		return &Error{Message: fmt.Sprintf("%s command was not started: %s: %s", name, failure.Detail, command)}, false
	case RunTimeout:
		return &Error{Message: fmt.Sprintf("%s command timed out at the pane input deadline: %s", name, command)}, true
	case RunFailed:
		return &Error{Message: fmt.Sprintf("%s command failed: %s\nstderr: %s", name, command, strings.TrimSpace(failure.Detail))}, true
	default:
		return &Error{Message: failure.Error()}, true
	}
}

type deadlineRunner struct {
	CommandRunner
	deadline time.Time
	now      func() time.Time
}

func WithDeadline(runner CommandRunner, deadline time.Time, now func() time.Time) CommandRunner {
	return deadlineRunner{CommandRunner: runner, deadline: deadline, now: now}
}

func (runner deadlineRunner) Run(argv []string) (string, error) {
	remaining, err := runner.remaining()
	if err != nil {
		return "", err
	}
	return runner.CommandRunner.RunFor(argv, remaining)
}

func (runner deadlineRunner) RunFor(argv []string, timeout time.Duration) (string, error) {
	remaining, err := runner.remaining()
	if err != nil {
		return "", err
	}
	return runner.CommandRunner.RunFor(argv, min(remaining, timeout))
}

func (runner deadlineRunner) remaining() (time.Duration, error) {
	remaining := runner.deadline.Sub(runner.now())
	if remaining <= 0 {
		return 0, &RunFailure{Kind: RunNotStarted, Detail: "command deadline expired before launch"}
	}
	return remaining, nil
}

type PaneReader interface {
	ReadPane(pane string, depth uint64) (string, error)
}

type PaneControl interface {
	PaneContext(pane string) (*PaneContext, error)
	ClosePane(pane string) error
}

var captureCSI = regexp.MustCompile(`\x1b\[[0-?]*[ -/]*[@-~]`)

const captureOverFetchLines = 1000

func CapturePane(reader PaneReader, pane string, lines int64) (string, error) {
	if lines <= 0 {
		return "", &Error{Message: fmt.Sprintf("capture_pane: lines must be positive, got %d", lines)}
	}
	raw, err := reader.ReadPane(pane, uint64(lines)+captureOverFetchLines)
	if err != nil {
		return "", err
	}
	for len(raw) > 0 {
		newline := strings.LastIndexByte(raw, '\n')
		if strings.TrimSpace(captureCSI.ReplaceAllString(raw[newline+1:], "")) != "" {
			break
		}
		if newline < 0 {
			return "", nil
		}
		raw = raw[:newline]
	}
	start := len(raw)
	for range lines {
		start = strings.LastIndexByte(raw[:start], '\n')
		if start < 0 {
			return raw, nil
		}
	}
	return raw[start+1:], nil
}

func RequirePaneContext(control PaneControl, target PaneContext) error {
	actual, err := control.PaneContext(target.PaneID)
	if err != nil {
		return err
	}
	if actual == nil || *actual != target {
		return &Error{Message: fmt.Sprintf("pane %s is missing or has changed placement in window %s", target.PaneID, target.WindowID)}
	}
	return nil
}

func CloseOwnedPane(control PaneControl, target PaneContext) error {
	actual, err := control.PaneContext(target.PaneID)
	if err != nil || actual == nil {
		return err
	}
	if *actual != target {
		return &Error{Message: fmt.Sprintf("pane %s has changed placement in window %s", target.PaneID, target.WindowID)}
	}
	return control.ClosePane(target.PaneID)
}

func MemberPaneName(memberID int64, memberName string) string {
	return fmt.Sprintf("%d - %s", memberID, memberName)
}

type PaneOwnership struct {
	pane            string
	closeAndRestore func(string) (restoreErr, closeErr error)
}

func OwnPane(pane string, closeAndRestore func(string) (restoreErr, closeErr error)) *PaneOwnership {
	if closeAndRestore == nil {
		panic("pane ownership requires a cleanup function")
	}
	return &PaneOwnership{pane: pane, closeAndRestore: closeAndRestore}
}

func (owner *PaneOwnership) take() func(string) (error, error) {
	cleanup := owner.closeAndRestore
	if cleanup == nil {
		panic("pane is no longer owned")
	}
	owner.closeAndRestore = nil
	return cleanup
}

func (owner *PaneOwnership) Rollback() PaneCleanup {
	closeAndRestore := owner.take()
	restoreErr, closeErr := closeAndRestore(owner.pane)
	if closeErr != nil {
		return PaneCleanup{Kind: CleanupAttempted, PaneID: owner.pane, Detail: closeErr.Error()}
	}
	if restoreErr != nil {
		return PaneCleanup{Kind: CleanupClosedWithRestorationFailure, PaneID: owner.pane, Detail: restoreErr.Error()}
	}
	return PaneCleanup{Kind: CleanupAttempted, PaneID: owner.pane}
}

func (owner *PaneOwnership) Finish() string {
	owner.take()
	return owner.pane
}
