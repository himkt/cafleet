package storage

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"reflect"
	"time"

	"github.com/ncruces/go-sqlite3"
	"github.com/ncruces/go-sqlite3/vfs"
	"golang.org/x/sys/unix"
)

type databaseFile struct {
	vfs.File
	stat func() (os.FileInfo, error)
}

// CheckRelease reads the committed release marker without modifying the selected database.
func CheckRelease(path string) error {
	ctx, cancel := context.WithTimeout(context.Background(), busyTimeout)
	defer cancel()
	if err := checkRelease(ctx, path); err != nil {
		return fmt.Errorf("check database release at %q: %w", path, err)
	}
	return nil
}

func checkRelease(ctx context.Context, path string) (err error) {
	resolved, err := canonicalPath(path)
	if err != nil {
		return err
	}
	conn, err := openFile(resolved, sqlite3.OPEN_READONLY)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, conn.Close()) }()
	conn.SetInterrupt(ctx)
	if _, err := conn.Config(sqlite3.DBCONFIG_NO_CKPT_ON_CLOSE, true); err != nil {
		return err
	}

	handle, err := conn.FileControl("main", sqlite3.FCNTL_FILE_POINTER)
	if err != nil {
		return err
	}
	source, err := databaseFileHandle(handle)
	if err != nil {
		return err
	}
	opened, err := source.stat()
	if err != nil {
		return err
	}
	if !opened.Mode().IsRegular() {
		return errors.New("expected a regular database file")
	}
	if err := holdSharedLock(ctx, source); err != nil {
		return err
	}
	var header [20]byte
	if _, err := source.ReadAt(header[:], 0); err != nil {
		return err
	}
	if string(header[:16]) != "SQLite format 3\x00" {
		return errIncompatible
	}
	if header[18] == 2 || header[19] == 2 {
		// A SQLite WAL read can create or update the shared index. Let SQLite
		// recover and read the committed view only on a private copy.
		if err := checkWALRelease(ctx, source, resolved); err != nil {
			return err
		}
	} else if err := readRelease(conn); err != nil {
		return err
	}
	return confirmPath(path, resolved, opened)
}

func databaseFileHandle(handle any) (databaseFile, error) {
	file, ok := handle.(vfs.File)
	if !ok {
		return databaseFile{}, fmt.Errorf("SQLite VFS returned %T for the main database file", handle)
	}
	base := file
	for {
		wrapper, ok := base.(vfs.FileUnwrap)
		if !ok {
			break
		}
		base = wrapper.Unwrap()
	}
	statter, ok := base.(interface{ Stat() (os.FileInfo, error) })
	if !ok {
		return databaseFile{}, fmt.Errorf("SQLite VFS file %T does not expose file metadata", base)
	}
	return databaseFile{File: file, stat: statter.Stat}, nil
}

func canonicalPath(path string) (string, error) {
	if path == "" {
		return "", errors.New("empty database path")
	}
	resolved, err := filepath.EvalSymlinks(path)
	if err != nil {
		return "", err
	}
	resolved, err = filepath.Abs(resolved)
	if err != nil {
		return "", err
	}
	info, err := os.Stat(resolved)
	if err != nil {
		return "", err
	}
	if !info.Mode().IsRegular() {
		return "", errors.New("expected a regular database file")
	}
	return resolved, nil
}

func confirmPath(path, resolved string, opened os.FileInfo) error {
	current, err := canonicalPath(path)
	if err != nil {
		return err
	}
	info, err := os.Stat(current)
	if err != nil {
		return err
	}
	if current != resolved || !os.SameFile(opened, info) {
		return errors.New("database changed while checking its release")
	}
	return nil
}

func holdSharedLock(ctx context.Context, source databaseFile) error {
	for {
		if err := ctx.Err(); err != nil {
			return err
		}
		if err := source.Lock(vfs.LOCK_SHARED); !isBusyLock(err) {
			return err
		}
		if err := waitForSnapshot(ctx); err != nil {
			return err
		}
	}
}

func isBusyLock(err error) bool {
	// The pinned VFS returns its private uint32 result code when called directly.
	code := reflect.ValueOf(err)
	return code.Kind() == reflect.Uint32 && code.Uint() == uint64(sqlite3.BUSY)
}

func readRelease(conn *sqlite3.Conn) error {
	if err := conn.Exec("BEGIN"); err != nil {
		return err
	}
	id, err := readApplicationID(conn)
	if err != nil {
		return err
	}
	if id != applicationID {
		return errIncompatible
	}
	return checkMarker(conn)
}

func checkWALRelease(ctx context.Context, source databaseFile, path string) (err error) {
	dir, err := os.MkdirTemp("", "cafleet-preflight-*")
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, os.RemoveAll(dir)) }()
	snapshot := filepath.Join(dir, "database")
	for {
		copied, err := copySnapshot(ctx, source, path, snapshot)
		if err != nil {
			return err
		}
		if copied {
			conn, openErr := openFile(snapshot, sqlite3.OPEN_READWRITE)
			if openErr != nil {
				return openErr
			}
			defer func() { err = errors.Join(err, conn.Close()) }()
			conn.SetInterrupt(ctx)
			return readRelease(conn)
		}
		if err := waitForSnapshot(ctx); err != nil {
			return err
		}
	}
}

func waitForSnapshot(ctx context.Context) error {
	timer := time.NewTimer(time.Millisecond)
	defer timer.Stop()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-timer.C:
		return nil
	}
}

func copySnapshot(ctx context.Context, source databaseFile, path, snapshot string) (bool, error) {
	main, err := source.stat()
	if err != nil {
		return false, err
	}
	wal, err := walInfo(path + "-wal")
	if err != nil {
		return false, err
	}
	if err := copyPrefix(ctx, source, snapshot, main.Size()); err != nil {
		if errors.Is(err, io.EOF) {
			return false, nil
		}
		return false, err
	}
	if wal != nil {
		if copied, err := copyWAL(ctx, path+"-wal", snapshot+"-wal", wal); !copied || err != nil {
			return false, err
		}
	} else if err := os.Remove(snapshot + "-wal"); err != nil && !errors.Is(err, os.ErrNotExist) {
		return false, err
	}

	// Checkpoint and WAL reset can change either file between the two reads.
	walAfter, err := walInfo(path + "-wal")
	if err != nil {
		return false, err
	}
	mainAfter, err := os.Stat(path)
	if err != nil {
		return false, err
	}
	if !os.SameFile(main, mainAfter) {
		return false, errors.New("database changed while copying WAL")
	}
	return sameContents(main, mainAfter) && sameContents(wal, walAfter), nil
}

func walInfo(path string) (os.FileInfo, error) {
	info, err := os.Lstat(path)
	if errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	if !info.Mode().IsRegular() {
		return nil, fmt.Errorf("expected a regular WAL file at %q", path)
	}
	return info, nil
}

func copyWAL(ctx context.Context, path, snapshot string, expected os.FileInfo) (_ bool, err error) {
	file, err := os.OpenFile(path, os.O_RDONLY|unix.O_NOFOLLOW|unix.O_NONBLOCK, 0)
	if errors.Is(err, os.ErrNotExist) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	defer func() { err = errors.Join(err, file.Close()) }()
	info, err := file.Stat()
	if err != nil {
		return false, err
	}
	if !sameContents(expected, info) {
		return false, nil
	}
	if err := copyPrefix(ctx, file, snapshot, info.Size()); err != nil {
		if errors.Is(err, io.EOF) {
			return false, nil
		}
		return false, err
	}
	return true, nil
}

func sameContents(a, b os.FileInfo) bool {
	if a == nil || b == nil {
		return a == nil && b == nil
	}
	return os.SameFile(a, b) && a.Size() == b.Size() && a.ModTime().Equal(b.ModTime()) &&
		changeTime(a) == changeTime(b)
}

func copyPrefix(ctx context.Context, source io.ReaderAt, path string, size int64) (err error) {
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_TRUNC, 0o600)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, file.Close()) }()
	var buf [64 * 1024]byte
	for offset := int64(0); offset < size; {
		if err := ctx.Err(); err != nil {
			return err
		}
		chunk := buf[:min(int64(len(buf)), size-offset)]
		if _, err := source.ReadAt(chunk, offset); err != nil {
			return err
		}
		if _, err := file.Write(chunk); err != nil {
			return err
		}
		offset += int64(len(chunk))
	}
	return nil
}
