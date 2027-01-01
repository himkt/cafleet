package config

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"unicode/utf8"

	"github.com/himkt/cafleet"
)

const sqlitePrefix = "sqlite:///"

func Home() (string, error) {
	home, ok := os.LookupEnv("HOME")
	if !ok {
		return "", errors.New("HOME is not set")
	}
	return absolutePath("HOME", home)
}

func Resolve(name, fallback string) (string, error) {
	value, ok := os.LookupEnv(name)
	if !ok {
		return fallback, nil
	}
	return absolutePath(name, value)
}

func DatabaseURL(explicit *string) (string, error) {
	if explicit != nil {
		return *explicit, nil
	}
	home, err := Home()
	if err != nil {
		return "", fmt.Errorf("%w; cannot derive the default database path", err)
	}
	return sqlitePrefix + home + "/.local/share/cafleet/cafleet_" + cafleet.Version + ".db", nil
}

func DatabasePath(url string) (string, error) {
	path, ok := strings.CutPrefix(url, sqlitePrefix)
	if !ok {
		return "", fmt.Errorf("database URL must use the sqlite scheme (%s<path>); got '%s'", sqlitePrefix, url)
	}
	if path == "" || path == ":memory:" {
		return "", errors.New("database URL has no file path")
	}
	return path, nil
}

func absolutePath(name, value string) (string, error) {
	if !utf8.ValidString(value) {
		return "", fmt.Errorf("%s is not valid UTF-8", name)
	}
	if !filepath.IsAbs(value) {
		return "", fmt.Errorf("%s must be an absolute path (got '%s')", name, value)
	}
	return value, nil
}
