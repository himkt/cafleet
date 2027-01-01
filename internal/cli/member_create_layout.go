package cli

import (
	"cmp"
	"errors"
	"fmt"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

type memberLayoutReader interface {
	WindowLayout(session, windowID string, anchors []string) (mux.WindowLayout, error)
}

type memberCreateWindow struct {
	ordinal  int64
	id, name string
	panes    []string
}

func memberCreateMux(server mux.CallerServer, runner mux.CommandRunner) (memberLayoutReader, error) {
	switch server.Backend {
	case "tmux":
		return mux.NewTmux(runner, server.Name), nil
	case "herdr":
		return mux.NewHerdr(runner, server.Name), nil
	default:
		return nil, fmt.Errorf("unsupported recorded multiplexer backend '%s'", server.Backend)
	}
}

func chooseCreatedMemberSlot(conn *sqlite3.Conn, fleetID int64, director broker.Placement, reader memberLayoutReader,
	explicitURL *string, deadline time.Time,
) (mux.SlotChoice, error) {
	var members []broker.MemberRecord
	var last int64
	err := storage.WithBudget(conn, deadline, func() (err error) {
		members, err = broker.ListMembers(conn, fleetID)
		if err != nil {
			return err
		}
		last, err = memberCreateLastOrdinal(conn, fleetID)
		return err
	})
	if err != nil {
		return mux.SlotChoice{}, err
	}
	windows, ids, err := memberCreateWindows(members, director, fleetID, explicitURL)
	if err != nil {
		return mux.SlotChoice{}, err
	}
	return mux.ChooseSlot(fleetID, func(yield func(mux.WindowOccupancy, error) bool) {
		for _, window := range windows {
			layout, err := readMemberCreateWindow(reader, director, window)
			if err != nil {
				err = memberCreateWindowError(window, fleetID, ids[window.ordinal], explicitURL, err)
			}
			if !yield(layout, err) {
				return
			}
		}
	}, last, director.Backend)
}

func memberCreateWindows(members []broker.MemberRecord, director broker.Placement, fleetID int64, explicitURL *string) ([]memberCreateWindow, map[int64][]string, error) {
	byOrdinal := map[int64]*memberCreateWindow{0: {ordinal: 0, id: *director.MuxWindowID,
		name: *director.MuxWindowName, panes: []string{*director.MuxPaneID}}}
	ids := make(map[int64][]string)
	for _, member := range members {
		if member.Kind != "director" {
			ordinal := member.Placement.WindowOrdinal
			ids[ordinal] = append(ids[ordinal], strconv.FormatInt(member.MemberID, 10))
		}
	}
	for _, member := range members {
		location := member.Placement
		if member.Kind == "director" || location.MuxPaneID == nil {
			continue
		}
		ordinal, id := location.WindowOrdinal, *location.MuxWindowID
		if location.Backend != director.Backend || location.MuxSession != director.MuxSession || location.MuxServer != director.MuxServer {
			return nil, nil, fmt.Errorf("window %s (ordinal %d) has a member outside the registered fleet session; inspect the placement with cafleet doctor", id, ordinal)
		}
		window := byOrdinal[ordinal]
		if window == nil {
			window = &memberCreateWindow{ordinal: ordinal, id: id, name: *location.MuxWindowName}
			byOrdinal[ordinal] = window
		}
		if window.id != id {
			if ordinal == 0 {
				registered := memberCreateWindow{ordinal: 0, name: *location.MuxWindowName}
				return nil, nil, memberCreateWindowError(registered, fleetID, ids[0], explicitURL,
					errors.New("members of the Director window have a different registered window ID"))
			}
			return nil, nil, fmt.Errorf("window ordinal %d names both %s and %s; inspect the placement with cafleet doctor", ordinal, window.id, id)
		}
		window.panes = append(window.panes, *location.MuxPaneID)
	}
	windows := make([]memberCreateWindow, 0, len(byOrdinal))
	for _, window := range byOrdinal {
		windows = append(windows, *window)
	}
	slices.SortFunc(windows, func(a, b memberCreateWindow) int {
		return cmp.Compare(a.ordinal, b.ordinal)
	})
	return windows, ids, nil
}

func readMemberCreateWindow(reader memberLayoutReader, director broker.Placement, window memberCreateWindow) (mux.WindowOccupancy, error) {
	layout, err := reader.WindowLayout(director.MuxSession, window.id, window.panes)
	if err != nil {
		return mux.WindowOccupancy{}, err
	}
	shared, err := layout.Shared(window.panes)
	if err != nil {
		return mux.WindowOccupancy{}, err
	}
	occupancy := mux.WindowOccupancy{
		Ordinal: window.ordinal, WindowID: window.id, WindowName: window.name, Height: layout.Area.Height, Shared: shared,
	}
	if window.ordinal == 0 {
		occupancy.DirectorPane = director.MuxPaneID
	}
	if !shared {
		columns, err := layout.Columns(occupancy.DirectorPane)
		if err != nil {
			return mux.WindowOccupancy{}, err
		}
		for _, pane := range columns[0] {
			occupancy.Left = append(occupancy.Left, pane.PaneID)
		}
		if len(columns) > 1 {
			for _, pane := range columns[1] {
				occupancy.Right = append(occupancy.Right, pane.PaneID)
			}
		}
	}
	return occupancy, nil
}

func memberCreateWindowError(window memberCreateWindow, fleetID int64, members []string, explicitURL *string, cause error) error {
	recovery := "Verify the Director anchor and restore the window to a supported layout, then retry."
	if len(members) != 0 {
		option := ""
		if explicitURL != nil {
			option = " --database-url " + config.ShellWord(*explicitURL)
		}
		recovery = fmt.Sprintf("Restore the registered panes and supported layout or retire any manually closed member among %s with 'cafleet member delete MEMBER_ID%s', then retry.",
			strings.Join(members, ", "), option)
	}
	message := strings.ReplaceAll(strings.TrimSuffix(cause.Error(), "\n"), "\n", ". ")
	return fmt.Errorf("window %s (ordinal %d) of fleet %d cannot be verified: %s. %s", window.name, window.ordinal, fleetID, message, recovery)
}

func memberCreateLastOrdinal(conn *sqlite3.Conn, fleetID int64) (ordinal int64, err error) {
	stmt, _, err := conn.Prepare(`SELECT last_window_ordinal FROM fleets WHERE fleet_id=?1`)
	if err != nil {
		return 0, err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := stmt.BindInt64(1, fleetID); err != nil {
		return 0, err
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return 0, err
		}
		return 0, fmt.Errorf("fleet '%d' not found.", fleetID)
	}
	if stmt.ColumnType(0) != sqlite3.INTEGER {
		return 0, errors.New("invalid stored value for fleets.last_window_ordinal: expected integer")
	}
	return stmt.ColumnInt64(0), nil
}

func memberCreateTarget(slot mux.SlotChoice, session string) (mux.PaneTarget, *int64, error) {
	if slot.Window == nil {
		return mux.NewWindowTarget{Session: session, WindowName: slot.WindowName}, new(slot.Ordinal - 1), nil
	}
	split, err := slot.Window.Split(slot.Side)
	if err != nil {
		return nil, nil, err
	}
	return mux.ColumnTarget{
		Session: session, WindowID: slot.Window.WindowID, ManagedPanes: slices.Concat(slot.Window.Left, slot.Window.Right),
		DirectorPane: slot.Window.DirectorPane, Split: split,
	}, nil, nil
}
