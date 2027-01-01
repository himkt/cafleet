package storage

import (
	"encoding/hex"
	"encoding/json/v2"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"unicode/utf8"

	"github.com/ncruces/go-sqlite3"
)

// Identity identifies a durable CAFleet database and its file instance.
type Identity struct {
	InstanceID string
	fileIdentity
}

type fileIdentity struct {
	path   string
	device uint64
	inode  uint64
}

func DecodeIdentity(raw string) (Identity, error) {
	var fields struct {
		Path       string  `json:"canonical_path"`
		InstanceID string  `json:"instance_id"`
		Device     *uint64 `json:"device"`
		Inode      *uint64 `json:"inode"`
	}
	if err := json.Unmarshal([]byte(raw), &fields); err != nil {
		return Identity{}, fmt.Errorf("decode database identity: %w", err)
	}
	if err := validateIdentityFields(fields.Path, fields.InstanceID); err != nil {
		return Identity{}, err
	}
	if fields.Device == nil || fields.Inode == nil {
		return Identity{}, errors.New("database identity requires a device and an inode")
	}
	return Identity{
		InstanceID: fields.InstanceID,
		fileIdentity: fileIdentity{
			path:   fields.Path,
			device: *fields.Device,
			inode:  *fields.Inode,
		},
	}, nil
}

// ReadIdentity reads the current release and durable instance from one SQLite snapshot.
func ReadIdentity(conn *sqlite3.Conn) (identity Identity, err error) {
	if err := conn.GetInterrupt().Err(); err != nil {
		return Identity{}, err
	}
	if conn.GetAutocommit() {
		tx := conn.Begin()
		defer func() {
			if !conn.GetAutocommit() {
				if rollbackErr := tx.Rollback(); rollbackErr != nil {
					identity = Identity{}
					err = errors.Join(err, rollbackErr)
				}
			}
		}()
	}
	state, err := classifySchema(conn)
	if err != nil {
		return Identity{}, err
	}
	if err := state.requireCurrent(); err != nil {
		return Identity{}, err
	}
	instanceID, err := readInstanceID(conn)
	if err != nil {
		return Identity{}, err
	}
	file, err := readFileIdentityFromConnection(conn)
	if err != nil {
		return Identity{}, err
	}
	if err := validateIdentityFields(file.path, instanceID); err != nil {
		return Identity{}, err
	}
	return Identity{InstanceID: instanceID, fileIdentity: file}, nil
}

func readInstanceID(conn *sqlite3.Conn) (_ string, err error) {
	stmt, _, err := conn.Prepare("SELECT instance_id FROM main.runtime_database_identity WHERE singleton_id=1")
	if err != nil {
		return "", err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return "", err
		}
		return "", errors.New("missing durable database instance ID")
	}
	if stmt.ColumnType(0) != sqlite3.TEXT {
		return "", errors.New("durable database instance ID requires SQLite text")
	}
	instanceID := stmt.ColumnText(0)
	if stmt.Step() {
		return "", errors.New("multiple durable database instance IDs")
	}
	return instanceID, stmt.Err()
}

func validateIdentityFields(path, instanceID string) error {
	if !filepath.IsAbs(path) || strings.ContainsRune(path, 0) {
		return errors.New("database identity requires an absolute path")
	}
	if len(instanceID) != 32 {
		return errors.New("database identity requires a 32-digit hexadecimal instance ID")
	}
	if _, err := hex.DecodeString(instanceID); err != nil {
		return fmt.Errorf("decode database instance ID: %w", err)
	}
	return nil
}

func (identity Identity) CanonicalPath() string {
	return identity.path
}

// CanonicalJSON uses the field order and literal encoding of Rust's database identity.
func (identity Identity) CanonicalJSON() ([]byte, error) {
	if err := validateIdentityFields(identity.path, identity.InstanceID); err != nil {
		return nil, err
	}
	return json.Marshal(struct {
		Path       string `json:"canonical_path"`
		Device     uint64 `json:"device"`
		Inode      uint64 `json:"inode"`
		InstanceID string `json:"instance_id"`
	}{
		Path:       identity.path,
		Device:     identity.device,
		Inode:      identity.inode,
		InstanceID: identity.InstanceID,
	})
}

func (identity Identity) Same(other Identity) bool {
	return identity == other
}

// CheckFile verifies the open main database and the file currently at its canonical path.
func (identity Identity) CheckFile(conn *sqlite3.Conn) error {
	file, err := readFileIdentityFromConnection(conn)
	if err != nil {
		return err
	}
	if identity.fileIdentity != file {
		return errors.New("database file identity changed")
	}
	return nil
}

func readFileIdentityFromConnection(conn *sqlite3.Conn) (fileIdentity, error) {
	path := conn.Filename("main").Database()
	if !filepath.IsAbs(path) || !utf8.ValidString(path) {
		return fileIdentity{}, errors.New("database connection requires an absolute UTF-8 file path")
	}
	source, err := connectionFile(conn)
	if err != nil {
		return fileIdentity{}, fmt.Errorf("inspect SQLite database handle: %w", err)
	}
	opened, err := source.stat()
	if err != nil {
		return fileIdentity{}, fmt.Errorf("inspect open database file: %w", err)
	}
	stat, ok := opened.Sys().(*syscall.Stat_t)
	if !ok || !opened.Mode().IsRegular() {
		return fileIdentity{}, errors.New("expected file metadata for the open database")
	}
	canonical, err := canonicalPath(path)
	if err != nil {
		return fileIdentity{}, fmt.Errorf("resolve database path: %w", err)
	}
	current, err := os.Stat(path)
	if err != nil {
		return fileIdentity{}, fmt.Errorf("inspect database path: %w", err)
	}
	if !os.SameFile(current, opened) {
		return fileIdentity{}, errors.New("database path identity changed")
	}
	return fileIdentity{path: canonical, device: uint64(stat.Dev), inode: uint64(stat.Ino)}, nil
}
