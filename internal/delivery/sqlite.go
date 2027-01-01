package delivery

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/ncruces/go-sqlite3"
)

const deliveryTransactionLimit = 5 * time.Second

func deliveryTransaction(conn *sqlite3.Conn, work func() error) (retryable bool, err error) {
	if !conn.GetAutocommit() {
		return false, errors.New("delivery requires an idle SQLite connection")
	}
	original := conn.GetInterrupt()
	ctx, cancel := context.WithTimeout(original, deliveryTransactionLimit)
	defer cancel()
	conn.SetInterrupt(ctx)
	defer conn.SetInterrupt(original)

	tx, err := conn.BeginImmediate()
	if err != nil {
		return conn.GetAutocommit() && errors.Is(err, sqlite3.BUSY), err
	}
	defer func() {
		if conn.GetAutocommit() {
			return
		}
		if rollback := tx.Rollback(); rollback != nil {
			retryable = false
			err = errors.Join(err, fmt.Errorf("rollback delivery transaction: %w", rollback))
		}
		if !conn.GetAutocommit() {
			retryable = false
			err = errors.Join(err, errors.New("delivery rollback left a transaction active"))
		}
	}()

	if err := work(); err != nil {
		return errors.Is(err, sqlite3.BUSY), err
	}
	if err := tx.Commit(); err != nil {
		return !conn.GetAutocommit() && errors.Is(err, sqlite3.BUSY), err
	}
	if !conn.GetAutocommit() {
		return false, errors.New("delivery commit left a transaction active")
	}
	return false, nil
}

func deliveryStatement(conn *sqlite3.Conn, query string, run func(*sqlite3.Stmt) error, args ...any) (err error) {
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	for index, arg := range args {
		switch value := arg.(type) {
		case int64:
			err = stmt.BindInt64(index+1, value)
		case bool:
			err = stmt.BindBool(index+1, value)
		case string:
			err = stmt.BindText(index+1, value)
		case nil:
			err = stmt.BindNull(index + 1)
		default:
			return fmt.Errorf("unsupported delivery SQL argument type %T", arg)
		}
		if err != nil {
			return err
		}
	}
	return run(stmt)
}

func deliveryUpdate(conn *sqlite3.Conn, query string, args ...any) error {
	return deliveryStatement(conn, query, func(stmt *sqlite3.Stmt) error {
		if stmt.Step() {
			return errors.New("delivery update unexpectedly returned a row")
		}
		return stmt.Err()
	}, args...)
}
