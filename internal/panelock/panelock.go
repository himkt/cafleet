package panelock

import (
	"crypto/sha256"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/config"
	"golang.org/x/sys/unix"
)

const (
	LayoutLockWait    = 60 * time.Second
	lockRetryInterval = 50 * time.Millisecond
	paneInput         = "pane input"
)

type Target struct {
	Backend, MuxSession string
	MuxPaneID           *string
}

type PaneLock struct {
	file *os.File
	path string
}

type LayoutLock struct {
	file *os.File
}

func ValidInput(text string) bool {
	if !utf8.ValidString(text) || strings.TrimSpace(text) == "" {
		return false
	}
	return !strings.ContainsFunc(text, func(r rune) bool { return r <= 0x1f || r == 0x7f })
}

func LockPath(databaseURL string, target Target) (string, error) {
	if target.MuxPaneID == nil {
		return "", errors.New("pane input requires a concrete placement")
	}
	key := target.Backend + "\x00" + target.MuxSession + "\x00" + *target.MuxPaneID
	return databaseLockPath(databaseURL, ".pane-locks", "input", key)
}

func LayoutLockPath(databaseURL string, fleetID int64) (string, error) {
	return databaseLockPath(databaseURL, ".layout-locks", "layout", strconv.FormatInt(fleetID, 10))
}

func databaseLockPath(databaseURL, suffix, purpose, key string) (string, error) {
	path, err := config.DatabasePath(databaseURL)
	if err != nil {
		return "", err
	}
	database, err := filepath.EvalSymlinks(path)
	if err != nil {
		return "", fmt.Errorf("cannot resolve database %s-lock identity: %s", purpose, lockIOError(err))
	}
	database, err = filepath.Abs(database)
	if err != nil {
		return "", fmt.Errorf("cannot resolve database %s-lock identity: %s", purpose, lockIOError(err))
	}
	digest := sha256.Sum256([]byte(key))
	return filepath.Join(database+suffix, fmt.Sprintf("%x.lock", digest)), nil
}

func TryAcquirePane(databaseURL string, target Target) (*PaneLock, error) {
	path, err := LockPath(databaseURL, target)
	if err != nil {
		return nil, err
	}
	file, err := openAndTryLock(path, paneInput)
	if err != nil || file == nil {
		return nil, err
	}
	return &PaneLock{file: file, path: path}, nil
}

func AcquirePane(databaseURL string, target Target, deadline time.Time) (*PaneLock, error) {
	return retryLock(deadline, func() (*PaneLock, error) {
		return TryAcquirePane(databaseURL, target)
	})
}

func (lock *PaneLock) ValidateBinding(databaseURL string, target Target) error {
	path, err := LockPath(databaseURL, target)
	if err != nil {
		return err
	}
	if path != lock.path {
		return errors.New("held pane lock binding mismatch")
	}
	opened, err := lock.file.Stat()
	if err != nil {
		return errors.New(lockIOError(err))
	}
	named, err := os.Lstat(path)
	if err != nil {
		return errors.New(lockIOError(err))
	}
	if !named.Mode().IsRegular() || !os.SameFile(opened, named) {
		return errors.New("held pane lock pathname identity mismatch")
	}
	return nil
}

func (lock *PaneLock) Release() error {
	if err := flock(lock.file, unix.LOCK_UN); err != nil {
		return fmt.Errorf("cannot release pane input %s: %s", lock.path, lockIOError(err))
	}
	return nil
}

func (lock *PaneLock) ReacquireWithin(deadline time.Time) (bool, error) {
	return retryLock(deadline, func() (bool, error) {
		return tryLock(lock.file, lock.path, paneInput)
	})
}

func (lock *PaneLock) Close() error {
	return lock.file.Close()
}

func TryAcquireLayout(databaseURL string, fleetID int64) (*LayoutLock, error) {
	path, err := LayoutLockPath(databaseURL, fleetID)
	if err != nil {
		return nil, err
	}
	file, err := openAndTryLock(path, "pane layout")
	if err != nil || file == nil {
		return nil, err
	}
	return &LayoutLock{file: file}, nil
}

func AcquireLayout(databaseURL string, fleetID int64, deadline time.Time) (*LayoutLock, error) {
	return retryLock(deadline, func() (*LayoutLock, error) {
		if !time.Now().Before(deadline) {
			return nil, nil
		}
		lock, err := TryAcquireLayout(databaseURL, fleetID)
		if lock != nil && !time.Now().Before(deadline) {
			return nil, lock.Close()
		}
		return lock, err
	})
}

func (lock *LayoutLock) Close() error {
	return lock.file.Close()
}

func openAndTryLock(path, label string) (*os.File, error) {
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0o777); err != nil {
		return nil, fmt.Errorf("cannot create %s-lock directory %s: %s", label, dir, lockIOError(err))
	}
	file, err := os.OpenFile(path, os.O_RDWR|os.O_CREATE, 0o600)
	if err != nil {
		return nil, fmt.Errorf("cannot open %s lock %s: %s", label, path, lockIOError(err))
	}
	held, err := tryLock(file, path, label)
	if !held {
		return nil, errors.Join(err, file.Close())
	}
	return file, nil
}

func tryLock(file *os.File, path, label string) (bool, error) {
	err := flock(file, unix.LOCK_EX|unix.LOCK_NB)
	if errors.Is(err, unix.EWOULDBLOCK) {
		return false, nil
	}
	if err != nil {
		return false, fmt.Errorf("cannot lock %s %s: %s", label, path, lockIOError(err))
	}
	return true, nil
}

func flock(file *os.File, operation int) error {
	raw, err := file.SyscallConn()
	if err != nil {
		return err
	}
	var lockErr error
	if err := raw.Control(func(fd uintptr) {
		for {
			lockErr = unix.Flock(int(fd), operation)
			if lockErr != unix.EINTR {
				return
			}
		}
	}); err != nil {
		return err
	}
	return lockErr
}

func retryLock[T comparable](deadline time.Time, attempt func() (T, error)) (T, error) {
	var busy T
	for {
		result, err := attempt()
		if err != nil || result != busy {
			return result, err
		}
		left := time.Until(deadline)
		if left <= 0 {
			return busy, nil
		}
		time.Sleep(min(left, lockRetryInterval))
	}
}

func lockIOError(err error) string {
	var errno syscall.Errno
	if !errors.As(err, &errno) {
		return err.Error()
	}
	message := errno.Error()
	first, size := utf8.DecodeRuneInString(message)
	return fmt.Sprintf("%c%s (os error %d)", unicode.ToUpper(first), message[size:], errno)
}
