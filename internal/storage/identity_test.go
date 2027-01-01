package storage

import (
	"encoding/json"
	"fmt"
	"testing"
)

const identityFixture = "0123456789abcdef0123456789abcdef"

func TestDecodeIdentityRequiresCanonicalFields(t *testing.T) {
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
