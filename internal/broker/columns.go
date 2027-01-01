package broker

import (
	"errors"
	"fmt"
	"strings"
	"unicode/utf8"

	"github.com/ncruces/go-sqlite3"
)

func readText(stmt *sqlite3.Stmt, column int) (string, error) {
	if kind := stmt.ColumnType(column); kind != sqlite3.TEXT {
		return "", invalidColumnType(stmt, column, kind)
	}
	value := stmt.ColumnText(column)
	for offset := 0; offset < len(value); {
		r, width := utf8.DecodeRuneInString(value[offset:])
		if r == utf8.RuneError && width == 1 {
			return "", invalidUTF8Column(value[offset:], offset, column)
		}
		offset += width
	}
	return value, nil
}

func readInt64(stmt *sqlite3.Stmt, column int) (int64, error) {
	if kind := stmt.ColumnType(column); kind != sqlite3.INTEGER {
		return 0, invalidColumnType(stmt, column, kind)
	}
	return stmt.ColumnInt64(column), nil
}

func invalidColumnType(stmt *sqlite3.Stmt, column int, kind sqlite3.Datatype) error {
	names := [...]string{
		sqlite3.INTEGER: "Integer",
		sqlite3.FLOAT:   "Real",
		sqlite3.TEXT:    "Text",
		sqlite3.BLOB:    "Blob",
		sqlite3.NULL:    "Null",
	}
	return fmt.Errorf("database error: Invalid column type %s at index: %d, name: %s",
		names[kind], column, stmt.ColumnName(column))
}

func invalidUTF8Column(sequence string, offset, column int) error {
	// Rust reports the bytes before the first invalid continuation, or one byte
	// for an invalid lead. A sequence missing its final bytes has no error length.
	for length := 1; length <= len(sequence); length++ {
		if utf8.FullRuneInString(sequence[:length]) {
			return fmt.Errorf("database error: invalid utf-8 sequence of %d bytes from index %d at index %d",
				max(1, length-1), offset, column)
		}
	}
	return fmt.Errorf("database error: incomplete utf-8 byte sequence from index %d at index %d", offset, column)
}

func execStatement(conn *sqlite3.Conn, query string, bind func(*sqlite3.Stmt) error) (err error) {
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		return databaseError(err)
	}
	defer closeMessageStatement(stmt, &err)
	if err := bind(stmt); err != nil {
		return databaseError(err)
	}
	return databaseError(stmt.Exec())
}

func databaseError(err error) error {
	if err == nil {
		return nil
	}
	return sqliteFailure{cause: err}
}

type sqliteFailure struct {
	cause error
}

func (failure sqliteFailure) Error() string {
	message := failure.cause.Error()
	if sqliteErr, ok := errors.AsType[*sqlite3.Error](failure.cause); ok {
		message = sqliteErr.Error()
		if systemErr := sqliteErr.Unwrap(); systemErr != nil {
			message = strings.TrimSuffix(message, ": "+systemErr.Error())
		}
		message = strings.TrimPrefix(message, sqliteErr.ExtendedCode().Error()+": ")
	}
	return "database error: " + strings.TrimPrefix(message, "sqlite3: ")
}

func (failure sqliteFailure) Unwrap() error {
	return failure.cause
}
