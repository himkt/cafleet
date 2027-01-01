package main

import (
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"os"
	"path/filepath"
	"regexp"

	"github.com/himkt/cafleet/internal/release"
)

type registryEntry struct {
	Target    string `json:"target"`
	BottleTag string `json:"bottle_tag"`
}

var namePart = regexp.MustCompile(`^[a-z0-9]+(?:[-_][a-z0-9]+)*$`)

func verify(root, registry, version, tag string) ([]release.PackageEvidence, error) {
	raw, err := os.ReadFile(registry)
	if err != nil {
		return nil, err
	}
	var rows []registryEntry
	if err := json.Unmarshal(raw, &rows); err != nil {
		return nil, err
	}
	entries, err := os.ReadDir(root)
	if err != nil {
		return nil, err
	}
	if len(entries) != len(rows) {
		return nil, errors.New("downloaded package directories differ from the target registry")
	}
	targets := make([]release.PackageTarget, 0, len(rows))
	packages := make([]release.PackageArtifacts, 0, len(rows))
	for _, row := range rows {
		if !namePart.MatchString(row.Target) || !namePart.MatchString(row.BottleTag) || !versionPattern.MatchString(version) {
			return nil, errors.New("invalid package target, bottle tag or version")
		}
		directory := filepath.Join(root, "release-package-"+row.Target)
		info, err := os.Lstat(directory)
		if err != nil {
			return nil, err
		}
		if !info.IsDir() {
			return nil, fmt.Errorf("expected a package directory at %q", directory)
		}
		files, err := os.ReadDir(directory)
		if err != nil {
			return nil, err
		}
		if len(files) != 3 {
			return nil, fmt.Errorf("expected an executable, archive and bottle for %s", row.Target)
		}
		targets = append(targets, release.PackageTarget{Label: row.Target, BottleTag: row.BottleTag})
		packages = append(packages, release.PackageArtifacts{
			TargetLabel: row.Target, ExecutablePath: filepath.Join(directory, "cafleet"),
			ArchivePath: filepath.Join(directory, fmt.Sprintf("cafleet-v%s-%s.tar.gz", version, row.Target)),
			BottlePath:  filepath.Join(directory, fmt.Sprintf("cafleet-%s.%s.bottle.tar.gz", version, row.BottleTag)),
		})
	}
	return release.VerifyPackageSet(version, tag, targets, packages)
}

var versionPattern = regexp.MustCompile(`^(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*)){2}$`)

func main() {
	root := flag.String("root", "", "directory containing the downloaded packages")
	registry := flag.String("registry", "", "JSON target registry from package.py")
	version := flag.String("version", "", "canonical CLI version")
	tag := flag.String("tag", "", "release tag")
	flag.Parse()
	if *root == "" || *registry == "" || *version == "" || *tag == "" || flag.NArg() != 0 {
		flag.Usage()
		os.Exit(2)
	}
	evidence, err := verify(*root, *registry, *version, *tag)
	if err == nil {
		err = json.NewEncoder(os.Stdout).Encode(evidence)
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, "verify-package:", err)
		os.Exit(1)
	}
}
