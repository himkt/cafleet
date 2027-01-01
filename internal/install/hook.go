package install

import (
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"unicode/utf8"
)

func installPromptHook(agent, skillsDir, executable string) error {
	return installPromptHookWith(agent, skillsDir, executable, os.CreateTemp, os.Link)
}

func installPromptHookWith(agent, skillsDir, executable string, createTemp func(string, string) (*os.File, error), publish func(string, string) error) error {
	var name string
	switch agent {
	case "claude":
		name = "settings.json"
	case "codex":
		name = "hooks.json"
	case "opencode":
		return nil
	default:
		return fmt.Errorf("unknown prompt hook backend %q", agent)
	}

	config, err := promptHookJSON(agent, executable)
	if err != nil {
		return err
	}
	fragment := assetJoin(skillsDir, "cafleet/lookup-hook.json")
	if err := os.WriteFile(fragment, config, 0o666); err != nil {
		return err
	}

	target := assetJoin(assetParent(skillsDir), name)
	return publishPromptHook(target, config, createTemp, publish)
}

func promptHookJSON(agent, executable string) ([]byte, error) {
	if !filepath.IsAbs(executable) {
		return nil, errors.New("hook executable requires an absolute path")
	}
	canonical, err := filepath.EvalSymlinks(executable)
	if err != nil {
		return nil, err
	}
	if !utf8.ValidString(canonical) || strings.ContainsAny(canonical, "\r\n") {
		return nil, errors.New("hook executable requires a single-line UTF-8 path")
	}
	quoted := hookShellWord(canonical)
	command := `[ "$CAFLEET_LOOKUP_EXE" = ` + quoted + ` ] || exit 0; exec ` + quoted + ` internal-lookup ` + agent
	encoded, err := json.Marshal(command)
	if err != nil {
		return nil, err
	}
	config := append([]byte(`{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":`), encoded...)
	return append(config, `,"timeout":2}]}]}}`+"\n"...), nil
}

func hookShellWord(value string) string {
	const punctuation = "_./:~@%+=,-"
	if strings.IndexFunc(value, func(r rune) bool {
		return !(r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9' || strings.ContainsRune(punctuation, r))
	}) == -1 {
		return value
	}
	return "'" + strings.ReplaceAll(value, "'", `'\''`) + "'"
}

func publishPromptHook(target string, config []byte, createTemp func(string, string) (*os.File, error), publish func(string, string) error) (err error) {
	temp, err := createTemp(assetParent(target), ".tmp*")
	if err != nil {
		return err
	}
	defer func() {
		if removeErr := os.Remove(temp.Name()); removeErr != nil && !errors.Is(removeErr, fs.ErrNotExist) {
			err = errors.Join(err, removeErr)
		}
	}()
	_, writeErr := temp.Write(config)
	closeErr := temp.Close()
	if writeErr != nil || closeErr != nil {
		return errors.Join(writeErr, closeErr)
	}
	if err := publish(temp.Name(), target); !errors.Is(err, fs.ErrExist) {
		return err
	}
	return nil
}
