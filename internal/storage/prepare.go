package storage

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"time"

	"github.com/ncruces/go-sqlite3"
)

var errSetupRequired = errors.New("no cafleet database; run 'cafleet setup'")

// Prepare initializes an empty database or verifies the selected current database.
func Prepare(path string) (bool, error) {
	return prepareWith(path, func(conn *sqlite3.Conn) error {
		state, err := readSchema(conn)
		if err == nil {
			err = state.requireCurrent()
		}
		return admissionError(path, err)
	})
}

func prepareWith(path string, validateLive func(*sqlite3.Conn) error) (applied bool, err error) {
	if err := validateFilePath(path); err != nil {
		return false, err
	}
	// Keep path components in traversal order so the kernel resolves symlinks before "..".
	separator := string(os.PathSeparator)
	parent, _ := filepath.Split(strings.TrimRight(path, separator))
	if parent = strings.TrimRight(parent, separator); parent != "" && parent != "." {
		if err := os.MkdirAll(parent, 0o777); err != nil {
			return false, fmt.Errorf("cannot create %s: %s", parent, osDiagnostic(err))
		}
	}
	deadline := time.Now().Add(busyTimeout)
	ctx, cancel := context.WithDeadline(context.Background(), deadline)
	defer cancel()
	selected, err := selectForSetup(ctx, path)
	if err != nil {
		return false, admissionError(path, err)
	}
	conn, err := selected.open(path, sqlite3.OPEN_READWRITE)
	if err != nil {
		return false, admissionError(path, err)
	}
	defer func() {
		if closeErr := conn.Close(); closeErr != nil {
			applied = false
			err = errors.Join(err, admissionError(path, closeErr))
		}
	}()
	err = WithBudget(conn, deadline, func() error {
		state, err := readSchema(conn)
		if err != nil {
			return err
		}
		if state == schemaEmpty {
			applied, err = initialize(conn, func() error { return selected.checkFile(conn, path) })
			if err != nil && !errors.Is(err, errIncompatible) && ctx.Err() == nil {
				return fmt.Errorf("database initialization failed: %s", sqliteDiagnostic(err))
			}
		}
		return err
	})
	if err != nil {
		if ctx.Err() != nil {
			err = ctx.Err()
		}
		return false, admissionError(path, err)
	}
	if err := selected.checkFile(conn, path); err != nil {
		return false, admissionError(path, err)
	}
	if err := validateLive(conn); err != nil {
		return false, err
	}
	return applied, nil
}

func selectForSetup(ctx context.Context, path string) (databaseSelection, error) {
	for {
		selected, err := inspectDatabase(ctx, path)
		if err != nil || selected.file != nil {
			return selected, err
		}
		file, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o666)
		if errors.Is(err, os.ErrExist) {
			if _, statErr := os.Stat(path); statErr == nil {
				continue
			}
		}
		if err != nil {
			return databaseSelection{}, fmt.Errorf("failed to open database at '%s': %s", path, osDiagnostic(err))
		}
		info, statErr := file.Stat()
		if err := errors.Join(statErr, file.Close()); err != nil {
			return databaseSelection{}, err
		}
		canonical, err := canonicalPath(path)
		if err != nil {
			return databaseSelection{}, err
		}
		return databaseSelection{canonical: canonical, file: info, state: schemaEmpty}, nil
	}
}

func validateFilePath(path string) error {
	if path == "" || path == ":memory:" {
		return errors.New("database URL has no file path")
	}
	if strings.ContainsRune(path, 0) {
		return errors.New("database path contains an embedded NUL")
	}
	return nil
}

func (state schemaState) requireCurrent() error {
	if state == schemaCurrent {
		return nil
	}
	if state == schemaEmpty {
		return errSetupRequired
	}
	return errors.New("database schema was not classified")
}

func (selection databaseSelection) open(path string, flags sqlite3.OpenFlag) (*sqlite3.Conn, error) {
	if err := confirmPath(path, selection.canonical, selection.file); err != nil {
		return nil, err
	}
	conn, err := openConfigured(selection.canonical, flags)
	if err != nil {
		return nil, fmt.Errorf("failed to open database at '%s': %s", path, sqliteDiagnostic(err))
	}
	if err := selection.checkFile(conn, path); err != nil {
		return nil, errors.Join(err, conn.Close())
	}
	return conn, nil
}

func (selection databaseSelection) checkFile(conn *sqlite3.Conn, path string) error {
	source, err := connectionFile(conn)
	if err != nil {
		return err
	}
	opened, err := source.stat()
	if err != nil {
		return err
	}
	if !os.SameFile(selection.file, opened) {
		return errors.New("database changed while opening the selected file")
	}
	return confirmPath(path, selection.canonical, opened)
}

func admissionError(path string, err error) error {
	switch {
	case err == nil:
		return nil
	case errors.Is(err, errIncompatible):
		return fmt.Errorf("database format is incompatible at '%s'; choose an empty database path and run 'cafleet setup'.", path)
	case errors.Is(err, context.DeadlineExceeded):
		return errors.New("operation exceeded its deadline")
	default:
		var code sqlite3.ErrorCode
		if errors.As(err, &code) {
			return fmt.Errorf("database error: %s", sqliteDiagnostic(err))
		}
		return err
	}
}

func sqliteDiagnostic(err error) string {
	var sqliteErr *sqlite3.Error
	if errors.As(err, &sqliteErr) {
		return strings.TrimPrefix(err.Error(), sqliteErr.ExtendedCode().Error()+": ")
	}
	return err.Error()
}

func osDiagnostic(err error) string {
	var errno syscall.Errno
	if errors.As(err, &errno) {
		description := errno.Error()
		return fmt.Sprintf("%s%s (os error %d)", strings.ToUpper(description[:1]), description[1:], errno)
	}
	return err.Error()
}
