//go:build darwin || linux

package artifact

import (
	"encoding/json"
	"encoding/json/jsontext"
	jsonv2 "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const descriptorLimit = 1024 * 1024

var (
	errMalformedDescriptor = errors.New("malformed launch descriptor")
	errDescriptorLimit     = errors.New("launch descriptor exceeds private size limit")
)

type ControlIdentity struct {
	DatabaseIdentityJSON json.RawMessage `json:"database_identity_json"`
	FleetID              int64           `json:"fleet_id"`
	MemberID             int64           `json:"member_id"`
	DirectorMemberID     int64           `json:"director_member_id"`
	RunID                int64           `json:"run_id"`
	OwnerEpoch           int64           `json:"owner_epoch"`
	LaunchNonce          string          `json:"launch_nonce"`
}

func ControlIdentityFromRun(run broker.RunRecord) ControlIdentity {
	return ControlIdentity{
		DatabaseIdentityJSON: json.RawMessage(run.DatabaseIdentityJSON),
		FleetID:              run.FleetID,
		MemberID:             run.MemberID,
		DirectorMemberID:     run.DirectorMemberID,
		RunID:                run.RunID,
		OwnerEpoch:           run.OwnerEpoch,
		LaunchNonce:          run.LaunchNonce,
	}
}

func (identity ControlIdentity) Same(other ControlIdentity) bool {
	if identity.FleetID != other.FleetID || identity.MemberID != other.MemberID ||
		identity.DirectorMemberID != other.DirectorMemberID || identity.RunID != other.RunID ||
		identity.OwnerEpoch != other.OwnerEpoch || identity.LaunchNonce != other.LaunchNonce {
		return false
	}
	database, err := decodeControlDatabase(identity.DatabaseIdentityJSON)
	if err != nil {
		return false
	}
	otherDatabase, err := decodeControlDatabase(other.DatabaseIdentityJSON)
	return err == nil && database.Same(otherDatabase)
}

func decodeControlDatabase(raw []byte) (storage.Identity, error) {
	var fields map[string]jsontext.Value
	if err := jsonv2.Unmarshal(raw, &fields); err != nil || len(fields) != 4 {
		return storage.Identity{}, errors.New("invalid control database identity")
	}
	return storage.DecodeIdentity(string(raw))
}

type TerminalSize struct {
	Rows uint16 `json:"rows"`
	Cols uint16 `json:"cols"`
}

type SpawnSpec struct {
	Argv        []string     `json:"argv"`
	Cwd         string       `json:"cwd"`
	Environment [][2]string  `json:"environment"`
	Size        TerminalSize `json:"size"`
}

type LaunchDescriptor struct {
	Identity ControlIdentity `json:"identity"`
	Spawn    SpawnSpec       `json:"spawn"`
}

func NewLaunchDescriptor(run broker.RunRecord, spawn SpawnSpec) (LaunchDescriptor, error) {
	if err := spawn.validate(); err != nil {
		return LaunchDescriptor{}, err
	}
	if _, err := decodeControlDatabase([]byte(run.DatabaseIdentityJSON)); err != nil {
		return LaunchDescriptor{}, err
	}
	return LaunchDescriptor{Identity: ControlIdentityFromRun(run), Spawn: spawn}, nil
}

func (spawn SpawnSpec) validate() error {
	if len(spawn.Argv) == 0 || spawn.Argv[0] == "" {
		return errors.New("native argv requires an executable")
	}
	for _, arg := range spawn.Argv {
		if strings.ContainsRune(arg, 0) {
			return errors.New("native argv contains a NUL")
		}
	}
	info, err := os.Stat(spawn.Cwd)
	if !filepath.IsAbs(spawn.Cwd) || err != nil || !info.IsDir() {
		return errors.New("native cwd must be an existing absolute directory")
	}
	for _, pair := range spawn.Environment {
		if pair[0] == "" || strings.ContainsAny(pair[0], "=\x00") || strings.ContainsRune(pair[1], 0) {
			return errors.New("invalid native environment override")
		}
	}
	if spawn.Size.Rows == 0 || spawn.Size.Cols == 0 {
		return errors.New("terminal dimensions must be positive")
	}
	return nil
}

func ParseLaunchDescriptor(data []byte) (LaunchDescriptor, error) {
	var wire struct {
		Identity jsontext.Value `json:"identity"`
		Spawn    jsontext.Value `json:"spawn"`
	}
	var descriptor LaunchDescriptor
	if decodeObject(data, &wire, "identity", "spawn") != nil ||
		decodeObject(wire.Identity, &descriptor.Identity, "database_identity_json", "fleet_id", "member_id",
			"director_member_id", "run_id", "owner_epoch", "launch_nonce") != nil ||
		jsontext.Value(descriptor.Identity.DatabaseIdentityJSON).Kind() != '{' {
		return LaunchDescriptor{}, errMalformedDescriptor
	}
	spawn, err := parseSpawnSpec(wire.Spawn)
	if err != nil {
		return LaunchDescriptor{}, err
	}
	descriptor.Spawn = spawn
	return descriptor, nil
}

func parseSpawnSpec(data []byte) (SpawnSpec, error) {
	var wire struct {
		Argv        []*string      `json:"argv"`
		Cwd         string         `json:"cwd"`
		Environment [][2]*string   `json:"environment"`
		Size        jsontext.Value `json:"size"`
	}
	var spawn SpawnSpec
	if decodeObject(data, &wire, "argv", "cwd", "environment", "size") != nil ||
		decodeObject(wire.Size, &spawn.Size, "rows", "cols") != nil {
		return SpawnSpec{}, errMalformedDescriptor
	}
	spawn.Cwd = wire.Cwd
	spawn.Argv = make([]string, len(wire.Argv))
	for i, arg := range wire.Argv {
		if arg == nil {
			return SpawnSpec{}, errMalformedDescriptor
		}
		spawn.Argv[i] = *arg
	}
	spawn.Environment = make([][2]string, len(wire.Environment))
	for i, pair := range wire.Environment {
		if pair[0] == nil || pair[1] == nil {
			return SpawnSpec{}, errMalformedDescriptor
		}
		spawn.Environment[i] = [2]string{*pair[0], *pair[1]}
	}
	return spawn, nil
}

func decodeObject(data []byte, destination any, required ...string) error {
	var fields map[string]jsontext.Value
	if err := jsonv2.Unmarshal(data, &fields); err != nil || len(fields) != len(required) {
		return errMalformedDescriptor
	}
	for _, name := range required {
		if field, ok := fields[name]; !ok || field.Kind() == 'n' || string(field) == "-0" {
			return errMalformedDescriptor
		}
	}
	if err := jsonv2.Unmarshal(data, destination, jsonv2.RejectUnknownMembers(true)); err != nil {
		return errMalformedDescriptor
	}
	return nil
}

func LoadDescriptor(conn *sqlite3.Conn, path string) (_ LaunchDescriptor, err error) {
	if !filepath.IsAbs(path) {
		return LaunchDescriptor{}, errors.New("absolute runner descriptor path required")
	}
	file, err := openPrivateFile(path, false)
	if err != nil {
		return LaunchDescriptor{}, err
	}
	defer func() { err = errors.Join(err, file.Close()) }()
	data, err := readDescriptorBytes(file)
	if err != nil {
		return LaunchDescriptor{}, err
	}
	descriptor, err := ParseLaunchDescriptor(data)
	if err != nil {
		return LaunchDescriptor{}, err
	}
	if err := descriptor.Spawn.validate(); err != nil {
		return LaunchDescriptor{}, err
	}
	run, err := broker.GetRun(conn, descriptor.Identity.RunID)
	if err != nil {
		return LaunchDescriptor{}, err
	}
	paths, err := ValidateRunPaths(conn, run)
	if err != nil {
		return LaunchDescriptor{}, err
	}
	if path != paths.Descriptor {
		return LaunchDescriptor{}, errors.New("runner descriptor was not allocated for this run")
	}
	if run.OwnerKind != "creator" || !descriptor.Identity.Same(ControlIdentityFromRun(run)) {
		return LaunchDescriptor{}, errors.New("launch descriptor identity mismatch")
	}
	opened, err := openArtifactIdentity(file)
	if err != nil {
		return LaunchDescriptor{}, err
	}
	current, err := fileIdentity(path, false)
	if err != nil {
		return LaunchDescriptor{}, err
	}
	if opened != current {
		return LaunchDescriptor{}, errArtifactChanged
	}
	return descriptor, nil
}

func readDescriptorBytes(file *os.File) ([]byte, error) {
	data, err := io.ReadAll(io.LimitReader(file, descriptorLimit+1))
	if err != nil {
		return nil, err
	}
	if len(data) > descriptorLimit {
		return nil, errDescriptorLimit
	}
	return data, nil
}

func (artifacts *RunArtifacts) WriteDescriptor(descriptor LaunchDescriptor) error {
	database, err := decodeControlDatabase(descriptor.Identity.DatabaseIdentityJSON)
	if err != nil {
		return err
	}
	expected, err := ForRun(database, descriptor.Identity.RunID)
	if err != nil {
		return err
	}
	if artifacts.Paths != expected {
		return errors.New("descriptor path mismatch")
	}
	if err := descriptor.Spawn.validate(); err != nil {
		return err
	}
	data, err := jsonv2.Marshal(descriptor)
	if err != nil {
		return err
	}
	if len(data) > descriptorLimit {
		return errDescriptorLimit
	}
	file, err := openPrivateFile(artifacts.Paths.Descriptor, true)
	if err != nil {
		return err
	}
	identity, err := openArtifactIdentity(file)
	if err != nil {
		return errors.Join(err, file.Close())
	}
	previous := artifacts.descriptorFile
	artifacts.descriptorIdentity = &identity
	artifacts.descriptorFile = file
	if previous != nil {
		if err := previous.Close(); err != nil {
			return err
		}
	}
	if _, err := file.Write(data); err != nil {
		return err
	}
	return file.Sync()
}

func (artifacts *RunArtifacts) RemoveDescriptor() error {
	path := artifacts.Paths.Descriptor
	current, err := fileIdentity(path, false)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	if artifacts.descriptorIdentity != nil && *artifacts.descriptorIdentity != current {
		return errors.New("descriptor identity changed before unlink")
	}
	if err := os.Remove(path); err != nil && !errors.Is(err, os.ErrNotExist) {
		return fmt.Errorf("descriptor unlink failed: %w", err)
	}
	return nil
}

func (artifacts *RunArtifacts) Close() error {
	if artifacts.descriptorFile == nil {
		return nil
	}
	err := artifacts.RemoveDescriptor()
	file := artifacts.descriptorFile
	artifacts.descriptorFile = nil
	return errors.Join(err, file.Close())
}
