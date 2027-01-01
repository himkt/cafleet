package config

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/himkt/cafleet"
)

func unsetConfigEnv(t *testing.T, name string) {
	t.Helper()
	t.Setenv(name, "")
	if err := os.Unsetenv(name); err != nil {
		t.Fatal(err)
	}
}

func TestHomeAndDefaultDatabasePreserveTheAbsoluteHome(t *testing.T) {
	home := t.TempDir() + "/missing/../test home/"
	t.Setenv("HOME", home)
	if got, err := Home(); err != nil || got != home {
		t.Fatalf("Home() = %q, %v; want %q", got, err, home)
	}
	want := "sqlite:///" + home + "/.local/share/cafleet/cafleet_" + cafleet.Version + ".db"
	if got, err := DatabaseURL(nil); err != nil || got != want {
		t.Fatalf("DatabaseURL(nil) = %q, %v; want %q", got, err, want)
	}
}

func TestUnusableHomeOnlyPreventsDefaultDatabaseSelection(t *testing.T) {
	for _, tc := range []struct {
		name, value, wantError string
	}{
		{"unset", "", "HOME is not set"},
		{"empty", "", "HOME must be an absolute path (got '')"},
		{"relative", "relative", "HOME must be an absolute path (got 'relative')"},
		{"non-UTF-8", "/" + string([]byte{0xff}), "HOME is not valid UTF-8"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if tc.name == "unset" {
				unsetConfigEnv(t, "HOME")
			} else {
				t.Setenv("HOME", tc.value)
			}
			if _, err := Home(); err == nil || err.Error() != tc.wantError {
				t.Fatalf("Home() error = %v; want %q", err, tc.wantError)
			}
			wantDefaultError := tc.wantError + "; cannot derive the default database path"
			if _, err := DatabaseURL(nil); err == nil || err.Error() != wantDefaultError {
				t.Fatalf("DatabaseURL(nil) error = %v; want %q", err, wantDefaultError)
			}
			for _, explicit := range []string{"sqlite:///~/custom.db", ""} {
				if got, err := DatabaseURL(&explicit); err != nil || got != explicit {
					t.Fatalf("DatabaseURL(%q) = %q, %v; want explicit value", explicit, got, err)
				}
			}
		})
	}
}

func TestResolveUsesTheFallbackOnlyWhenUnset(t *testing.T) {
	const name = "CAFLEET_TEST_CONFIG_DIR"
	fallback := filepath.Join(t.TempDir(), "fallback")
	absolute := t.TempDir() + "/missing/../custom config/"
	unsetConfigEnv(t, name)
	if got, err := Resolve(name, fallback); err != nil || got != fallback {
		t.Fatalf("Resolve unset = %q, %v; want %q", got, err, fallback)
	}
	t.Setenv(name, absolute)
	if got, err := Resolve(name, fallback); err != nil || got != absolute {
		t.Fatalf("Resolve absolute = %q, %v; want %q", got, err, absolute)
	}
	for _, tc := range []struct {
		name, value, wantError string
	}{
		{"empty", "", name + " must be an absolute path (got '')"},
		{"tilde", "~/config", name + " must be an absolute path (got '~/config')"},
		{"non-UTF-8", "/" + string([]byte{0xff}), name + " is not valid UTF-8"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			t.Setenv(name, tc.value)
			if _, err := Resolve(name, fallback); err == nil || err.Error() != tc.wantError {
				t.Fatalf("Resolve error = %v; want %q", err, tc.wantError)
			}
		})
	}
}

func TestDatabasePathReturnsTheLiteralSuffix(t *testing.T) {
	for _, tc := range []struct{ name, suffix string }{
		{"absolute", "/private/work/../cafleet.db"},
		{"relative", "cafleet.db"},
		{"tilde", "~/custom.db"},
		{"URI-like filename", "file:x%20y?mode=memory#test"},
		{"absolute filename named memory", "/:memory:"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			url := "sqlite:///" + tc.suffix
			if got, err := DatabasePath(url); err != nil || got != tc.suffix {
				t.Fatalf("DatabasePath(%q) = %q, %v; want %q", url, got, err, tc.suffix)
			}
		})
	}
}

func TestDatabasePathRejectsInvalidSchemeOrMissingFilename(t *testing.T) {
	for _, tc := range []struct{ url, wantError string }{
		{"postgres:///cafleet.db", "database URL must use the sqlite scheme (sqlite:///<path>); got 'postgres:///cafleet.db'"},
		{"sqlite://cafleet.db", "database URL must use the sqlite scheme (sqlite:///<path>); got 'sqlite://cafleet.db'"},
		{"sqlite:///", "database URL has no file path"},
		{"sqlite:///:memory:", "database URL has no file path"},
	} {
		t.Run(tc.url, func(t *testing.T) {
			if _, err := DatabasePath(tc.url); err == nil || err.Error() != tc.wantError {
				t.Fatalf("DatabasePath(%q) error = %v; want %q", tc.url, err, tc.wantError)
			}
		})
	}
}
