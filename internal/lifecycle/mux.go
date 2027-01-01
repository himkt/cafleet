package lifecycle

import (
	"fmt"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/ncruces/go-sqlite3"
)

type Multiplexer interface {
	CheckKeyTarget(pane string, placement broker.Placement, deadline time.Time) error
	SendKeys(pane string, keys mux.PressKeys, deadline time.Time) error
	mux.PaneReader
	mux.PaneControl
	PaneProcess(pane string) (*int64, error)
	WindowName(windowID string) (string, error)
	WindowLayout(session, windowID string, anchors []string) (mux.WindowLayout, error)
	SpawnMemberPane(target mux.PaneTarget, paneName, cwd string, command []string) (mux.SpawnedPane, error)
	RestoreAfterClose(windowID string, managedPanes []string, directorPane *string) error
}

func MuxForPlacement(placement broker.Placement, deadline *time.Time) (Multiplexer, error) {
	return muxForServer(mux.CallerServer{Backend: placement.Backend, Name: placement.MuxServer}, mux.SystemRunner{}, deadline)
}

func muxForServer(server mux.CallerServer, runner mux.CommandRunner, deadline *time.Time) (Multiplexer, error) {
	if deadline != nil {
		runner = mux.WithDeadline(runner, *deadline, time.Now)
	}
	var adapter Multiplexer
	switch server.Backend {
	case "tmux":
		adapter = mux.NewTmux(runner, server.Name)
	case "herdr":
		adapter = mux.NewHerdr(runner, server.Name)
	default:
		return nil, fmt.Errorf("unsupported recorded multiplexer backend '%s'", server.Backend)
	}
	if !runner.BinaryExists(server.Backend) {
		return nil, fmt.Errorf("%s binary not found on PATH", server.Backend)
	}
	return adapter, nil
}

func MuxForFleet(conn *sqlite3.Conn, fleetID int64, deadline *time.Time) (Multiplexer, error) {
	placement, err := broker.DirectorPlacement(conn, fleetID)
	if err != nil {
		return nil, err
	}
	return MuxForPlacement(placement, deadline)
}
