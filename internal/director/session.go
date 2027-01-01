//go:build darwin || linux

package director

import (
	"errors"
	"fmt"
	"math"
	"os"
	"reflect"
	"runtime"
	"syscall"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

type Session struct {
	ID       string
	Database storage.Identity
	Runner   host.ProcessIdentity
	Native   *host.ProcessIdentity
	Agent    string
	Server   mux.CallerServer
	Context  mux.PaneContext
}

type Binding struct {
	FleetID, DirectorID int64
	Placement           broker.Placement
}

type Registration struct{ Session *Session }

func StartSession(conn *sqlite3.Conn, agent string, server mux.CallerServer, context mux.PaneContext) (*Session, error) {
	database, err := storage.ReadIdentity(conn)
	if err != nil {
		return nil, err
	}
	identity, err := database.CanonicalJSON()
	if err != nil {
		return nil, err
	}
	process, err := host.InspectProcessState(os.Getpid())
	if err != nil {
		return nil, err
	}
	if process == nil || process.Zombie {
		return nil, errors.New("cannot identify the Director launcher process")
	}
	executable, err := executableIdentity()
	if err != nil {
		return nil, err
	}
	runner := process.Identity
	id, err := insertSession(conn, runner, string(identity), agent, server, context, executable)
	if err != nil {
		return nil, err
	}
	return &Session{ID: id, Database: database, Runner: runner, Agent: agent, Server: server, Context: context}, nil
}

func insertSession(conn *sqlite3.Conn, runner host.ProcessIdentity, database, agent string, server mux.CallerServer, context mux.PaneContext, executable string) (_ string, err error) {
	stmt, _, err := conn.Prepare(`INSERT INTO director_sessions
		(runner_pid, runner_started_at, database_identity, coding_agent, mux_backend, mux_server,
		 mux_session, mux_window_id, mux_pane_id, executable_identity)
		VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) RETURNING session_id`)
	if err != nil {
		return "", err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := stmt.BindInt(1, runner.PID); err != nil {
		return "", err
	}
	for i, value := range []string{runner.StartIdentity, database, agent, server.Backend, server.Name, context.Session, context.WindowID, context.PaneID, executable} {
		if err := stmt.BindText(i+2, value); err != nil {
			return "", err
		}
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return "", err
		}
		return "", errors.New("Director session insertion returned no ID")
	}
	id, err := sessionText(stmt, 0)
	if err != nil {
		return "", err
	}
	if stmt.Step() {
		return "", errors.New("Director session insertion returned multiple IDs")
	}
	return id, stmt.Err()
}

func Attach(conn *sqlite3.Conn, agent string, server mux.CallerServer, context mux.PaneContext, child host.ProcessIdentity) (_ *Session, err error) {
	if !conn.GetAutocommit() {
		return nil, errors.New("Director attachment requires its own transaction")
	}
	tx := conn.Begin()
	defer rollbackSession(conn, tx, &err)
	session, err := StartSession(conn, agent, server, context)
	if err != nil {
		return nil, err
	}
	if err := session.PublishChild(conn, child); err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, err
	}
	return session, nil
}

func (session *Session) PublishChild(conn *sqlite3.Conn, child host.ProcessIdentity) error {
	if err := session.requireDatabase(conn); err != nil {
		return err
	}
	if err := requireLiveProcess(child, "native Director exited during launch"); err != nil {
		return err
	}
	err := changeSession(conn, "Director launch already published or missing", `UPDATE director_sessions
		SET native_pid=?2, native_started_at=?3 WHERE session_id=?1 AND native_pid IS NULL`,
		func(stmt *sqlite3.Stmt) error {
			return errors.Join(stmt.BindText(1, session.ID), stmt.BindInt(2, child.PID), stmt.BindText(3, child.StartIdentity))
		})
	if err != nil {
		return err
	}
	session.Native = &child
	return nil
}

func ReadSession(conn *sqlite3.Conn, runner host.ProcessIdentity) (_ *Session, _ *int64, err error) {
	stmt, _, err := conn.Prepare(`SELECT session_id, database_identity, coding_agent, mux_backend, mux_server,
		mux_session, mux_window_id, mux_pane_id, native_pid, native_started_at, fleet_id, executable_identity
		FROM director_sessions WHERE runner_pid=?1 AND runner_started_at=?2`)
	if err != nil {
		return nil, nil, err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := errors.Join(stmt.BindInt(1, runner.PID), stmt.BindText(2, runner.StartIdentity)); err != nil {
		return nil, nil, err
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return nil, nil, err
		}
		return nil, nil, errors.New("Director launch not found; select the same database as cafleet launch")
	}
	session, fleet, err := decodeSession(stmt, runner)
	if err != nil {
		return nil, nil, err
	}
	if stmt.Step() {
		return nil, nil, errors.New("multiple sessions for the same Director launcher generation")
	}
	if err := stmt.Err(); err != nil {
		return nil, nil, err
	}
	if err := session.requireDatabase(conn); err != nil {
		return nil, nil, err
	}
	return session, fleet, nil
}

func decodeSession(stmt *sqlite3.Stmt, runner host.ProcessIdentity) (*Session, *int64, error) {
	var fields [8]string
	for i := range fields {
		value, err := sessionText(stmt, i)
		if err != nil {
			return nil, nil, err
		}
		fields[i] = value
	}
	if runner.PID != os.Getpid() {
		stored, err := sessionText(stmt, 11)
		if err != nil {
			return nil, nil, err
		}
		executable, err := executableIdentity()
		if err != nil {
			return nil, nil, err
		}
		if stored != executable {
			return nil, nil, errors.New("Director launch executable changed")
		}
	}
	database, err := storage.DecodeIdentity(fields[1])
	if err != nil {
		return nil, nil, fmt.Errorf("invalid Director database identity: %w", err)
	}
	native, err := decodeNativeIdentity(stmt)
	if err != nil {
		return nil, nil, err
	}
	var fleet *int64
	switch stmt.ColumnType(10) {
	case sqlite3.INTEGER:
		id := stmt.ColumnInt64(10)
		fleet = &id
	case sqlite3.NULL:
	default:
		return nil, nil, errors.New("invalid stored value for director_sessions.fleet_id")
	}
	return &Session{
		ID: fields[0], Database: database, Runner: runner, Native: native, Agent: fields[2],
		Server:  mux.CallerServer{Backend: fields[3], Name: fields[4]},
		Context: mux.PaneContext{Session: fields[5], WindowID: fields[6], PaneID: fields[7]},
	}, fleet, nil
}

func decodeNativeIdentity(stmt *sqlite3.Stmt) (*host.ProcessIdentity, error) {
	if stmt.ColumnType(8) == sqlite3.NULL && stmt.ColumnType(9) == sqlite3.NULL {
		return nil, nil
	}
	pid := stmt.ColumnInt64(8)
	if stmt.ColumnType(8) != sqlite3.INTEGER || pid <= 0 || pid > math.MaxInt32 {
		return nil, errors.New("invalid stored value for director_sessions.native_pid")
	}
	start, err := sessionText(stmt, 9)
	if err != nil {
		return nil, err
	}
	return &host.ProcessIdentity{PID: int(pid), StartIdentity: start}, nil
}

func sessionText(stmt *sqlite3.Stmt, column int) (string, error) {
	if stmt.ColumnType(column) == sqlite3.TEXT {
		text := stmt.ColumnText(column)
		if utf8.ValidString(text) {
			return text, nil
		}
	}
	return "", fmt.Errorf("invalid stored value for director_sessions.%s", stmt.ColumnName(column))
}

func (session *Session) Binding(conn *sqlite3.Conn) (*Binding, error) {
	if session.Native == nil {
		return nil, errors.New("missing native Director")
	}
	if err := requireLiveProcess(*session.Native, "native Director exited"); err != nil {
		return nil, err
	}
	fleet, err := session.reload(conn, "Director session identity changed")
	if err != nil || fleet == nil {
		return nil, err
	}
	return session.resolveBinding(conn, *fleet)
}

func (session *Session) resolveBinding(conn *sqlite3.Conn, fleetID int64) (*Binding, error) {
	fleet, err := broker.RequireLiveFleet(conn, fleetID)
	if err != nil {
		return nil, err
	}
	placement, err := broker.DirectorPlacement(conn, fleetID)
	if err != nil {
		return nil, err
	}
	if placement.Backend != session.Server.Backend || placement.MuxServer != session.Server.Name ||
		placement.CodingAgent != session.Agent || placement.MuxSession != session.Context.Session ||
		placement.MuxWindowID == nil || *placement.MuxWindowID != session.Context.WindowID ||
		placement.MuxPaneID == nil || *placement.MuxPaneID != session.Context.PaneID {
		return nil, errors.New("Director placement changed")
	}
	return &Binding{FleetID: fleetID, DirectorID: fleet.DirectorMemberID, Placement: placement}, nil
}

func (session *Session) Remove(conn *sqlite3.Conn) (err error) {
	return session.removeWithPreview(conn, nil, nil)
}

func (session *Session) removeWithPreview(conn *sqlite3.Conn, original *Binding, evidence *broker.PreviewAttempt) (err error) {
	tx, err := conn.BeginImmediate()
	if err != nil {
		return err
	}
	defer rollbackSession(conn, tx, &err)
	if err := session.requireDatabase(conn); err != nil {
		return err
	}
	exists, err := session.exists(conn)
	if err != nil || !exists {
		return err
	}
	fleet, err := session.reload(conn, "Director session identity changed")
	if err != nil {
		return err
	}
	if fleet != nil {
		binding, err := session.resolveBinding(conn, *fleet)
		if err != nil {
			return err
		}
		var attempt *broker.PreviewAttempt
		if original != nil && reflect.DeepEqual(original, binding) {
			attempt = evidence
		}
		if _, err := broker.RetirePreview(conn, binding.DirectorID, attempt); err != nil {
			return err
		}
	}
	if err := changeSession(conn, "Director session changed during removal", `DELETE FROM director_sessions WHERE session_id=?1`,
		func(stmt *sqlite3.Stmt) error { return stmt.BindText(1, session.ID) }); err != nil {
		return err
	}
	return tx.Commit()
}

func (session *Session) exists(conn *sqlite3.Conn) (_ bool, err error) {
	stmt, _, err := conn.Prepare(`SELECT 1 FROM director_sessions WHERE session_id=?1`)
	if err != nil {
		return false, err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := stmt.BindText(1, session.ID); err != nil {
		return false, err
	}
	return stmt.Step(), stmt.Err()
}

func (reg Registration) RequireUnbound(conn *sqlite3.Conn) error {
	const changed = "Director launch identity changed"
	session := reg.Session
	fleet, err := session.reload(conn, changed)
	if err != nil {
		return err
	}
	if session.Native == nil {
		return errors.New(changed)
	}
	if err := requireLiveProcess(session.Runner, changed); err != nil {
		return err
	}
	if err := requireLiveProcess(*session.Native, changed); err != nil {
		return err
	}
	if fleet == nil {
		return nil
	}
	bound, err := broker.RequireLiveFleet(conn, *fleet)
	if err != nil {
		return err
	}
	return fmt.Errorf("cafleet launch already bound to fleet %d director=%d", *fleet, bound.DirectorMemberID)
}

func (reg Registration) Bind(conn *sqlite3.Conn, fleetID int64) error {
	if err := reg.RequireUnbound(conn); err != nil {
		return err
	}
	if conn.GetAutocommit() {
		return errors.New("Director binding requires the fleet registration transaction")
	}
	return changeSession(conn, "cafleet launch binding changed during registration", `UPDATE director_sessions
		SET fleet_id=?2 WHERE session_id=?1 AND fleet_id IS NULL`, func(stmt *sqlite3.Stmt) error {
		return errors.Join(stmt.BindText(1, reg.Session.ID), stmt.BindInt64(2, fleetID))
	})
}

func (session *Session) reload(conn *sqlite3.Conn, changed string) (*int64, error) {
	actual, fleet, err := ReadSession(conn, session.Runner)
	if err != nil {
		return nil, err
	}
	if session.ID != actual.ID || !session.Database.Same(actual.Database) || session.Runner != actual.Runner ||
		session.Agent != actual.Agent || session.Server != actual.Server || session.Context != actual.Context ||
		(session.Native == nil) != (actual.Native == nil) || (session.Native != nil && *session.Native != *actual.Native) {
		return nil, errors.New(changed)
	}
	return fleet, nil
}

func (session *Session) requireDatabase(conn *sqlite3.Conn) error {
	current, err := storage.ReadIdentity(conn)
	if err != nil {
		return err
	}
	if !session.Database.Same(current) {
		return errors.New("runtime database identity changed")
	}
	return nil
}

func requireLiveProcess(identity host.ProcessIdentity, exited string) error {
	current, err := host.InspectProcessState(identity.PID)
	if err != nil {
		return err
	}
	if current == nil || current.Zombie || current.Identity != identity {
		return errors.New(exited)
	}
	return nil
}

func executableIdentity() (string, error) {
	path := "/proc/self/exe"
	if runtime.GOOS != "linux" {
		var err error
		path, err = os.Executable()
		if err != nil {
			return "", err
		}
	}
	info, err := os.Stat(path)
	if err != nil {
		return "", err
	}
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		return "", errors.New("Director launcher executable requires device and inode metadata")
	}
	return fmt.Sprintf("%d:%d", uint64(stat.Dev), uint64(stat.Ino)), nil
}

func changeSession(conn *sqlite3.Conn, changed, query string, bind func(*sqlite3.Stmt) error) (err error) {
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := bind(stmt); err != nil {
		return err
	}
	if err := stmt.Exec(); err != nil {
		return err
	}
	if conn.Changes() != 1 {
		return errors.New(changed)
	}
	return nil
}

func rollbackSession(conn *sqlite3.Conn, tx sqlite3.Txn, err *error) {
	if !conn.GetAutocommit() {
		*err = errors.Join(*err, tx.Rollback())
	}
}
