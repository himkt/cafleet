package lifecycle

import (
	"errors"
	"fmt"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/ncruces/go-sqlite3"
)

type MultiplexerDeletionHost struct {
	server  mux.CallerServer
	runner  mux.CommandRunner
	closing *paneClosure
}

type paneClosure struct {
	adapter         Multiplexer
	window, session string
}

var _ DeletionHost = (*MultiplexerDeletionHost)(nil)

func NewMultiplexerDeletionHost(server mux.CallerServer, runner mux.CommandRunner) *MultiplexerDeletionHost {
	return &MultiplexerDeletionHost{server: server, runner: runner}
}

func DeleteFleet(conn *sqlite3.Conn, databaseURL string, fleetID int64, deadline time.Time) (DeletedFleet, []string, error) {
	deletion := NewMultiplexerDeletionHost(mux.CallerServer{}, mux.SystemRunner{})
	return DeleteFleetWithHost(conn, databaseURL, fleetID, deadline, panelock.LayoutLockWait, deletion)
}

func (h *MultiplexerDeletionHost) Preflight(conn *sqlite3.Conn, fleetID int64) error {
	director, err := broker.DirectorPlacement(conn, fleetID)
	if err != nil {
		return err
	}
	server := mux.CallerServer{Backend: director.Backend, Name: director.MuxServer}
	if h.server != (mux.CallerServer{}) && h.server != server {
		return errors.New("fleet Director belongs to a different registered multiplexer server")
	}
	if _, err := muxForServer(server, h.runner, nil); err != nil {
		return err
	}
	h.server = server
	return nil
}

func (*MultiplexerDeletionHost) Recover(conn *sqlite3.Conn, databaseURL string, run broker.RunRecord,
	placement broker.Placement, held *panelock.PaneLock, deadline time.Time) (RecoveryCompletion, error) {
	return RecoverMemberUnderPaneLock(conn, databaseURL, run, placement, deadline, held)
}

func (*MultiplexerDeletionHost) Shutdown(conn *sqlite3.Conn, run broker.RunRecord, deadline time.Time) (ShutdownOutcome, error) {
	if _, err := artifact.ValidateRunPaths(conn, run); err != nil {
		return ShutdownOutcome{}, err
	}
	reply, err := shutdownLaunchControl(run, deadline)
	if err != nil {
		return ShutdownOutcome{}, err
	}
	outcome, err := launchShutdownOutcome(reply)
	if err != nil {
		return ShutdownOutcome{}, err
	}
	current, err := broker.GetRun(conn, run.RunID)
	if err != nil {
		return ShutdownOutcome{}, err
	}
	if !sameRecoveryOwner(run, current) {
		return ShutdownOutcome{}, errors.New("shutdown ownership changed")
	}
	return outcome, nil
}

func (h *MultiplexerDeletionHost) ClosePane(placement broker.Placement, deadline time.Time) error {
	h.closing = nil
	if placement.MuxPaneID == nil || *placement.MuxPaneID == "" ||
		placement.MuxWindowID == nil || *placement.MuxWindowID == "" || placement.MuxSession == "" {
		return errors.New("deletion target requires a concrete pane and window")
	}
	pane, window := *placement.MuxPaneID, *placement.MuxWindowID
	if h.server.Backend != placement.Backend || h.server.Name != placement.MuxServer {
		return fmt.Errorf("pane %s belongs to a different registered multiplexer server", pane)
	}
	adapter, err := muxForServer(h.server, h.runner, &deadline)
	if err != nil {
		return err
	}
	if err := mux.CloseOwnedPane(adapter, mux.PaneContext{PaneID: pane, Session: placement.MuxSession, WindowID: window}); err != nil {
		return err
	}
	h.closing = &paneClosure{adapter: adapter, window: window, session: placement.MuxSession}
	return nil
}

func (h *MultiplexerDeletionHost) RestoreLayout(managedPanes []string, directorPane *string) error {
	closing := h.closing
	h.closing = nil
	if closing == nil {
		return errors.New("layout restoration requires a confirmed pane close")
	}
	if len(managedPanes) != 0 {
		anchor := mux.PaneContext{PaneID: managedPanes[0], Session: closing.session, WindowID: closing.window}
		if err := mux.RequirePaneContext(closing.adapter, anchor); err != nil {
			return err
		}
	}
	return closing.adapter.RestoreAfterClose(closing.window, managedPanes, directorPane)
}
