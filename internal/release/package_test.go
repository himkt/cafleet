package release

import (
	"archive/tar"
	"bytes"
	"compress/gzip"
	"crypto/sha256"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"testing"
)

const packageTestVersion = "0.48.0"

func TestVerifyPackageSetPreservesReleaseNamesOrderAndRawDigests(t *testing.T) {
	targets := []PackageTarget{
		{Label: "aarch64-apple-darwin", BottleTag: "arm64_sonoma"},
		{Label: "x86_64-unknown-linux-musl", BottleTag: "x86_64_linux"},
		{Label: "aarch64-unknown-linux-musl", BottleTag: "arm64_linux"},
	}
	var artifacts []PackageArtifacts
	var want []PackageEvidence
	for _, target := range targets {
		fixture := packageTestBuild(t, packageTestVersion, target)
		artifacts = append(artifacts, fixture.paths)
		want = append(want, PackageEvidence{
			Target:           target.Label,
			ArchiveName:      "cafleet-v0.48.0-" + target.Label + ".tar.gz",
			BottleName:       "cafleet-0.48.0." + target.BottleTag + ".bottle.tar.gz",
			ExecutableSHA256: packageTestDigest(t, fixture.paths.ExecutablePath),
			ArchiveSHA256:    packageTestDigest(t, fixture.paths.ArchivePath),
			BottleSHA256:     packageTestDigest(t, fixture.paths.BottlePath),
		})
	}
	artifacts[0], artifacts[2] = artifacts[2], artifacts[0]
	got, err := VerifyPackageSet(packageTestVersion, packageTestVersion, targets, artifacts)
	if err != nil || !reflect.DeepEqual(got, want) {
		t.Fatalf("package evidence = %+v, %v; want %+v", got, err, want)
	}
}

func TestVerifyPackageSetRejectsReleaseIdentityAndCoverageMismatch(t *testing.T) {
	target := PackageTarget{Label: "aarch64-apple-darwin", BottleTag: "arm64_sonoma"}
	fixture := packageTestBuild(t, packageTestVersion, target)
	other := PackageTarget{Label: "x86_64-unknown-linux-musl", BottleTag: "x86_64_linux"}
	unknown := PackageTarget{Label: "unapproved-target", BottleTag: "unexpected_tag"}
	unknownFixture := packageTestBuild(t, packageTestVersion, unknown)
	wrongVersion := packageTestBuild(t, "00.48.0", target)
	for _, tc := range []struct {
		name, version, tag string
		targets            []PackageTarget
		artifacts          []PackageArtifacts
	}{
		{"wrong release tag", packageTestVersion, "v" + packageTestVersion, []PackageTarget{target}, []PackageArtifacts{fixture.paths}},
		{"noncanonical version", "00.48.0", "00.48.0", []PackageTarget{target}, []PackageArtifacts{wrongVersion.paths}},
		{"empty target registry", packageTestVersion, packageTestVersion, nil, nil},
		{"missing target", packageTestVersion, packageTestVersion, []PackageTarget{target, other}, []PackageArtifacts{fixture.paths}},
		{"unapproved target", packageTestVersion, packageTestVersion, []PackageTarget{target}, []PackageArtifacts{unknownFixture.paths}},
		{"extra target after approved target", packageTestVersion, packageTestVersion, []PackageTarget{target}, []PackageArtifacts{fixture.paths, unknownFixture.paths}},
		{"repeated artifact target", packageTestVersion, packageTestVersion, []PackageTarget{target, other}, []PackageArtifacts{fixture.paths, fixture.paths}},
		{"repeated target label", packageTestVersion, packageTestVersion, []PackageTarget{target, target}, []PackageArtifacts{fixture.paths}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			got, err := VerifyPackageSet(tc.version, tc.tag, tc.targets, tc.artifacts)
			packageTestRefused(t, got, err)
		})
	}
}

func TestVerifyPackageSetRejectsMislabeledArtifacts(t *testing.T) {
	for _, tc := range []struct {
		name, newBase string
		bottle        bool
	}{
		{"archive version", "cafleet-v0.49.0-aarch64-apple-darwin.tar.gz", false},
		{"archive target", "cafleet-v0.48.0-x86_64-unknown-linux-musl.tar.gz", false},
		{"bottle version", "cafleet-0.49.0.arm64_sonoma.bottle.tar.gz", true},
		{"bottle host tag", "cafleet-0.48.0.arm64_linux.bottle.tar.gz", true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			fixture := packageTestBuild(t, packageTestVersion, packageTestDarwin())
			file := &fixture.paths.ArchivePath
			if tc.bottle {
				file = &fixture.paths.BottlePath
			}
			wrong := filepath.Join(filepath.Dir(*file), tc.newBase)
			if err := os.Rename(*file, wrong); err != nil {
				t.Fatal(err)
			}
			*file = wrong
			fixture.refused(t)
		})
	}
}

func TestVerifyPackageSetRejectsWrongExecutableOrKegMembers(t *testing.T) {
	for _, tc := range []struct {
		name   string
		change func(t *testing.T, f packageTestFixture)
	}{
		{"extra archive entry", func(t *testing.T, f packageTestFixture) {
			packageTestWriteTar(t, f.paths.ArchivePath, append(f.archiveEntries(), packageTestRegular("README", "extra", 0o644)), nil)
		}},
		{"duplicate archive executable", func(t *testing.T, f packageTestFixture) {
			packageTestWriteTar(t, f.paths.ArchivePath, append(f.archiveEntries(), f.archiveEntries()[0]), nil)
		}},
		{"path traversal alias", func(t *testing.T, f packageTestFixture) {
			packageTestWriteTar(t, f.paths.ArchivePath, []packageTestEntry{packageTestRegular("nested/../cafleet", f.payload, 0o755)}, nil)
		}},
		{"absolute archive entry", func(t *testing.T, f packageTestFixture) {
			packageTestWriteTar(t, f.paths.ArchivePath, []packageTestEntry{packageTestRegular("/cafleet", f.payload, 0o755)}, nil)
		}},
		{"archive symlink", func(t *testing.T, f packageTestFixture) {
			packageTestWriteTar(t, f.paths.ArchivePath, []packageTestEntry{{header: tar.Header{Name: "cafleet", Typeflag: tar.TypeSymlink, Mode: 0o755, Linkname: "elsewhere"}}}, nil)
		}},
		{"archive member without execute permission", func(t *testing.T, f packageTestFixture) {
			packageTestWriteTar(t, f.paths.ArchivePath, []packageTestEntry{packageTestRegular("cafleet", f.payload, 0o644)}, nil)
		}},
		{"archive bytes differ", func(t *testing.T, f packageTestFixture) {
			changed := "x" + f.payload[1:]
			packageTestWriteTar(t, f.paths.ArchivePath, []packageTestEntry{packageTestRegular("cafleet", changed, 0o755)}, nil)
		}},
		{"bottle payload truncated", func(t *testing.T, f packageTestFixture) {
			entries := f.bottleEntries()
			entries[3] = packageTestRegular(entries[3].header.Name, f.payload[:len(f.payload)-1], 0o755)
			packageTestWriteTar(t, f.paths.BottlePath, entries, nil)
		}},
		{"bottle keg has wrong version", func(t *testing.T, f packageTestFixture) {
			f.version = "0.49.0"
			packageTestWriteTar(t, f.paths.BottlePath, f.bottleEntries(), nil)
		}},
		{"bottle hard link", func(t *testing.T, f packageTestFixture) {
			entries := f.bottleEntries()
			entries[3] = packageTestEntry{header: tar.Header{Name: entries[3].header.Name, Typeflag: tar.TypeLink, Linkname: "elsewhere", Mode: 0o755}}
			packageTestWriteTar(t, f.paths.BottlePath, entries, nil)
		}},
		{"missing keg directory", func(t *testing.T, f packageTestFixture) {
			entries := f.bottleEntries()
			packageTestWriteTar(t, f.paths.BottlePath, append(entries[:2], entries[3]), nil)
		}},
		{"duplicate keg directory", func(t *testing.T, f packageTestFixture) {
			entries := f.bottleEntries()
			packageTestWriteTar(t, f.paths.BottlePath, append(entries, entries[1]), nil)
		}},
		{"unexpected keg file", func(t *testing.T, f packageTestFixture) {
			entries := append(f.bottleEntries(), packageTestRegular("cafleet/0.48.0/bin/other", "extra", 0o755))
			packageTestWriteTar(t, f.paths.BottlePath, entries, nil)
		}},
		{"build executable without execute permission", func(t *testing.T, f packageTestFixture) {
			if err := os.Chmod(f.paths.ExecutablePath, 0o644); err != nil {
				t.Fatal(err)
			}
		}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			fixture := packageTestBuild(t, packageTestVersion, packageTestDarwin())
			tc.change(t, fixture)
			fixture.refused(t)
		})
	}
}

func TestVerifyPackageSetConsumesAndValidatesCompleteContainers(t *testing.T) {
	for _, tc := range []struct {
		name   string
		change func(t *testing.T, f packageTestFixture)
	}{
		{"invalid gzip header", func(t *testing.T, f packageTestFixture) {
			packageTestWriteBytes(t, f.paths.ArchivePath, []byte("not gzip"), 0o600)
		}},
		{"truncated gzip trailer", func(t *testing.T, f packageTestFixture) {
			data := packageTestRead(t, f.paths.ArchivePath)
			packageTestWriteBytes(t, f.paths.ArchivePath, data[:len(data)-3], 0o600)
		}},
		{"bad gzip checksum after complete tar", func(t *testing.T, f packageTestFixture) {
			data := packageTestRead(t, f.paths.BottlePath)
			data[len(data)-8] ^= 1
			packageTestWriteBytes(t, f.paths.BottlePath, data, 0o600)
		}},
		{"nonzero tar suffix", func(t *testing.T, f packageTestFixture) {
			packageTestWriteTar(t, f.paths.ArchivePath, f.archiveEntries(), []byte("extra data after the tar terminator"))
		}},
		{"second gzip member", func(t *testing.T, f packageTestFixture) {
			data := packageTestRead(t, f.paths.ArchivePath)
			packageTestWriteBytes(t, f.paths.ArchivePath, append(data, data...), 0o600)
		}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			fixture := packageTestBuild(t, packageTestVersion, packageTestDarwin())
			tc.change(t, fixture)
			fixture.refused(t)
		})
	}
}

func TestVerifyPackageSetReturnsNoPartialEvidenceAfterLaterPackageFailure(t *testing.T) {
	first := packageTestBuild(t, packageTestVersion, packageTestDarwin())
	second := packageTestBuild(t, packageTestVersion, PackageTarget{Label: "x86_64-unknown-linux-musl", BottleTag: "x86_64_linux"})
	if err := os.Remove(second.paths.BottlePath); err != nil {
		t.Fatal(err)
	}
	got, err := VerifyPackageSet(packageTestVersion, packageTestVersion, []PackageTarget{first.target, second.target}, []PackageArtifacts{first.paths, second.paths})
	packageTestRefused(t, got, err)
}

type packageTestFixture struct {
	version, payload string
	target           PackageTarget
	paths            PackageArtifacts
}

func packageTestDarwin() PackageTarget {
	return PackageTarget{Label: "aarch64-apple-darwin", BottleTag: "arm64_sonoma"}
}

func packageTestBuild(t *testing.T, version string, target PackageTarget) packageTestFixture {
	t.Helper()
	root := t.TempDir()
	fixture := packageTestFixture{
		version: version, payload: "fixture " + target.Label + "\x00\xff\n", target: target,
		paths: PackageArtifacts{
			TargetLabel: target.Label, ExecutablePath: filepath.Join(root, "cafleet"),
			ArchivePath: filepath.Join(root, "cafleet-v"+version+"-"+target.Label+".tar.gz"),
			BottlePath:  filepath.Join(root, "cafleet-"+version+"."+target.BottleTag+".bottle.tar.gz"),
		},
	}
	packageTestWriteBytes(t, fixture.paths.ExecutablePath, []byte(fixture.payload), 0o755)
	packageTestWriteTar(t, fixture.paths.ArchivePath, fixture.archiveEntries(), make([]byte, 512))
	packageTestWriteTar(t, fixture.paths.BottlePath, fixture.bottleEntries(), nil)
	return fixture
}

func (f packageTestFixture) archiveEntries() []packageTestEntry {
	return []packageTestEntry{packageTestRegular("cafleet", f.payload, 0o755)}
}

func (f packageTestFixture) bottleEntries() []packageTestEntry {
	version := "cafleet/" + f.version
	return []packageTestEntry{
		{header: tar.Header{Name: "cafleet/", Mode: 0o755, Typeflag: tar.TypeDir}},
		{header: tar.Header{Name: version + "/", Mode: 0o755, Typeflag: tar.TypeDir}},
		{header: tar.Header{Name: version + "/bin/", Mode: 0o755, Typeflag: tar.TypeDir}},
		packageTestRegular(version+"/bin/cafleet", f.payload, 0o755),
	}
}

func (f packageTestFixture) refused(t *testing.T) {
	t.Helper()
	got, err := VerifyPackageSet(packageTestVersion, packageTestVersion, []PackageTarget{f.target}, []PackageArtifacts{f.paths})
	packageTestRefused(t, got, err)
}

type packageTestEntry struct {
	header tar.Header
	body   string
}

func packageTestRegular(name, body string, mode int64) packageTestEntry {
	return packageTestEntry{header: tar.Header{Name: name, Size: int64(len(body)), Mode: mode, Typeflag: tar.TypeReg}, body: body}
}

func packageTestWriteTar(t *testing.T, path string, entries []packageTestEntry, tail []byte) {
	t.Helper()
	var contents bytes.Buffer
	gzipWriter := gzip.NewWriter(&contents)
	tarWriter := tar.NewWriter(gzipWriter)
	for _, entry := range entries {
		if err := tarWriter.WriteHeader(&entry.header); err != nil {
			t.Fatal(err)
		}
		if entry.body != "" {
			if _, err := tarWriter.Write([]byte(entry.body)); err != nil {
				t.Fatal(err)
			}
		}
	}
	if err := tarWriter.Close(); err != nil {
		t.Fatal(err)
	}
	if _, err := gzipWriter.Write(tail); err != nil {
		t.Fatal(err)
	}
	if err := gzipWriter.Close(); err != nil {
		t.Fatal(err)
	}
	packageTestWriteBytes(t, path, contents.Bytes(), 0o600)
}

func packageTestWriteBytes(t *testing.T, path string, contents []byte, mode os.FileMode) {
	t.Helper()
	if err := os.WriteFile(path, contents, mode); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(path, mode); err != nil {
		t.Fatal(err)
	}
}

func packageTestRead(t *testing.T, path string) []byte {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return data
}

func packageTestDigest(t *testing.T, path string) string {
	t.Helper()
	return fmt.Sprintf("%x", sha256.Sum256(packageTestRead(t, path)))
}

func packageTestRefused(t *testing.T, got []PackageEvidence, err error) {
	t.Helper()
	if err == nil || len(got) != 0 {
		t.Fatalf("invalid release produced evidence %+v, error %v", got, err)
	}
}
