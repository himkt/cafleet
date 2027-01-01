//go:build darwin || linux

package artifact

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/ncruces/go-sqlite3"
	"golang.org/x/sys/unix"
)

type ArtifactLossKind string

const (
	DirectoryMissing  ArtifactLossKind = "directory_missing"
	DirectoryReplaced ArtifactLossKind = "directory_replaced"
	LockMissing       ArtifactLossKind = "lock_missing"
	LockReplaced      ArtifactLossKind = "lock_replaced"
)

type ArtifactLoss struct {
	Kind     ArtifactLossKind
	Identity json.RawMessage
}

func RecoveryPaths(conn *sqlite3.Conn, run broker.RunRecord) (Paths, *ArtifactLoss, error) {
	paths, err := registeredRunPaths(conn, run)
	if err != nil {
		return Paths{}, nil, err
	}
	directory, err := recordedArtifactIdentity(run.RuntimeDirIdentityJSON, "directory")
	if err != nil {
		return Paths{}, nil, err
	}
	lock, err := recordedArtifactIdentity(run.RunLockIdentityJSON, "lock")
	if err != nil {
		return Paths{}, nil, err
	}
	loss, err := observeRecoveryArtifact(paths.RunDir, directory, true, DirectoryMissing, DirectoryReplaced)
	if err != nil || loss != nil {
		return Paths{}, loss, err
	}
	loss, err = observeRecoveryArtifact(paths.OwnerLock, lock, false, LockMissing, LockReplaced)
	if dirLoss, dirErr := observeRecoveryArtifact(paths.RunDir, directory, true, DirectoryMissing, DirectoryReplaced); dirErr != nil || dirLoss != nil {
		return Paths{}, dirLoss, dirErr
	}
	if err != nil || loss != nil {
		return Paths{}, loss, err
	}
	return paths, nil, nil
}

func recordedArtifactIdentity(raw json.RawMessage, name string) (artifactIdentity, error) {
	var identity artifactIdentity
	if len(raw) == 0 {
		return identity, fmt.Errorf("runtime recovery requires a recorded %s identity", name)
	}
	if err := decodeObject(raw, &identity, "device", "inode"); err != nil {
		return artifactIdentity{}, fmt.Errorf("invalid recorded runtime %s identity: %w", name, err)
	}
	return identity, nil
}

func observeRecoveryArtifact(path string, expected artifactIdentity, directory bool, missing, replaced ArtifactLossKind) (*ArtifactLoss, error) {
	identity, err := fileIdentity(path, directory)
	if errors.Is(err, os.ErrNotExist) {
		return &ArtifactLoss{Kind: missing}, nil
	}
	if err != nil || identity == expected {
		return nil, err
	}
	data, err := json.Marshal(identity)
	if err != nil {
		return nil, err
	}
	return &ArtifactLoss{Kind: replaced, Identity: data}, nil
}

type RunLock struct {
	file *os.File
}

func AcquireRunLock(conn *sqlite3.Conn, owner broker.RunOwner) (*RunLock, error) {
	run, err := readLockOwner(conn, owner)
	if err != nil {
		return nil, err
	}
	paths, err := ValidateRunPaths(conn, run)
	if err != nil {
		return nil, err
	}
	return acquireValidatedLock(conn, owner, run, paths.OwnerLock)
}

func AcquireRecoveryLock(conn *sqlite3.Conn, owner broker.RunOwner) (*RunLock, *ArtifactLoss, error) {
	run, err := readLockOwner(conn, owner)
	if err != nil {
		return nil, nil, err
	}
	paths, loss, err := RecoveryPaths(conn, run)
	if err != nil || loss != nil {
		return nil, loss, err
	}
	lock, err := acquireValidatedLock(conn, owner, run, paths.OwnerLock)
	return lock, nil, err
}

func readLockOwner(conn *sqlite3.Conn, owner broker.RunOwner) (broker.RunRecord, error) {
	run, err := broker.GetRun(conn, owner.RunID)
	if err != nil {
		return broker.RunRecord{}, err
	}
	current := run.Owner()
	if current != owner {
		// Stored identity objects can differ in member order and whitespace.
		selectedDB, err := decodeControlDatabase([]byte(owner.DatabaseIdentityJSON))
		current.DatabaseIdentityJSON = owner.DatabaseIdentityJSON
		if err != nil || current != owner || !run.DatabaseIdentity.Same(selectedDB) {
			return broker.RunRecord{}, errors.New("stale runtime owner")
		}
	}
	return run, nil
}

func acquireValidatedLock(conn *sqlite3.Conn, owner broker.RunOwner, run broker.RunRecord, path string) (*RunLock, error) {
	file, err := openPrivateFile(path, false)
	if err != nil {
		return nil, err
	}
	if err := checkOpenedLock(file, run.RunLockIdentityJSON); err != nil {
		return nil, errors.Join(err, file.Close())
	}
	for {
		err = unix.Flock(int(file.Fd()), unix.LOCK_EX|unix.LOCK_NB)
		if !errors.Is(err, unix.EINTR) {
			break
		}
	}
	if errors.Is(err, unix.EWOULDBLOCK) {
		return nil, file.Close()
	}
	if err != nil {
		return nil, errors.Join(err, file.Close())
	}
	lock := &RunLock{file: file}
	if err := lock.Validate(conn, owner); err != nil {
		return nil, errors.Join(err, lock.Close())
	}
	return lock, nil
}

func (lock *RunLock) Validate(conn *sqlite3.Conn, owner broker.RunOwner) error {
	run, err := readLockOwner(conn, owner)
	if err != nil {
		return err
	}
	_, err = lock.validateRun(conn, run)
	return err
}

func (lock *RunLock) validateRun(conn *sqlite3.Conn, run broker.RunRecord) (Paths, error) {
	if lock == nil || lock.file == nil {
		return Paths{}, errors.New("runtime owner lock is not held")
	}
	paths, err := ValidateRunPaths(conn, run)
	if err != nil {
		return Paths{}, err
	}
	if paths.OwnerLock != lock.file.Name() {
		return Paths{}, errors.New("open owner lock path mismatch")
	}
	if err := checkOpenedLock(lock.file, run.RunLockIdentityJSON); err != nil {
		return Paths{}, err
	}
	return paths, nil
}

func checkOpenedLock(file *os.File, expected json.RawMessage) error {
	identity, err := openArtifactIdentity(file)
	if err != nil {
		return err
	}
	if !identity.matchesJSON(expected) {
		return errors.New("open owner lock identity mismatch")
	}
	return nil
}

func (lock *RunLock) Close() error {
	if lock == nil || lock.file == nil {
		return nil
	}
	file := lock.file
	lock.file = nil
	return file.Close()
}
