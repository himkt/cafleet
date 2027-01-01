package release

import (
	"archive/tar"
	"bufio"
	"bytes"
	"compress/gzip"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"regexp"
	"strings"
)

type PackageTarget struct {
	Label     string
	BottleTag string
}

type PackageArtifacts struct {
	TargetLabel    string
	ExecutablePath string
	ArchivePath    string
	BottlePath     string
}

type PackageEvidence struct {
	Target, ArchiveName, BottleName               string
	ExecutableSHA256, ArchiveSHA256, BottleSHA256 string
}

var packageVersion = regexp.MustCompile(`^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$`)

func VerifyPackageSet(version, releaseTag string, targets []PackageTarget, artifacts []PackageArtifacts) ([]PackageEvidence, error) {
	if !packageVersion.MatchString(version) || releaseTag != version {
		return nil, errors.New("release tag must match the canonical X.Y.Z version")
	}
	if len(targets) == 0 || len(targets) != len(artifacts) {
		return nil, errors.New("release artifacts must cover the full target registry")
	}
	labels := make(map[string]bool, len(targets))
	tags := make(map[string]bool, len(targets))
	for _, target := range targets {
		if !packageNamePart(target.Label) || !packageNamePart(target.BottleTag) ||
			labels[target.Label] || tags[target.BottleTag] {
			return nil, fmt.Errorf("invalid or duplicate package target %q with bottle tag %q", target.Label, target.BottleTag)
		}
		labels[target.Label], tags[target.BottleTag] = true, true
	}
	byTarget := make(map[string]PackageArtifacts, len(targets))
	for _, artifact := range artifacts {
		if _, duplicate := byTarget[artifact.TargetLabel]; duplicate || !labels[artifact.TargetLabel] {
			return nil, fmt.Errorf("unapproved or repeated artifact target %q", artifact.TargetLabel)
		}
		byTarget[artifact.TargetLabel] = artifact
	}
	evidence := make([]PackageEvidence, 0, len(targets))
	for _, target := range targets {
		verified, err := verifyTargetPackage(version, target, byTarget[target.Label])
		if err != nil {
			return nil, fmt.Errorf("verify package %s: %w", target.Label, err)
		}
		evidence = append(evidence, verified)
	}
	return evidence, nil
}

func packageNamePart(value string) bool {
	return strings.TrimSpace(value) != "" && filepath.Base(value) == value &&
		!strings.ContainsAny(value, "/\\\x00") && value != "." && value != ".."
}

func verifyTargetPackage(version string, target PackageTarget, files PackageArtifacts) (PackageEvidence, error) {
	evidence := PackageEvidence{
		Target: target.Label, ArchiveName: "cafleet-v" + version + "-" + target.Label + ".tar.gz",
		BottleName: "cafleet-" + version + "." + target.BottleTag + ".bottle.tar.gz",
	}
	if filepath.Base(files.ArchivePath) != evidence.ArchiveName || filepath.Base(files.BottlePath) != evidence.BottleName {
		return PackageEvidence{}, fmt.Errorf("expected artifact names %q and %q", evidence.ArchiveName, evidence.BottleName)
	}
	executable, info, err := openPackageFile(files.ExecutablePath)
	if err != nil {
		return PackageEvidence{}, err
	}
	defer executable.Close()
	if info.Mode().Perm()&0o100 == 0 {
		return PackageEvidence{}, errors.New("target executable requires owner execute permission")
	}
	executableHash := sha256.New()
	if _, err := io.Copy(executableHash, executable); err != nil {
		return PackageEvidence{}, err
	}
	evidence.ExecutableSHA256 = hex.EncodeToString(executableHash.Sum(nil))
	payload := packagePayload{executable, info.Size(), evidence.ExecutableSHA256}
	evidence.ArchiveSHA256, err = verifyPackageTar(files.ArchivePath, payload, "cafleet", nil)
	if err != nil {
		return PackageEvidence{}, fmt.Errorf("archive: %w", err)
	}
	keg := "cafleet/" + version
	evidence.BottleSHA256, err = verifyPackageTar(files.BottlePath, payload, keg+"/bin/cafleet", []string{"cafleet", keg, keg + "/bin"})
	if err != nil {
		return PackageEvidence{}, fmt.Errorf("bottle: %w", err)
	}
	return evidence, nil
}

func openPackageFile(path string) (*os.File, os.FileInfo, error) {
	entry, err := os.Lstat(path)
	if err != nil {
		return nil, nil, err
	}
	if !entry.Mode().IsRegular() {
		return nil, nil, fmt.Errorf("expected a regular file at %q", path)
	}
	file, err := os.Open(path)
	if err != nil {
		return nil, nil, err
	}
	info, err := file.Stat()
	if err != nil || !os.SameFile(entry, info) {
		file.Close()
		if err == nil {
			err = fmt.Errorf("package file at %q changed while opening", path)
		}
		return nil, nil, err
	}
	return file, info, nil
}

type packagePayload struct {
	file   *os.File
	size   int64
	digest string
}

func (payload packagePayload) compare(entry io.Reader) error {
	build := io.NewSectionReader(payload.file, 0, payload.size)
	digest := sha256.New()
	var packageBytes, buildBytes [32 * 1024]byte
	for remaining := payload.size; remaining > 0; {
		chunk := int(min(remaining, int64(len(packageBytes))))
		if _, err := io.ReadFull(entry, packageBytes[:chunk]); err != nil {
			return err
		}
		if _, err := io.ReadFull(build, buildBytes[:chunk]); err != nil {
			return err
		}
		if !bytes.Equal(packageBytes[:chunk], buildBytes[:chunk]) {
			return errors.New("packaged executable bytes differ from the build")
		}
		digest.Write(packageBytes[:chunk])
		remaining -= int64(chunk)
	}
	if hex.EncodeToString(digest.Sum(nil)) != payload.digest {
		return errors.New("build executable changed during package verification")
	}
	return nil
}

func verifyPackageTar(path string, payload packagePayload, executable string, directories []string) (string, error) {
	file, _, err := openPackageFile(path)
	if err != nil {
		return "", err
	}
	defer file.Close()
	digest := sha256.New()
	compressed := bufio.NewReader(io.TeeReader(file, digest))
	decoded, err := gzip.NewReader(compressed)
	if err != nil {
		return "", err
	}
	defer decoded.Close()
	decoded.Multistream(false)
	if err := verifyPackageTree(decoded, payload, executable, directories); err != nil {
		return "", err
	}
	if _, err := io.Copy(packageZeroPadding{}, decoded); err != nil {
		return "", err
	}
	if _, err := compressed.ReadByte(); err != io.EOF {
		if err == nil {
			err = errors.New("trailing data after the gzip member")
		}
		return "", err
	}
	return hex.EncodeToString(digest.Sum(nil)), nil
}

const packageTarBlock = 512

type packageTarStream struct {
	input   io.Reader
	read    int
	padding int
}

func (stream *packageTarStream) Read(data []byte) (int, error) {
	n, err := stream.input.Read(data)
	stream.read += n
	pad := min(stream.padding, n)
	stream.padding -= pad
	if valid, paddingErr := (packageZeroPadding{}).Write(data[:pad]); paddingErr != nil {
		return valid, paddingErr
	}
	return n, err
}

func verifyPackageTree(decoded io.Reader, payload packagePayload, executable string, directories []string) error {
	stream := &packageTarStream{input: decoded}
	reader := tar.NewReader(stream)
	tree := make(map[string]bool, len(directories))
	for _, directory := range directories {
		tree[directory] = true
	}
	foundExecutable := false
	for {
		padding := stream.padding
		stream.read = 0
		header, err := reader.Next()
		if err == io.EOF {
			if stream.read != padding+2*packageTarBlock {
				return errors.New("tar end marker is incomplete or has unexpected entries")
			}
			break
		}
		if err != nil {
			return err
		}
		// archive/tar can consume hidden extension headers before returning an entry.
		if stream.read != padding+packageTarBlock {
			return errors.New("unexpected tar extension entry")
		}
		switch header.Typeflag {
		case tar.TypeDir:
			name := strings.TrimSuffix(header.Name, "/")
			if !tree[name] || header.Size != 0 || header.Linkname != "" {
				return fmt.Errorf("unexpected or duplicate tar directory %q", header.Name)
			}
			delete(tree, name)
		case tar.TypeReg:
			if foundExecutable || header.Name != executable || header.Mode&0o100 == 0 ||
				header.Size != payload.size || header.Linkname != "" {
				return fmt.Errorf("unexpected tar executable %q, mode %o, size %d", header.Name, header.Mode, header.Size)
			}
			if err := payload.compare(reader); err != nil {
				return err
			}
			foundExecutable = true
			stream.padding = int((packageTarBlock - header.Size%packageTarBlock) % packageTarBlock)
		default:
			return fmt.Errorf("unexpected tar entry %q of type %d", header.Name, header.Typeflag)
		}
	}
	if !foundExecutable || len(tree) != 0 {
		return errors.New("tar tree is missing its executable or a required directory")
	}
	return nil
}

type packageZeroPadding struct{}

func (packageZeroPadding) Write(data []byte) (int, error) {
	for i, b := range data {
		if b != 0 {
			return i, errors.New("tar contains nonzero padding")
		}
	}
	return len(data), nil
}
