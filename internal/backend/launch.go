package backend

import (
	"errors"
	"fmt"
	"path/filepath"
	"slices"
	"strings"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/config"
)

type Agent string

const (
	Claude   Agent = "claude"
	Codex    Agent = "codex"
	OpenCode Agent = "opencode"
)

func Lookup(name string) (Agent, bool) {
	switch agent := Agent(name); agent {
	case Claude, Codex, OpenCode:
		return agent, true
	default:
		return "", false
	}
}

type LaunchPolicy struct {
	RequestedMode *string
	ResolvedMode  string
	permission    []string
}

func (agent Agent) ResolvePolicy(requested *string) (LaunchPolicy, error) {
	var choices []string
	var mode string
	switch agent {
	case Claude:
		choices, mode = []string{"default", "manual", "dontAsk", "acceptEdits", "auto", "bypassPermissions", "plan"}, "auto"
	case Codex:
		choices, mode = []string{"on-request", "never", "approve-for-me"}, "approve-for-me"
	case OpenCode:
		choices, mode = []string{"cafleet", "cafleet-ask"}, "cafleet-ask"
	default:
		return LaunchPolicy{}, fmt.Errorf("unknown coding agent %q", agent)
	}
	var original *string
	if requested != nil {
		if !slices.Contains(choices, *requested) {
			return LaunchPolicy{}, fmt.Errorf("--permission-mode for %s must be one of %s (got '%s')", agent, strings.Join(choices, ", "), *requested)
		}
		mode, original = *requested, new(*requested)
	}
	var permission []string
	switch agent {
	case Claude:
		permission = []string{"--permission-mode", mode}
	case Codex:
		if mode == "approve-for-me" {
			permission = []string{"--approve-for-me"}
		} else {
			permission = []string{"--ask-for-approval", mode, "--sandbox", "workspace-write"}
		}
	case OpenCode:
		permission = []string{"--agent", mode}
	}
	return LaunchPolicy{RequestedMode: original, ResolvedMode: mode, permission: permission}, nil
}

func (policy LaunchPolicy) PermissionArgv() []string { return slices.Clone(policy.permission) }

func (agent Agent) ValidateModel(model *string) error {
	if agent == OpenCode && model != nil {
		provider, id, separator := strings.Cut(*model, "/")
		if !separator || provider == "" || id == "" {
			return fmt.Errorf("--model for the opencode backend must be '<provider-id>/<model-id>' (got '%s').", *model)
		}
	}
	return nil
}

func (agent Agent) ValidateEffort(effort *string) error {
	if effort == nil {
		return nil
	}
	var choices []string
	switch agent {
	case Claude:
		choices = []string{"low", "medium", "high", "xhigh", "max"}
	case Codex:
		choices = []string{"minimal", "low", "medium", "high", "xhigh"}
	case OpenCode:
		return errors.New("opencode does not support reasoning effort.")
	default:
		return fmt.Errorf("unknown coding agent %q", agent)
	}
	if !slices.Contains(choices, *effort) {
		return fmt.Errorf("--effort for the %s backend must be one of %s (got '%s').", agent, strings.Join(choices, ", "), *effort)
	}
	return nil
}

const codexEffortPrefix = "--config=model_reasoning_effort="

var errSpawnPolicy = errors.New("native spawn argv does not match the registered permission policy")

func (agent Agent) policyMatches(policy LaunchPolicy) bool {
	expected, err := agent.ResolvePolicy(policy.RequestedMode)
	return err == nil && expected.ResolvedMode == policy.ResolvedMode && slices.Equal(expected.permission, policy.permission)
}

func (agent Agent) spawnPrefix(argv []string, displayName string, policy LaunchPolicy) []string {
	switch agent {
	case Codex:
		argv = append(argv, "--no-daemon")
	case OpenCode:
		argv = append(argv, "mini", "--standalone")
	}
	argv = append(argv, policy.permission...)
	if agent == Claude {
		argv = append(argv, "--prompt-suggestions", "false", "--allowedTools", "Bash(cafleet message *)", "--name", displayName)
	}
	return argv
}

func (agent Agent) LaunchArgv(executable, prompt, displayName string, model, effort *string, policy LaunchPolicy) ([]string, error) {
	if !filepath.IsAbs(executable) || !utf8.ValidString(executable) {
		return nil, fmt.Errorf("native executable must be an absolute UTF-8 path (got %s)", backendLossyUTF8([]byte(executable)))
	}
	if err := agent.ValidateModel(model); err != nil {
		return nil, err
	}
	if err := agent.ValidateEffort(effort); err != nil {
		return nil, err
	}
	if !agent.policyMatches(policy) {
		return nil, errSpawnPolicy
	}
	argv := agent.spawnPrefix([]string{executable}, displayName, policy)
	if model != nil {
		argv = append(argv, "--model", *model)
	}
	if effort != nil {
		switch agent {
		case Claude:
			argv = append(argv, "--effort", *effort)
		case Codex:
			argv = append(argv, codexEffortPrefix+*effort)
		}
	}
	if agent == OpenCode {
		argv = append(argv, "--prompt")
	}
	return append(argv, prompt), nil
}

func (agent Agent) SpawnPermissionArgv(argv []string, policy LaunchPolicy) ([]string, error) {
	if !agent.policyMatches(policy) {
		return nil, errSpawnPolicy
	}
	prefix := agent.spawnPrefix(nil, "", policy)
	if len(argv) < 1+len(prefix) {
		return nil, errSpawnPolicy
	}
	if agent == Claude {
		prefix[len(prefix)-1] = argv[len(prefix)]
	}
	if !slices.Equal(prefix, argv[1:1+len(prefix)]) || !agent.validSpawnTail(argv[1+len(prefix):]) {
		return nil, errSpawnPolicy
	}
	return policy.PermissionArgv(), nil
}

func (agent Agent) validSpawnTail(tail []string) bool {
	if len(tail) != 0 && tail[0] == "--model" {
		if len(tail) < 2 || agent.ValidateModel(&tail[1]) != nil {
			return false
		}
		tail = tail[2:]
	}
	if len(tail) != 0 {
		switch agent {
		case Claude:
			if tail[0] == "--effort" {
				if len(tail) < 2 || agent.ValidateEffort(&tail[1]) != nil {
					return false
				}
				tail = tail[2:]
			}
		case Codex:
			if effort, found := strings.CutPrefix(tail[0], codexEffortPrefix); found {
				if agent.ValidateEffort(&effort) != nil {
					return false
				}
				tail = tail[1:]
			}
		}
	}
	if len(tail) == 0 {
		return true
	}
	if agent == OpenCode {
		return len(tail) == 2 && tail[0] == "--prompt" && !strings.HasPrefix(tail[1], "-")
	}
	return len(tail) == 1 && !strings.HasPrefix(tail[0], "-")
}

func (agent Agent) configVariable() string {
	switch agent {
	case Claude:
		return "CLAUDE_CONFIG_DIR"
	case Codex:
		return "CODEX_HOME"
	case OpenCode:
		return "OPENCODE_CONFIG_DIR"
	default:
		panic("unknown coding agent " + agent)
	}
}

func (agent Agent) ForwardedConfig() (*[2]string, error) {
	if _, ok := Lookup(string(agent)); !ok {
		return nil, fmt.Errorf("unknown coding agent %q", agent)
	}
	name := agent.configVariable()
	value, err := config.Resolve(name, "")
	if err != nil || value == "" {
		return nil, err
	}
	return &[2]string{name, value}, nil
}

func backendLossyUTF8(data []byte) string {
	if utf8.Valid(data) {
		return string(data)
	}
	var text strings.Builder
	for len(data) != 0 {
		r, size := utf8.DecodeRune(data)
		if r == utf8.RuneError && size == 1 {
			// Emit one replacement character for the valid prefix of a malformed sequence.
			for size < len(data) && !utf8.FullRune(data[:size]) {
				size++
			}
			if utf8.FullRune(data[:size]) {
				size = max(1, size-1)
			}
		}
		text.WriteRune(r)
		data = data[size:]
	}
	return text.String()
}
