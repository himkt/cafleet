package backend

import (
	"fmt"
	"strings"
)

type LaunchIdentity struct {
	NativeVersion *string
	Warning       *string
}

func NativeLaunchIdentity(agent Agent, version string, probeErr error) LaunchIdentity {
	if probeErr != nil {
		warning := fmt.Sprintf("Warning: native version unavailable for %s: %s.", agent, probeErr)
		return LaunchIdentity{Warning: &warning}
	}
	return LaunchIdentity{NativeVersion: &version}
}

func (agent Agent) SupportsAutomaticLookup(version *string) bool {
	if version == nil {
		return false
	}
	switch agent {
	case Claude:
		return *version == "2.1.350"
	case Codex:
		return *version == "0.178.0"
	case OpenCode:
		return *version == "2.5.1"
	default:
		return false
	}
}

func (agent Agent) SharedServerLabel(argv []string) (string, bool) {
	if agent != Codex {
		return "", false
	}
	programSeen := false
	for _, token := range argv {
		if programSeen && token == "app-server" {
			return "codex app-server", true
		}
		if token[strings.LastIndexByte(token, '/')+1:] == string(agent) {
			programSeen = true
		}
	}
	return "", false
}
