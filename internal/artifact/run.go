//go:build darwin || linux

package artifact

import (
	"encoding/json/v2"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"syscall"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
	"golang.org/x/sys/unix"
)

type artifactIdentity struct {
	Device uint64 `json:"device"`
	Inode  uint64 `json:"inode"`
}

type RunArtifacts struct {
	Paths              Paths
	descriptorIdentity *artifactIdentity
	descriptorFile     *os.File
}

func CreateRunArtifacts(conn *sqlite3.Conn, runID int64, deadline time.Time) (*RunArtifacts, error) {
	var paths Paths
	err := storage.WithBudget(conn, deadline, func() error {
		run, err := broker.GetRun(conn, runID)
		if err != nil {
			return err
		}
		if err := requireRunDatabase(conn, run); err != nil {
			return err
		}
		switch run.Status {
		case "exited", "failed", "lost":
			return errors.New("artifact allocation requires the pending creator")
		}
		if run.OwnerKind != "creator" {
			return errors.New("artifact allocation requires the pending creator")
		}
		if run.RuntimeDirIdentityJSON != nil || run.RunLockIdentityJSON != nil {
			return errors.New("runtime directory requires exclusive allocation or explicit recovery")
		}
		paths, err = ForRun(run.DatabaseIdentity, runID)
		if err != nil {
			return err
		}
		namespace := paths.namespace()
		if err := namespace.Initialize(run.DatabaseIdentity); err != nil {
			return err
		}
		var directory, lock artifactIdentity
		err = namespace.withDirectory(run.DatabaseIdentity, false, func(parent *os.File) (err error) {
			name := filepath.Base(paths.RunDir)
			if err := unix.Mkdirat(int(parent.Fd()), name, 0o700); err != nil {
				return fmt.Errorf("runtime directory requires exclusive allocation or explicit recovery: %w", err)
			}
			dir, err := openPrivateDirectory(parent, name, false)
			if err != nil {
				return err
			}
			defer func() { err = errors.Join(err, dir.Close()) }()
			file, err := createPrivateFileAt(dir, filepath.Base(paths.OwnerLock))
			if err != nil {
				return err
			}
			defer func() { err = errors.Join(err, file.Close()) }()
			directory, err = openArtifactIdentity(dir)
			if err != nil {
				return err
			}
			lock, err = openArtifactIdentity(file)
			if err != nil {
				return err
			}
			return confirmDirectory(parent, name, dir)
		})
		if err != nil {
			return err
		}
		return recordAllocation(conn, run, paths, directory, lock)
	})
	if err != nil {
		return nil, err
	}
	return &RunArtifacts{Paths: paths}, nil
}

func recordAllocation(conn *sqlite3.Conn, run broker.RunRecord, paths Paths, directory, lock artifactIdentity) (err error) {
	dirJSON, err := json.Marshal(directory)
	if err != nil {
		return err
	}
	lockJSON, err := json.Marshal(lock)
	if err != nil {
		return err
	}
	tx, err := conn.BeginImmediate()
	if err != nil {
		return err
	}
	defer func() {
		if !conn.GetAutocommit() {
			err = errors.Join(err, tx.Rollback())
		}
	}()
	if err := requireRunDatabase(conn, run); err != nil {
		return err
	}
	stmt, _, err := conn.Prepare(`UPDATE member_runs SET runtime_path=?1, runtime_dir_identity_json=?2, run_lock_identity_json=?3
		WHERE run_id=?4 AND owner_epoch=?5 AND owner_pid=?6 AND owner_start_identity=?7 AND database_identity_json=?8
		AND owner_kind='creator' AND status NOT IN ('exited','failed','lost')
		AND runtime_dir_identity_json IS NULL AND run_lock_identity_json IS NULL`)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	for i, value := range []string{paths.RunDir, string(dirJSON), string(lockJSON)} {
		if err := stmt.BindText(i+1, value); err != nil {
			return err
		}
	}
	for i, value := range []int64{run.RunID, run.OwnerEpoch, run.OwnerPID} {
		if err := stmt.BindInt64(i+4, value); err != nil {
			return err
		}
	}
	if err := stmt.BindText(7, run.OwnerStartIdentity); err != nil {
		return err
	}
	if err := stmt.BindText(8, run.DatabaseIdentityJSON); err != nil {
		return err
	}
	if err := stmt.Exec(); err != nil {
		return err
	}
	if conn.Changes() != 1 {
		return errors.New("artifact ownership changed during allocation")
	}
	if err := run.DatabaseIdentity.CheckFile(conn); err != nil {
		return err
	}
	return tx.Commit()
}

func RunArtifactsFromRun(conn *sqlite3.Conn, run broker.RunRecord) (*RunArtifacts, error) {
	paths, err := ValidateRunPaths(conn, run)
	if err != nil {
		return nil, err
	}
	return &RunArtifacts{Paths: paths}, nil
}

func ValidateRunPaths(conn *sqlite3.Conn, run broker.RunRecord) (Paths, error) {
	paths, err := registeredRunPaths(conn, run)
	if err != nil {
		return Paths{}, err
	}
	dir, err := fileIdentity(paths.RunDir, true)
	if err != nil {
		return Paths{}, err
	}
	lock, err := fileIdentity(paths.OwnerLock, false)
	if err != nil {
		return Paths{}, err
	}
	if !dir.matchesJSON(run.RuntimeDirIdentityJSON) || !lock.matchesJSON(run.RunLockIdentityJSON) {
		return Paths{}, errors.New("runtime directory or owner lock identity changed; explicit recovery required")
	}
	return paths, nil
}

func registeredRunPaths(conn *sqlite3.Conn, run broker.RunRecord) (Paths, error) {
	if err := requireRunDatabase(conn, run); err != nil {
		return Paths{}, err
	}
	paths, err := ForRun(run.DatabaseIdentity, run.RunID)
	if err != nil {
		return Paths{}, err
	}
	if paths.RunDir != run.RuntimePath {
		return Paths{}, errors.New("runtime registry path mismatch")
	}
	if err := paths.namespace().Validate(run.DatabaseIdentity); err != nil {
		return Paths{}, err
	}
	return paths, nil
}

func requireRunDatabase(conn *sqlite3.Conn, run broker.RunRecord) error {
	recorded, err := decodeControlDatabase([]byte(run.DatabaseIdentityJSON))
	if err != nil {
		return err
	}
	current, err := storage.ReadIdentity(conn)
	if err != nil {
		return err
	}
	if !current.Same(recorded) || !current.Same(run.DatabaseIdentity) {
		return errors.New("runtime database identity changed")
	}
	return nil
}

func (paths Paths) namespace() Namespace {
	return Namespace{NamespaceDir: paths.NamespaceDir, NamespaceManifest: paths.NamespaceManifest}
}

func (identity artifactIdentity) matchesJSON(data []byte) bool {
	var expected artifactIdentity
	return decodeObject(data, &expected, "device", "inode") == nil && identity == expected
}

func fileIdentity(path string, directory bool) (artifactIdentity, error) {
	info, err := os.Lstat(path)
	if err != nil {
		return artifactIdentity{}, err
	}
	mode := os.FileMode(0o600)
	if directory {
		mode = 0o700
	}
	if err := checkPrivateMetadata(info, os.Geteuid(), mode, directory); err != nil {
		return artifactIdentity{}, err
	}
	return identityFromInfo(info)
}

func openArtifactIdentity(file *os.File) (artifactIdentity, error) {
	info, err := file.Stat()
	if err != nil {
		return artifactIdentity{}, err
	}
	return identityFromInfo(info)
}

func identityFromInfo(info os.FileInfo) (artifactIdentity, error) {
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		return artifactIdentity{}, errors.New("runtime artifact filesystem identity unavailable")
	}
	return artifactIdentity{Device: uint64(stat.Dev), Inode: uint64(stat.Ino)}, nil
}

func openPrivateFile(path string, create bool) (file *os.File, err error) {
	parent, err := os.OpenFile(filepath.Dir(path), os.O_RDONLY|unix.O_DIRECTORY|unix.O_NOFOLLOW, 0)
	if err != nil {
		return nil, err
	}
	defer func() {
		if closeErr := parent.Close(); closeErr != nil {
			err = errors.Join(err, closeErr)
			if file != nil {
				err = errors.Join(err, file.Close())
				file = nil
			}
		}
	}()
	name := filepath.Base(path)
	if create {
		return createPrivateFileAt(parent, name)
	}
	return openPrivateArtifact(parent, name, false)
}

func createPrivateFileAt(parent *os.File, name string) (*os.File, error) {
	flags := unix.O_RDWR | unix.O_CREAT | unix.O_EXCL | unix.O_NOFOLLOW | unix.O_CLOEXEC
	fd, err := unix.Openat(int(parent.Fd()), name, flags, 0o600)
	if err != nil {
		return nil, err
	}
	file := os.NewFile(uintptr(fd), filepath.Join(parent.Name(), name))
	named, err := namedArtifact(parent, name, false)
	if err == nil {
		err = matchArtifact(file, named, 0o600, false)
	}
	if err != nil {
		return nil, errors.Join(err, file.Close())
	}
	return file, nil
}
