package lifecycle

import (
	"fmt"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/ncruces/go-sqlite3"
)

type Multiplexer interface {
	pressMux
	mux.PaneReader
	mux.PaneControl
	PaneProcess(pane string) (*int64, error)
	WindowName(windowID string) (string, error)
	WindowLayout(session, windowID string, anchors []string) (mux.WindowLayout, error)
	SpawnMemberPane(target mux.PaneTarget, paneName, cwd string, command []string) (mux.SpawnedPane, error)
	RestoreAfterClose(windowID string, managedPanes []string, directorPane *string) error
}

func MuxForPlacement(placement broker.Placement, deadline *time.Time) (Multiplexer, error) {
	var runner mux.CommandRunner = mux.SystemRunner{}
	if deadline != nil {
		runner = mux.WithDeadline(runner, *deadline, time.Now)
	}
	var adapter Multiplexer
	switch placement.Backend {
	case "tmux":
		adapter = mux.NewTmux(runner, placement.MuxServer)
	case "herdr":
		adapter = mux.NewHerdr(runner, placement.MuxServer)
	default:
		return nil, fmt.Errorf("unsupported recorded multiplexer backend '%s'", placement.Backend)
	}
	if !runner.BinaryExists(placement.Backend) {
		return nil, fmt.Errorf("%s binary not found on PATH", placement.Backend)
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
