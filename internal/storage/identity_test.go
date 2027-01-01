package storage

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"syscall"
	"testing"
	"time"
)

const identityFixture = "0123456789abcdef0123456789abcdef"

func TestDecodeIdentityRequiresRustIdentityShape(t *testing.T) {
	for _, fixture := range []struct{ name, value string }{
		{"array", `[]`},
		{"relative path", `{"canonical_path":"fixture.db","instance_id":"` + identityFixture + `","device":1,"inode":2}`},
		{"short ID", `{"canonical_path":"/fixture.db","instance_id":"0123","device":1,"inode":2}`},
		{"nonhex ID", `{"canonical_path":"/fixture.db","instance_id":"g123456789abcdef0123456789abcdef","device":1,"inode":2}`},
		{"missing device", `{"canonical_path":"/fixture.db","instance_id":"` + identityFixture + `","inode":2}`},
		{"negative device", `{"canonical_path":"/fixture.db","instance_id":"` + identityFixture + `","device":-1,"inode":2}`},
		{"null inode", `{"canonical_path":"/fixture.db","instance_id":"` + identityFixture + `","device":1,"inode":null}`},
		{"noninteger inode", `{"canonical_path":"/fixture.db","instance_id":"` + identityFixture + `","device":1,"inode":1.5}`},
		{"overflowing inode", `{"canonical_path":"/fixture.db","instance_id":"` + identityFixture + `","device":1,"inode":18446744073709551616}`},
	} {
		t.Run(fixture.name, func(t *testing.T) {
			if _, err := DecodeIdentity(fixture.value); err == nil {
				t.Fatalf("accepted invalid database identity %s", fixture.value)
			}
		})
	}
	decodeIdentityFixture(t, `{"canonical_path":"/fixture.db","instance_id":"`+identityFixture+`","device":0,"inode":18446744073709551615}`)
}

func TestIdentitySameUsesAllFourFields(t *testing.T) {
	t.Run("canonical JSON", func(t *testing.T) {
		const path = "/雪<&>.db"
		const want = `{"canonical_path":"/雪<&>.db","device":12,"inode":18446744073709551615,"instance_id":"` + identityFixture + `"}`
		for _, raw := range []string{
			want,
			`{ "inode": 18446744073709551615, "instance_id": "` + identityFixture + `", "device": 12, "canonical_path": "/\u96ea\u003c\u0026\u003e.db" }`,
		} {
			identity := decodeIdentityFixture(t, raw)
			if got := identity.CanonicalPath(); got != path {
				t.Errorf("canonical path = %q, want %q", got, path)
			}
			if got, err := identity.CanonicalJSON(); err != nil || string(got) != want {
				t.Errorf("canonical JSON = %q, %v; want %s", got, err, want)
			}
		}
	})

	base := decodeIdentityFixture(t, identityJSON(t, "/fixture.db", identityFixture, 1, 2))
	reordered := decodeIdentityFixture(t, `{"inode":2, "device":1, "instance_id":"`+identityFixture+`", "canonical_path":"/fixture.db"}`)
	if !base.Same(reordered) {
		t.Fatal("equal identities with different JSON field order did not match")
	}
	for _, other := range []struct {
		name, path, instance string
		device, inode        uint64
	}{
		{"path", "/other.db", identityFixture, 1, 2},
		{"instance", "/fixture.db", "1123456789abcdef0123456789abcdef", 1, 2},
		{"device", "/fixture.db", identityFixture, 3, 2},
		{"inode", "/fixture.db", identityFixture, 1, 3},
	} {
		t.Run(other.name, func(t *testing.T) {
			changed := decodeIdentityFixture(t, identityJSON(t, other.path, other.instance, other.device, other.inode))
			if base.Same(changed) {
				t.Fatalf("identities matched despite a changed %s", other.name)
			}
		})
	}
}

func TestReadIdentityCapturesCanonicalFileAndDurableInstance(t *testing.T) {
	writer, path := initializedFile(t)
	execSQL(t, writer, "UPDATE runtime_database_identity SET instance_id='"+identityFixture+"'")
	alias := filepath.Join(t.TempDir(), "alias.db")
	if err := os.Symlink(path, alias); err != nil {
		t.Fatal(err)
	}
	canonical, err := filepath.EvalSymlinks(path)
	if err != nil {
		t.Fatal(err)
	}
	got, err := ReadIdentity(openConn(t, alias))
	if err != nil {
		t.Fatal(err)
	}
	want := readFileIdentity(t, canonical, identityFixture)
	if !got.Same(want) || got.CanonicalPath() != canonical || got.InstanceID != identityFixture {
		t.Fatalf("ReadIdentity through symlink = %+v, want %+v", got, want)
	}

	t.Run("parent of symlinked working directory", func(t *testing.T) {
		_, other := initializedFile(t)
		physical := filepath.Join(filepath.Dir(path), "child")
		logical := filepath.Join(filepath.Dir(other), "link")
		if err := os.Mkdir(physical, 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.Symlink(physical, logical); err != nil {
			t.Fatal(err)
		}
		t.Chdir(physical)
		t.Setenv("PWD", logical)
		conn, err := Invocation(filepath.Join("..", filepath.Base(path)), time.Now().Add(5*time.Second))
		if err != nil {
			t.Fatal(err)
		}
		cleanupConn(t, conn)
		if got, err := ReadIdentity(conn); err != nil || !got.Same(want) {
			t.Fatalf("relative database identity = %+v, %v; want %+v", got, err, want)
		}
	})
}

func TestReadIdentityRejectsInvalidDurableRecords(t *testing.T) {
	for _, tc := range []struct{ name, change string }{
		{"missing instance", "DELETE FROM runtime_database_identity"},
		{"invalid hexadecimal text", "UPDATE runtime_database_identity SET instance_id='g123456789abcdef0123456789abcdef'"},
		{"valid hexadecimal bytes stored as BLOB", "UPDATE runtime_database_identity SET instance_id=CAST(instance_id AS BLOB)"},
		{"valid instance in a prior release", "UPDATE cafleet_database SET cafleet_version='" + incompatibleVersion + "'"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			conn, _ := initializedFile(t)
			execSQL(t, conn, "PRAGMA ignore_check_constraints=ON; "+tc.change+"; PRAGMA ignore_check_constraints=OFF")
			if got, err := ReadIdentity(conn); err == nil {
				t.Fatalf("ReadIdentity accepted %s: %+v", tc.name, got)
			}
		})
	}
}

func TestIdentityCheckFileRejectsDisplacedHandleAfterByteIdenticalReplacement(t *testing.T) {
	retained, path := initializedFile(t)
	canonical, err := filepath.EvalSymlinks(path)
	if err != nil {
		t.Fatal(err)
	}
	instance := readValue(t, retained, instanceQuery)
	original := readFileIdentity(t, canonical, instance)
	if err := original.CheckFile(retained); err != nil {
		t.Fatalf("matching open file: %v", err)
	}
	contents, err := os.ReadFile(canonical)
	if err != nil {
		t.Fatal(err)
	}
	clone := filepath.Join(filepath.Dir(canonical), "identical-replacement.db")
	if err := os.WriteFile(clone, contents, 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Rename(clone, canonical); err != nil {
		t.Fatal(err)
	}
	replacement, err := os.ReadFile(canonical)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(replacement, contents) {
		t.Fatal("replacement differs from original database bytes")
	}
	replacementIdentity := readFileIdentity(t, canonical, instance)
	if original.Same(replacementIdentity) {
		t.Fatal("replacement fixture must change the filesystem identity")
	}
	if err := original.CheckFile(retained); err == nil {
		t.Fatal("displaced connection passed with its original file identity")
	}
	if err := replacementIdentity.CheckFile(retained); err == nil {
		t.Fatal("displaced connection passed with the replacement's file identity")
	}
	if got, err := ReadIdentity(retained); err == nil {
		t.Fatalf("ReadIdentity accepted the displaced handle: %+v", got)
	}
	fresh := openConn(t, canonical)
	checkValue(t, retained, instanceQuery, instance)
	checkValue(t, fresh, instanceQuery, instance)
	if got, err := ReadIdentity(fresh); err != nil || !got.Same(replacementIdentity) {
		t.Fatalf("ReadIdentity on replacement = (%+v, %v), want %+v", got, err, replacementIdentity)
	}
	if err := replacementIdentity.CheckFile(fresh); err != nil {
		t.Fatalf("fresh connection to matching replacement: %v", err)
	}
	if err := original.CheckFile(fresh); err == nil {
		t.Fatal("fresh connection passed against the original file identity")
	}
}

func decodeIdentityFixture(t *testing.T, raw string) Identity {
	t.Helper()
	identity, err := DecodeIdentity(raw)
	if err != nil {
		t.Fatalf("decode fixture %s: %v", raw, err)
	}
	return identity
}

func identityJSON(t *testing.T, path, instance string, device, inode uint64) string {
	t.Helper()
	encodedPath, err := json.Marshal(path)
	if err != nil {
		t.Fatal(err)
	}
	return fmt.Sprintf(`{"canonical_path":%s,"instance_id":%q,"device":%d,"inode":%d}`, encodedPath, instance, device, inode)
}

func readFileIdentity(t *testing.T, canonical, instance string) Identity {
	t.Helper()
	info, err := os.Stat(canonical)
	if err != nil {
		t.Fatal(err)
	}
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		t.Fatalf("unexpected stat type %T", info.Sys())
	}
	return decodeIdentityFixture(t, identityJSON(t, canonical, instance, uint64(stat.Dev), uint64(stat.Ino)))
}
