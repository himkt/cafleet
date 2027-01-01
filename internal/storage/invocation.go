package storage

import (
	"context"
	"errors"
	"time"

	"github.com/ncruces/go-sqlite3"
)

// Invocation admits an existing current database and returns an owned writable connection.
func Invocation(path string, deadline time.Time) (*sqlite3.Conn, error) {
	return openInvocation(path, deadline, sqlite3.OPEN_READWRITE)
}

// ReadOnly admits an existing current database and returns an owned read-only connection.
func ReadOnly(path string, deadline time.Time) (*sqlite3.Conn, error) {
	return openInvocation(path, deadline, sqlite3.OPEN_READONLY)
}

func openInvocation(path string, deadline time.Time, flags sqlite3.OpenFlag) (*sqlite3.Conn, error) {
	if err := validateFilePath(path); err != nil {
		return nil, err
	}
	ctx, cancel := context.WithDeadline(context.Background(), deadline)
	defer cancel()
	selected, err := inspectDatabase(ctx, path)
	if err == nil {
		err = selected.state.requireCurrent()
	}
	if err != nil {
		return nil, admissionError(path, err)
	}
	if err := ctx.Err(); err != nil {
		return nil, admissionError(path, err)
	}
	conn, err := selected.open(path, flags)
	if err != nil {
		return nil, admissionError(path, err)
	}
	err = WithBudget(conn, deadline, func() error {
		state, err := readSchema(conn)
		if err != nil {
			return err
		}
		if err := state.requireCurrent(); err != nil {
			return err
		}
		return selected.checkFile(conn, path)
	})
	if ctx.Err() != nil {
		err = ctx.Err()
	}
	if err != nil {
		return nil, errors.Join(admissionError(path, err), conn.Close())
	}
	return conn, nil
}
