//go:build darwin || linux

package artifact

import (
	"context"
	"crypto/sha256"
	"errors"
	"io"
	"os"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

type RecoveryDescriptor struct {
	path     string
	deadline time.Time
	file     *os.File
	identity artifactIdentity
	digest   [sha256.Size]byte
	closed   bool
}

func PinRecoveryDescriptor(conn *sqlite3.Conn, run broker.RunRecord, lock *RunLock, deadline time.Time) (*RecoveryDescriptor, error) {
	var pin RecoveryDescriptor
	err := storage.WithBudget(conn, deadline, func() error {
		ctx := conn.GetInterrupt()
		pin.deadline = recoveryDeadline(ctx, deadline)
		paths, err := recoveryDescriptorPaths(conn, run, lock)
		if err != nil {
			return err
		}
		pin.path = paths.Descriptor
		if err := checkRecoveryDeadline(ctx, pin.deadline); err != nil {
			return err
		}
		pin.file, err = openPrivateFile(pin.path, false)
		if errors.Is(err, os.ErrNotExist) {
			if _, err := recoveryDescriptorPaths(conn, run, lock); err != nil {
				return err
			}
			return checkRecoveryDeadline(ctx, pin.deadline)
		}
		if err != nil {
			return err
		}
		pin.identity, err = openArtifactIdentity(pin.file)
		if err != nil {
			return err
		}
		data, err := readRecoveryDescriptor(ctx, pin.file, pin.deadline)
		if err != nil {
			return err
		}
		descriptor, err := ParseLaunchDescriptor(data)
		if err != nil {
			return err
		}
		identity := descriptor.Identity
		if identity.OwnerEpoch <= 0 || identity.OwnerEpoch > run.OwnerEpoch {
			return errors.New("launch descriptor identity mismatch")
		}
		identity.OwnerEpoch = run.OwnerEpoch
		if !identity.Same(ControlIdentityFromRun(run)) {
			return errors.New("launch descriptor identity mismatch")
		}
		pin.digest = sha256.Sum256(data)
		if _, err := recoveryDescriptorPaths(conn, run, lock); err != nil {
			return err
		}
		if err := pin.validateNamed(); err != nil {
			return err
		}
		return checkRecoveryDeadline(ctx, pin.deadline)
	})
	if err != nil {
		return nil, errors.Join(err, pin.Close())
	}
	return &pin, nil
}

func (pin *RecoveryDescriptor) Remove(conn *sqlite3.Conn, run broker.RunRecord, lock *RunLock, deadline time.Time, unlink func(string, time.Time) error) error {
	if pin == nil || pin.closed || pin.path == "" {
		return errors.New("recovery descriptor is not pinned")
	}
	if pin.deadline.Before(deadline) {
		deadline = pin.deadline
	}
	return storage.WithBudget(conn, deadline, func() error {
		ctx := conn.GetInterrupt()
		until := recoveryDeadline(ctx, deadline)
		paths, err := recoveryDescriptorPaths(conn, run, lock)
		if err != nil {
			return err
		}
		if paths.Descriptor != pin.path {
			return errors.New("descriptor pathname changed")
		}
		if err := checkRecoveryDeadline(ctx, until); err != nil {
			return err
		}
		if _, err := os.Lstat(pin.path); errors.Is(err, os.ErrNotExist) {
			if _, err := recoveryDescriptorPaths(conn, run, lock); err != nil {
				return err
			}
			if err := checkRecoveryDeadline(ctx, until); err != nil {
				return err
			}
			return pin.releaseFile()
		} else if err != nil {
			return err
		}
		if pin.file == nil {
			return errors.New("descriptor appeared after absence was pinned")
		}
		if err := pin.validateNamed(); err != nil {
			return err
		}
		data, err := readRecoveryDescriptor(ctx, pin.file, until)
		if err != nil {
			return err
		}
		if sha256.Sum256(data) != pin.digest {
			return errors.New("descriptor content changed before unlink")
		}
		if _, err := recoveryDescriptorPaths(conn, run, lock); err != nil {
			return err
		}
		if err := pin.validateNamed(); err != nil {
			return err
		}
		if err := checkRecoveryDeadline(ctx, until); err != nil {
			return err
		}
		if unlink == nil {
			return errors.New("descriptor removal requires an unlink function")
		}
		if err := unlink(pin.path, until); err != nil {
			return err
		}
		if _, err := os.Lstat(pin.path); err == nil {
			return errors.New("descriptor remains after unlink")
		} else if !errors.Is(err, os.ErrNotExist) {
			return err
		}
		if err := checkRecoveryDeadline(ctx, until); err != nil {
			return err
		}
		return pin.releaseFile()
	})
}

func (pin *RecoveryDescriptor) Close() error {
	if pin == nil {
		return nil
	}
	pin.closed = true
	return pin.releaseFile()
}

func (pin *RecoveryDescriptor) releaseFile() error {
	if pin.file == nil {
		return nil
	}
	file := pin.file
	pin.file = nil
	return file.Close()
}

func (pin *RecoveryDescriptor) validateNamed() error {
	named, err := fileIdentity(pin.path, false)
	if err != nil {
		return err
	}
	opened, err := openArtifactIdentity(pin.file)
	if err != nil {
		return err
	}
	if named != pin.identity || opened != pin.identity {
		return errors.New("descriptor identity changed before unlink")
	}
	return nil
}

func recoveryDescriptorPaths(conn *sqlite3.Conn, run broker.RunRecord, lock *RunLock) (Paths, error) {
	current, err := broker.GetRun(conn, run.RunID)
	if err != nil {
		return Paths{}, err
	}
	if !sameDescriptorRun(current, run) {
		return Paths{}, errors.New("descriptor runtime ownership changed")
	}
	paths, err := lock.validateRun(conn, current)
	if err != nil {
		return Paths{}, err
	}
	process, err := host.InspectProcess(os.Getpid())
	if err != nil {
		return Paths{}, err
	}
	if process == nil || process.Zombie || int64(process.Identity.PID) != run.OwnerPID || process.Identity.StartIdentity != run.OwnerStartIdentity {
		return Paths{}, errors.New("descriptor access requires the current runtime owner")
	}
	return paths, nil
}

func sameDescriptorRun(current, run broker.RunRecord) bool {
	return ControlIdentityFromRun(current).Same(ControlIdentityFromRun(run)) &&
		current.Backend == run.Backend && current.RuntimePath == run.RuntimePath &&
		current.OwnerKind == run.OwnerKind && current.OwnerPID == run.OwnerPID && current.OwnerStartIdentity == run.OwnerStartIdentity &&
		sameDescriptorArtifact(current.RuntimeDirIdentityJSON, run.RuntimeDirIdentityJSON) &&
		sameDescriptorArtifact(current.RunLockIdentityJSON, run.RunLockIdentityJSON) &&
		sameDescriptorField(current.RunnerPID, run.RunnerPID) && sameDescriptorField(current.RunnerStartIdentity, run.RunnerStartIdentity) &&
		sameDescriptorField(current.ChildPID, run.ChildPID) && sameDescriptorField(current.ChildStartIdentity, run.ChildStartIdentity)
}

func sameDescriptorArtifact(a, b []byte) bool {
	if len(a) == 0 || len(b) == 0 {
		return len(a) == len(b)
	}
	var identity artifactIdentity
	return decodeObject(a, &identity, "device", "inode") == nil && identity.matchesJSON(b)
}

func sameDescriptorField[T comparable](a, b *T) bool {
	if a == nil || b == nil {
		return a == b
	}
	return *a == *b
}

func readRecoveryDescriptor(ctx context.Context, file *os.File, deadline time.Time) ([]byte, error) {
	if err := checkRecoveryDeadline(ctx, deadline); err != nil {
		return nil, err
	}
	if _, err := file.Seek(0, io.SeekStart); err != nil {
		return nil, err
	}
	data, err := readDescriptorBytes(file)
	if err != nil {
		return nil, err
	}
	return data, checkRecoveryDeadline(ctx, deadline)
}

func recoveryDeadline(ctx context.Context, deadline time.Time) time.Time {
	if inherited, ok := ctx.Deadline(); ok && inherited.Before(deadline) {
		return inherited
	}
	return deadline
}

func checkRecoveryDeadline(ctx context.Context, deadline time.Time) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	if !time.Now().Before(deadline) {
		return context.DeadlineExceeded
	}
	return nil
}
