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

type schemaState uint8

const (
	schemaUnknown schemaState = iota
	schemaEmpty
	schemaCurrent
)

// Open gives the caller ownership of a connection with CAFleet's standard settings.
func Open(path string) (*sqlite3.Conn, error) {
	if path == "" || strings.ContainsRune(path, 0) {
		return nil, fmt.Errorf("invalid database path %q", path)
	}
	return openConfigured(path, sqlite3.OPEN_READWRITE|sqlite3.OPEN_CREATE)
}

func openConfigured(path string, flags sqlite3.OpenFlag) (*sqlite3.Conn, error) {
	conn, err := openFile(path, flags)
	if err != nil {
		return nil, err
	}
	if err := conn.Exec("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000"); err != nil {
		return nil, errors.Join(fmt.Errorf("failed to apply connection PRAGMAs: %w", err), conn.Close())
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
func Initialize(conn *sqlite3.Conn) error {
	_, err := initialize(conn, nil)
	return err
}

func initialize(conn *sqlite3.Conn, validateFile func() error) (applied bool, err error) {
	tx, err := conn.BeginImmediate()
	if err != nil {
		return false, err
	}
	defer func() {
		if !conn.GetAutocommit() {
			if rollbackErr := tx.Rollback(); rollbackErr != nil {
				err = errors.Join(err, fmt.Errorf("rollback initialization: %w", rollbackErr))
			}
		}
	}()

	state, err := classifySchema(conn)
	if err != nil {
		return false, err
	}
	if state == schemaCurrent {
		return false, tx.Rollback()
	}
	if err := conn.Exec(string(cafleet.SchemaSQL)); err != nil {
		return false, err
	}
	if err := insertMarker(conn); err != nil {
		return false, err
	}
	if validateFile != nil {
		if err := validateFile(); err != nil {
			return false, err
		}
	}
	if err := tx.Commit(); err != nil {
		return false, err
	}
	return true, nil
}

func classifySchema(conn *sqlite3.Conn) (schemaState, error) {
	id, err := readApplicationID(conn)
	if errors.Is(err, sqlite3.NOTADB) {
		return schemaUnknown, errIncompatible
	}
	if err != nil {
		return schemaUnknown, err
	}
	switch id {
	case 0:
		populated, err := schemaHasTable(conn, "lower(substr(name, 1, 7)) <> 'sqlite_'")
		if err != nil {
			return schemaUnknown, err
		}
		if !populated {
			return schemaEmpty, nil
		}
	case applicationID:
		present, err := schemaHasTable(conn, "name='cafleet_database'")
		if err != nil {
			return schemaUnknown, err
		}
		if present {
			if err := checkMarker(conn); err != nil {
				return schemaUnknown, err
			}
			return schemaCurrent, nil
		}
	}
	return schemaUnknown, errIncompatible
}

func schemaHasTable(conn *sqlite3.Conn, condition string) (present bool, err error) {
	stmt, _, err := conn.Prepare("SELECT 1 FROM main.sqlite_schema WHERE type='table' AND " + condition + " LIMIT 1")
	if err != nil {
		return false, err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	return stmt.Step(), stmt.Err()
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
	stmt, _, err := conn.Prepare("SELECT cafleet_version FROM main.cafleet_database WHERE singleton_id=1")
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
