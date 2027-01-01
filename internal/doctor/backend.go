package doctor

import (
	"errors"
	"fmt"
	"io/fs"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"syscall"
	"unicode"
	"unicode/utf8"

	"github.com/himkt/cafleet"
	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/install"
)

func BackendChecks() []Check {
	agents := install.Agents()
	home, homeErr := config.Home()
	path := os.Getenv("PATH")
	rows := make([][]Check, len(agents))
	var probes sync.WaitGroup
	for i, agent := range agents {
		probes.Go(func() {
			rows[i] = checkBackend(agent, home, homeErr, backendExecutable(path, agent))
		})
	}
	probes.Wait()
	return slices.Concat(rows...)
}

func backendExecutable(path, agent string) string {
	for _, dir := range filepath.SplitList(path) {
		if !filepath.IsAbs(dir) {
			continue
		}
		candidate := backendPath(dir, agent)
		if info, err := os.Stat(candidate); err == nil && executableFile(info) {
			return candidate
		}
	}
	return ""
}

func executableFile(info fs.FileInfo) bool {
	return info.Mode().IsRegular() && info.Mode().Perm()&0o111 != 0
}

func backendPath(dir, file string) string {
	// Keep path components such as .. intact for the filesystem to resolve after symlinks.
	if strings.HasSuffix(dir, "/") {
		return dir + file
	}
	return dir + "/" + file
}

func checkBackend(agent, home string, configErr error, executable string) []Check {
	var paths install.Paths
	if configErr == nil {
		paths, configErr = install.AgentPaths(home, agent)
	}
	configuration := Check{Name: agent + ".configuration", Status: "ok"}
	if configErr != nil {
		configuration.Status, configuration.Detail = "error", configErr.Error()
	} else {
		dir := paths.SkillsDir
		if paths.Extension != nil {
			dir = paths.Extension.Dir
		}
		parent, _ := filepath.Split(dir)
		configuration.Detail = strings.TrimSuffix(parent, "/")
		if parent == "/" {
			configuration.Detail = parent
		}
	}
	available := Check{Name: agent + ".executable", Status: "ok", Detail: agent + " is on PATH"}
	if executable == "" {
		available.Status, available.Detail = "info", agent+" is optional and absent from PATH"
	}
	rows := []Check{configuration, available, backendVersionCheck(agent, executable)}
	unavailable := ""
	switch {
	case configErr != nil:
		unavailable = "unavailable: configuration failed: " + configErr.Error()
	case executable == "":
		unavailable = "unavailable: executable is absent"
	}
	if unavailable != "" {
		if agent == "opencode" {
			for _, name := range []string{"opencode.preset.cafleet", "opencode.preset", "opencode.extension"} {
				rows = append(rows, Check{Name: name, Status: "info", Detail: unavailable})
			}
		}
		return append(rows, Check{Name: agent + ".skills", Status: "info", Detail: unavailable})
	}
	if agent == "opencode" {
		for _, preset := range paths.Presets {
			name := "opencode.preset"
			mode := strings.TrimSuffix(filepath.Base(preset.Source), ".md")
			if mode != "cafleet-ask" {
				name += "." + mode
			}
			if _, err := os.ReadFile(preset.Target); err != nil {
				rows = append(rows, backendFixable(name, "error", preset.Target+": "+backendIOError(err)))
			} else {
				rows = append(rows, Check{Name: name, Status: "ok", Detail: preset.Target})
			}
		}
		rows = append(rows, backendExtensionCheck(*paths.Extension))
	}
	return append(rows, backendSkillsCheck(agent+".skills", paths.SkillsDir))
}

func backendFixable(name, status, detail string) Check {
	agent, _, _ := strings.Cut(name, ".")
	return Check{Name: name, Status: status, Detail: detail + "; run 'cafleet setup --coding-agent " + agent + "'"}
}

func backendSkillsCheck(name, dir string) Check {
	keys := slices.Sorted(maps.Keys(cafleet.Skills))
	installed := false
	for _, key := range keys {
		if _, err := os.Lstat(backendPath(dir, key)); !errors.Is(err, fs.ErrNotExist) {
			installed = true
			break
		}
	}
	if !installed {
		return backendFixable(name, "warn", "skills not installed at "+dir)
	}
	for _, key := range keys {
		if err := checkBackendAsset(backendPath(dir, key), cafleet.Skills[key]); err != nil {
			return backendFixable(name, "error", err.Error())
		}
	}
	return Check{Name: name, Status: "ok", Detail: dir}
}

func backendExtensionCheck(paths install.ExtensionPaths) Check {
	const name = "opencode.extension"
	var installed []string
	for _, key := range slices.Sorted(maps.Keys(cafleet.Extensions)) {
		relative, ok := strings.CutPrefix(key, paths.Prefix)
		if !ok {
			continue
		}
		target := backendPath(paths.Dir, relative)
		if err := checkBackendAsset(target, cafleet.Extensions[key]); err != nil {
			return backendFixable(name, "error", err.Error())
		}
		installed = append(installed, target)
	}
	record := backendPath(paths.Dir, paths.Record)
	if err := checkBackendRecord(record); err != nil {
		return backendFixable(name, "error", record+": "+err.Error())
	}
	return Check{Name: name, Status: "ok", Detail: strings.Join(installed, ", ")}
}

func checkBackendAsset(path, expected string) error {
	data, err := os.ReadFile(path)
	if err != nil {
		return fmt.Errorf("%s: %s", path, backendIOError(err))
	}
	if string(data) != expected {
		return fmt.Errorf("%s: differs from the embedded copy", path)
	}
	return nil
}

func checkBackendRecord(path string) error {
	data, err := os.ReadFile(path)
	if err != nil {
		return errors.New(backendIOError(err))
	}
	if !utf8.Valid(data) {
		return errors.New("stream did not contain valid UTF-8")
	}
	target := strings.TrimSpace(string(data))
	if target == "" {
		return errors.New("the record is empty")
	}
	info, err := os.Stat(target)
	if err != nil {
		return fmt.Errorf("%s: %s", target, backendIOError(err))
	}
	if !executableFile(info) {
		return fmt.Errorf("%s is not an executable file", target)
	}
	return nil
}

func backendIOError(err error) string {
	var errno syscall.Errno
	if !errors.As(err, &errno) {
		return err.Error()
	}
	text := errno.Error()
	first, size := utf8.DecodeRuneInString(text)
	return fmt.Sprintf("%c%s (os error %d)", unicode.ToUpper(first), text[size:], errno)
}
