package storage

import (
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/himkt/cafleet"
	"github.com/ncruces/go-sqlite3"
)

const (
	applicationID = 1128351299
	busyTimeout   = 5 * time.Second
)

var errIncompatible = errors.New("incompatible CAFleet database format")

// Open gives the caller ownership of a connection with CAFleet's standard settings.
func Open(path string) (*sqlite3.Conn, error) {
	if path == "" || strings.ContainsRune(path, 0) {
		return nil, fmt.Errorf("invalid database path %q", path)
	}
	conn, err := openFile(path, sqlite3.OPEN_READWRITE|sqlite3.OPEN_CREATE)
	if err != nil {
		return nil, err
	}
	if err := conn.Exec("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000"); err != nil {
		return nil, errors.Join(err, conn.Close())
	}
	return conn, nil
}

func openFile(path string, flags sqlite3.OpenFlag) (*sqlite3.Conn, error) {
	// SQLite can interpret a file: prefix as a URI even without OPEN_URI.
	if strings.HasPrefix(path, "file:") {
		path = "./" + path
	}
	return sqlite3.OpenFlags(path, flags)
}

// Initialize creates the current schema in an empty database and preserves existing data.
func Initialize(conn *sqlite3.Conn) (err error) {
	tx, err := conn.BeginImmediate()
	if err != nil {
		return err
	}
	defer func() {
		if !conn.GetAutocommit() {
			if rollbackErr := tx.Rollback(); rollbackErr != nil {
				err = errors.Join(err, fmt.Errorf("rollback initialization: %w", rollbackErr))
			}
		}
	}()

	id, err := readApplicationID(conn)
	if err != nil {
		return err
	}
	if id == applicationID {
		if err := checkMarker(conn); err != nil {
			return err
		}
		return tx.Rollback()
	}
	if id != 0 {
		return errIncompatible
	}
	stmt, _, err := conn.Prepare(`SELECT 1 FROM main.sqlite_schema
		WHERE type='table' AND lower(substr(name, 1, 7)) <> 'sqlite_' LIMIT 1`)
	if err != nil {
		return err
	}
	populated := stmt.Step()
	if err := errors.Join(stmt.Err(), stmt.Close()); err != nil {
		return err
	}
	if populated {
		return errIncompatible
	}

	if err := conn.Exec(string(cafleet.SchemaSQL)); err != nil {
		return err
	}
	if err := insertMarker(conn); err != nil {
		return err
	}
	return tx.Commit()
}

func insertMarker(conn *sqlite3.Conn) (err error) {
	stmt, _, err := conn.Prepare("INSERT INTO main.cafleet_database(singleton_id, cafleet_version) VALUES(1, ?)")
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := stmt.BindText(1, cafleet.Version); err != nil {
		return err
	}
	return stmt.Exec()
}

func readApplicationID(conn *sqlite3.Conn) (id int64, err error) {
	stmt, _, err := conn.Prepare("PRAGMA main.application_id")
	if err != nil {
		return 0, err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return 0, err
		}
		return 0, errors.New("SQLite returned no application ID")
	}
	return stmt.ColumnInt64(0), nil
}

func checkMarker(conn *sqlite3.Conn) (err error) {
	stmt, _, err := conn.Prepare(`SELECT cafleet_version FROM main.cafleet_database
		WHERE singleton_id=1 AND EXISTS (
			SELECT 1 FROM main.sqlite_schema WHERE type='table' AND name='cafleet_database'
		)`)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return err
		}
		return errIncompatible
	}
	if stmt.ColumnType(0) != sqlite3.TEXT || stmt.ColumnText(0) != cafleet.Version {
		return errIncompatible
	}
	if stmt.Step() {
		return errIncompatible
	}
	return stmt.Err()
}
