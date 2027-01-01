//go:build darwin || linux

package artifact

import (
	"crypto/rand"
	"crypto/sha256"
	"encoding/base32"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"

	"github.com/himkt/cafleet/internal/storage"
	"golang.org/x/sys/unix"
)

const (
	namespaceRootName = ".cafleet-runs"
	manifestName      = "identity.json"
	maxManifestBytes  = 65536
)

var (
	errArtifactType    = errors.New("runtime artifact type mismatch")
	errArtifactMode    = errors.New("runtime artifact ownership or permissions mismatch")
	errArtifactChanged = errors.New("runtime artifact changed while opening")
)

type Namespace struct {
	NamespaceDir      string
	NamespaceManifest string
}

type Paths struct {
	NamespaceDir      string
	NamespaceManifest string
	RunDir            string
	Descriptor        string
	ControlSocket     string
	OwnerLock         string
}

func ForDatabase(identity storage.Identity) (Namespace, error) {
	path := identity.CanonicalPath()
	if !filepath.IsAbs(path) || filepath.Clean(path) != path {
		return Namespace{}, errors.New("canonical database path required")
	}
	parent := filepath.Dir(path)
	if parent == path {
		return Namespace{}, errors.New("database parent required")
	}
	canonical, err := identity.CanonicalJSON()
	if err != nil {
		return Namespace{}, err
	}
	sum := sha256.Sum256(canonical)
	name := base32.StdEncoding.WithPadding(base32.NoPadding).EncodeToString(sum[:])
	dir := filepath.Join(parent, namespaceRootName, strings.ToLower(name[:26]))
	return Namespace{NamespaceDir: dir, NamespaceManifest: filepath.Join(dir, manifestName)}, nil
}

func ForRun(identity storage.Identity, runID int64) (Paths, error) {
	if runID <= 0 {
		return Paths{}, errors.New("runtime run ID must be positive")
	}
	namespace, err := ForDatabase(identity)
	if err != nil {
		return Paths{}, err
	}
	dir := filepath.Join(namespace.NamespaceDir, strconv.FormatInt(runID, 10))
	socket := filepath.Join(dir, "control.sock")
	if len(socket) >= len((unix.RawSockaddrUnix{}).Path) {
		return Paths{}, errors.New("complete runtime socket path exceeds platform limit")
	}
	return Paths{
		NamespaceDir:      namespace.NamespaceDir,
		NamespaceManifest: namespace.NamespaceManifest,
		RunDir:            dir,
		Descriptor:        filepath.Join(dir, "launch.json"),
		ControlSocket:     socket,
		OwnerLock:         filepath.Join(dir, "owner.lock"),
	}, nil
}

func (namespace Namespace) Initialize(identity storage.Identity) error {
	canonical, err := identity.CanonicalJSON()
	if err != nil {
		return err
	}
	if len(canonical) > maxManifestBytes {
		return errors.New("runtime namespace manifest exceeds size limit")
	}
	return namespace.withDirectory(identity, true, func(dir *os.File) error {
		err := validateManifest(dir, identity)
		if errors.Is(err, os.ErrNotExist) {
			return publishManifest(dir, canonical, identity)
		}
		return err
	})
}

func (namespace Namespace) Validate(identity storage.Identity) error {
	return namespace.withDirectory(identity, false, func(dir *os.File) error {
		return validateManifest(dir, identity)
	})
}

func (namespace Namespace) withDirectory(identity storage.Identity, create bool, work func(*os.File) error) (err error) {
	expected, err := ForDatabase(identity)
	if err != nil {
		return err
	}
	if namespace != expected {
		return errors.New("runtime namespace paths do not match database identity")
	}
	parent, err := os.Open(filepath.Dir(identity.CanonicalPath()))
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, parent.Close()) }()
	root, err := openPrivateDirectory(parent, namespaceRootName, create)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, root.Close()) }()
	name := filepath.Base(namespace.NamespaceDir)
	dir, err := openPrivateDirectory(root, name, create)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, dir.Close()) }()
	if err := work(dir); err != nil {
		return err
	}
	if err := confirmDirectory(root, name, dir); err != nil {
		return err
	}
	return confirmDirectory(parent, namespaceRootName, root)
}

func openPrivateDirectory(parent *os.File, name string, create bool) (*os.File, error) {
	if create {
		if err := unix.Mkdirat(int(parent.Fd()), name, 0o700); err != nil && !errors.Is(err, os.ErrExist) {
			return nil, err
		}
	}
	return openPrivateArtifact(parent, name, true)
}

func confirmDirectory(parent *os.File, name string, dir *os.File) error {
	named, err := namedArtifact(parent, name, true)
	if err != nil {
		return err
	}
	return matchArtifact(dir, named, 0o700, true)
}

func openPrivateArtifact(parent *os.File, name string, directory bool) (*os.File, error) {
	named, err := namedArtifact(parent, name, directory)
	if err != nil {
		return nil, err
	}
	flags := unix.O_RDONLY | unix.O_NOFOLLOW | unix.O_CLOEXEC | unix.O_NONBLOCK
	mode := os.FileMode(0o600)
	if directory {
		flags |= unix.O_DIRECTORY
		mode = 0o700
	}
	fd, err := unix.Openat(int(parent.Fd()), name, flags, 0)
	if err != nil {
		return nil, err
	}
	file := os.NewFile(uintptr(fd), filepath.Join(parent.Name(), name))
	if err := matchArtifact(file, named, mode, directory); err != nil {
		return nil, errors.Join(err, file.Close())
	}
	return file, nil
}

func namedArtifact(parent *os.File, name string, directory bool) (unix.Stat_t, error) {
	var stat unix.Stat_t
	if err := unix.Fstatat(int(parent.Fd()), name, &stat, unix.AT_SYMLINK_NOFOLLOW); err != nil {
		return stat, err
	}
	wantType := uint32(unix.S_IFREG)
	if directory {
		wantType = unix.S_IFDIR
	}
	if uint32(stat.Mode)&unix.S_IFMT != wantType {
		return stat, errArtifactType
	}
	return stat, nil
}

func matchArtifact(file *os.File, named unix.Stat_t, permissions os.FileMode, directory bool) error {
	info, err := file.Stat()
	if err != nil {
		return err
	}
	if err := checkPrivateMetadata(info, os.Geteuid(), permissions, directory); err != nil {
		return err
	}
	opened := info.Sys().(*syscall.Stat_t)
	if opened.Dev != named.Dev || opened.Ino != named.Ino {
		return errArtifactChanged
	}
	return nil
}

func checkPrivateMetadata(info os.FileInfo, expectedUID int, permissions os.FileMode, directory bool) error {
	if directory && !info.IsDir() || !directory && !info.Mode().IsRegular() {
		return errArtifactType
	}
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok || int(stat.Uid) != expectedUID || info.Mode().Perm() != permissions {
		return errArtifactMode
	}
	return nil
}

func validateManifest(dir *os.File, expected storage.Identity) (err error) {
	file, err := openPrivateArtifact(dir, manifestName, false)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, file.Close()) }()
	data, err := io.ReadAll(io.LimitReader(file, maxManifestBytes+1))
	if err != nil {
		return err
	}
	if len(data) > maxManifestBytes {
		return errors.New("runtime namespace manifest exceeds size limit")
	}
	var fields map[string]jsontext.Value
	if err := json.Unmarshal(data, &fields); err != nil {
		return err
	}
	if len(fields) != 4 {
		return errors.New("runtime namespace identity collision")
	}
	identity, err := storage.DecodeIdentity(string(data))
	if err != nil {
		return err
	}
	if !identity.Same(expected) {
		return errors.New("runtime namespace identity collision")
	}
	named, err := namedArtifact(dir, manifestName, false)
	if err != nil {
		return err
	}
	return matchArtifact(file, named, 0o600, false)
}

func publishManifest(dir *os.File, contents []byte, expected storage.Identity) (err error) {
	stage := ".identity-" + rand.Text()
	fd := int(dir.Fd())
	stagedFD, err := unix.Openat(fd, stage, unix.O_WRONLY|unix.O_CREAT|unix.O_EXCL|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0o600)
	if err != nil {
		return err
	}
	staged := os.NewFile(uintptr(stagedFD), filepath.Join(dir.Name(), stage))
	defer func() { err = errors.Join(err, staged.Close(), unix.Unlinkat(fd, stage, 0)) }()
	named, err := namedArtifact(dir, stage, false)
	if err != nil {
		return err
	}
	if err := matchArtifact(staged, named, 0o600, false); err != nil {
		return err
	}
	if _, err := staged.Write(contents); err != nil {
		return err
	}
	if err := staged.Sync(); err != nil {
		return err
	}
	if err := unix.Linkat(fd, stage, fd, manifestName, 0); err != nil && !errors.Is(err, os.ErrExist) {
		return err
	}
	return validateManifest(dir, expected)
}
