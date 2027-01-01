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
	path       string
	device     uint64
	inode      uint64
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
		path:       fields.Path,
		device:     *fields.Device,
		inode:      *fields.Inode,
	}, nil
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
	path := conn.Filename("main").Database()
	if !filepath.IsAbs(path) || !utf8.ValidString(path) {
		return errors.New("database connection requires an absolute UTF-8 file path")
	}
	handle, err := conn.FileControl("main", sqlite3.FCNTL_FILE_POINTER)
	if err != nil {
		return fmt.Errorf("inspect SQLite database handle: %w", err)
	}
	source, err := databaseFileHandle(handle)
	if err != nil {
		return err
	}
	opened, err := source.stat()
	if err != nil {
		return fmt.Errorf("inspect open database file: %w", err)
	}
	stat, ok := opened.Sys().(*syscall.Stat_t)
	if !ok || !opened.Mode().IsRegular() {
		return errors.New("expected file metadata for the open database")
	}
	if uint64(stat.Dev) != identity.device || uint64(stat.Ino) != identity.inode {
		return errors.New("open database file identity changed")
	}
	canonical, err := canonicalPath(path)
	if err != nil {
		return fmt.Errorf("resolve database path: %w", err)
	}
	current, err := os.Stat(path)
	if err != nil {
		return fmt.Errorf("inspect database path: %w", err)
	}
	if canonical != identity.path || !os.SameFile(current, opened) {
		return errors.New("database path identity changed")
	}
	return nil
}
