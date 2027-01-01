package install

import (
	"errors"
	"fmt"
	"io"
	"io/fs"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"unicode"
	"unicode/utf8"

	"github.com/himkt/cafleet"
	"github.com/himkt/cafleet/internal/config"
)

type Paths struct {
	SkillsDir string
	Presets   []PresetPath
	Extension *ExtensionPaths
}

type PresetPath struct{ Source, Target string }

type ExtensionPaths struct{ Prefix, Dir, Record string }

var backendOrder = [...]string{"claude", "codex", "opencode"}

func Agents() []string {
	return slices.Clone(backendOrder[:])
}

func AgentPaths(home, agent string) (Paths, error) {
	opencodeHome := assetJoin(home, ".config/opencode")
	var variable, fallback string
	switch agent {
	case "claude":
		variable, fallback = "CLAUDE_CONFIG_DIR", assetJoin(home, ".claude")
	case "codex":
		variable, fallback = "CODEX_HOME", assetJoin(home, ".codex")
	case "opencode":
		variable, fallback = "OPENCODE_CONFIG_DIR", opencodeHome
	default:
		return Paths{}, fmt.Errorf("unknown coding agent %q", agent)
	}
	base, err := config.Resolve(variable, fallback)
	if err != nil {
		return Paths{}, err
	}
	paths := Paths{SkillsDir: assetJoin(base, "skills")}
	switch agent {
	case "codex":
		paths.Presets = []PresetPath{{"codex/cafleet.rules", assetJoin(base, "rules/cafleet.rules")}}
	case "opencode":
		paths.SkillsDir = assetJoin(opencodeHome, "skills")
		for _, policy := range [...]string{"cafleet", "cafleet-ask"} {
			name := policy + ".md"
			paths.Presets = append(paths.Presets, PresetPath{"opencode/" + name, assetJoin(base, "agents/"+name)})
		}
		paths.Extension = &ExtensionPaths{"opencode/", assetJoin(base, "plugins"), "cafleet.executable"}
	}
	return paths, nil
}

func Selected(home, executable string, agents []string, out io.Writer) error {
	for _, agent := range agents {
		if !slices.Contains(backendOrder[:], agent) {
			return fmt.Errorf("unknown coding agent %q", agent)
		}
	}
	write := func(path string, data []byte) error { return os.WriteFile(path, data, 0o666) }
	for _, agent := range backendOrder {
		if len(agents) != 0 && !slices.Contains(agents, agent) {
			continue
		}
		paths, err := AgentPaths(home, agent)
		if err != nil {
			return err
		}
		if err := installAgentWith(agent, paths, executable, out, write, removeAssetTarget); err != nil {
			return err
		}
		if err := installPromptHook(agent, paths.SkillsDir, executable); err != nil {
			return fmt.Errorf("failed to install %s prompt hook: %w", agent, displayAssetError(err))
		}
	}
	return nil
}

type assetOperations struct {
	write  func(string, []byte) error
	remove func(string) error
}

func (ops assetOperations) replace(path string, data []byte) error {
	if err := makeAssetDirs(assetParent(path)); err != nil {
		return err
	}
	if err := ops.remove(path); err != nil {
		return err
	}
	return ops.write(path, data)
}

func installAgentWith(agent string, paths Paths, executable string, out io.Writer, write func(string, []byte) error, remove func(string) error) error {
	ops := assetOperations{write: write, remove: remove}
	roots, err := ops.installSkills(paths.SkillsDir)
	if err != nil {
		return assetFailure("skills", paths.SkillsDir, err)
	}
	if err := reportAsset(out, agent, strings.Join(roots, ", "), paths.SkillsDir); err != nil {
		return err
	}
	for _, preset := range paths.Presets {
		data, ok := cafleet.Presets[preset.Source]
		if !ok {
			return fmt.Errorf("embedded preset %q is missing", preset.Source)
		}
		if err := ops.replace(preset.Target, []byte(data)); err != nil {
			return assetFailure("preset", preset.Target, err)
		}
		if err := reportAsset(out, agent, "preset", preset.Target); err != nil {
			return err
		}
	}
	if paths.Extension == nil {
		return nil
	}
	installed, err := ops.installExtension(*paths.Extension, executable)
	if err != nil {
		return err
	}
	for _, target := range installed {
		if err := reportAsset(out, agent, "extension", target); err != nil {
			return err
		}
	}
	return nil
}

func (ops assetOperations) installSkills(dir string) ([]string, error) {
	keys := slices.Sorted(maps.Keys(cafleet.Skills))
	var roots []string
	for _, key := range keys {
		if root, ok := strings.CutSuffix(key, "/SKILL.md"); ok && !strings.Contains(root, "/") {
			roots = append(roots, root)
		}
	}
	if len(roots) == 0 {
		return nil, errors.New("embedded skills have no top-level manifests")
	}
	for _, root := range roots {
		if err := ops.remove(assetJoin(dir, root)); err != nil {
			return nil, err
		}
		for _, key := range keys {
			if !strings.HasPrefix(key, root+"/") {
				continue
			}
			target := assetJoin(dir, key)
			if err := makeAssetDirs(assetParent(target)); err != nil {
				return nil, err
			}
			if err := ops.write(target, []byte(cafleet.Skills[key])); err != nil {
				return nil, err
			}
		}
	}
	return roots, nil
}

func (ops assetOperations) installExtension(paths ExtensionPaths, executable string) ([]string, error) {
	var installed []string
	for _, key := range slices.Sorted(maps.Keys(cafleet.Extensions)) {
		relative, found := strings.CutPrefix(key, paths.Prefix)
		if !found {
			continue
		}
		target := assetJoin(paths.Dir, relative)
		if err := ops.replace(target, []byte(cafleet.Extensions[key])); err != nil {
			return nil, assetFailure("extension", target, err)
		}
		installed = append(installed, target)
	}
	if len(installed) == 0 {
		return nil, fmt.Errorf("embedded extension %q has no files", paths.Prefix)
	}
	record := assetJoin(paths.Dir, paths.Record)
	if err := ops.writeExecutableRecord(record, executable); err != nil {
		return nil, assetFailure("extension", record, err)
	}
	return installed, nil
}

func (ops assetOperations) writeExecutableRecord(record, executable string) error {
	if !utf8.ValidString(executable) {
		return errors.New("the running cafleet path is not valid UTF-8")
	}
	if strings.ContainsAny(executable, "\r\n") || strings.TrimFunc(executable, executableRecordSpace) != executable {
		return errors.New("the running cafleet path cannot round-trip as a single-line executable record")
	}
	if err := ops.remove(record); err != nil {
		return err
	}
	return ops.write(record, []byte(executable+"\n"))
}

func executableRecordSpace(r rune) bool { return unicode.IsSpace(r) || r == '\ufeff' }

func reportAsset(out io.Writer, agent, kind, target string) error {
	line := fmt.Sprintf("%s: installed %s (v%s) -> %s\n", agent, kind, cafleet.Version, target)
	n, err := io.WriteString(out, line)
	if err == nil && n != len(line) {
		err = io.ErrShortWrite
	}
	if err == nil || errors.Is(err, syscall.EPIPE) {
		return nil
	}
	return fmt.Errorf("failed to write output: %w", displayAssetError(err))
}

func assetFailure(kind, target string, err error) error {
	return fmt.Errorf("failed to install %s into %s: %w", kind, target, displayAssetError(err))
}

func displayAssetError(err error) error {
	var errno syscall.Errno
	if !errors.As(err, &errno) {
		return err
	}
	message := errno.Error()
	first, size := utf8.DecodeRuneInString(message)
	return fmt.Errorf("%c%s (os error %d)", unicode.ToUpper(first), message[size:], errno)
}

func removeAssetTarget(path string) error {
	info, err := os.Lstat(path)
	if errors.Is(err, fs.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	if info.IsDir() {
		return os.RemoveAll(path)
	}
	return os.Remove(path)
}

// Creating the leaf first preserves the filesystem error reported by Rust.
func makeAssetDirs(path string) error {
	if path == "" {
		return nil
	}
	err := os.Mkdir(path, 0o777)
	if errors.Is(err, fs.ErrNotExist) {
		if err := makeAssetDirs(assetParent(path)); err != nil {
			return err
		}
		err = os.Mkdir(path, 0o777)
	}
	if err != nil {
		if info, statErr := os.Stat(path); statErr == nil && info.IsDir() {
			return nil
		}
	}
	return err
}

func assetJoin(base, key string) string {
	// Preserve the filesystem meaning of '..' after a symlink in a config path.
	if strings.HasSuffix(base, "/") {
		return base + key
	}
	return base + "/" + key
}

func assetParent(path string) string {
	parent, _ := filepath.Split(strings.TrimRight(path, "/"))
	if trimmed := strings.TrimRight(parent, "/"); trimmed != "" {
		return trimmed
	}
	return parent
}
