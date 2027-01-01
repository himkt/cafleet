package lookup

import (
	"encoding/json"
	jsonv2 "encoding/json/v2"
	"io"
	"net"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/himkt/cafleet/internal/backend"
)

const (
	hookInputLimit    = 65_536
	hookResponseLimit = 256 * 1024
	hookReadBudget    = 1600 * time.Millisecond
	hookEvent         = "UserPromptSubmit"
)

func Hook(name string, stdin io.Reader) json.RawMessage {
	agent, ok := backend.Lookup(name)
	directory := os.Getenv("CAFLEET_LOOKUP_DIR")
	if !ok || !filepath.IsAbs(directory) {
		return json.RawMessage(`{}`)
	}
	prompt, ok := readHookPrompt(agent, stdin)
	if !ok {
		return json.RawMessage(`{}`)
	}
	context, ok := hookContext(socketPath(directory, name, prompt))
	if !ok {
		return json.RawMessage(`{}`)
	}
	if agent == backend.OpenCode {
		result, err := jsonv2.Marshal(struct {
			Context string `json:"context"`
		}{context})
		if err != nil {
			return json.RawMessage(`{}`)
		}
		return result
	}
	type hookOutput struct {
		Event             string `json:"hookEventName"`
		AdditionalContext string `json:"additionalContext"`
	}
	result, err := jsonv2.Marshal(struct {
		Output hookOutput `json:"hookSpecificOutput"`
	}{hookOutput{Event: hookEvent, AdditionalContext: context}})
	if err != nil {
		return json.RawMessage(`{}`)
	}
	return result
}

func readHookPrompt(agent backend.Agent, stdin io.Reader) (string, bool) {
	data, err := io.ReadAll(io.LimitReader(stdin, hookInputLimit+1))
	var request map[string]json.RawMessage
	if err != nil || len(data) > hookInputLimit || jsonv2.Unmarshal(data, &request) != nil {
		return "", false
	}
	field := func(key string) string {
		var value string
		if err := jsonv2.Unmarshal(request[key], &value); err != nil {
			return ""
		}
		return value
	}
	turnKey := "turn_id"
	if agent == backend.Claude {
		turnKey = "prompt_id"
	}
	prompt := field("prompt")
	return prompt, field(turnKey) != "" && field("session_id") != "" && (agent == backend.OpenCode || field("hook_event_name") == hookEvent) &&
		len(prompt) <= 256 && strings.HasPrefix(prompt, "[cafleet #") && strings.HasSuffix(prompt, " | fetch")
}

func hookContext(path string) (string, bool) {
	deadline := time.Now().Add(hookReadBudget)
	dialer := net.Dialer{Deadline: deadline}
	connection, err := dialer.Dial("unix", path)
	if err != nil {
		return "", false
	}
	defer connection.Close()
	peer := connection.(*net.UnixConn)
	if err := peer.SetReadDeadline(deadline); err != nil {
		return "", false
	}
	raw, err := peer.SyscallConn()
	if err != nil {
		return "", false
	}
	var pid int
	var peerErr error
	if err := raw.Control(func(fd uintptr) { pid, peerErr = peerPID(int(fd)) }); err != nil || peerErr != nil {
		return "", false
	}
	server := matchingProcess(pid)
	self := liveLookupProcess(os.Getpid())
	if server == nil || self == nil || !isDescendant(self, server.Identity) {
		return "", false
	}
	data, err := io.ReadAll(io.LimitReader(peer, hookResponseLimit+1))
	if err != nil || len(data) > hookResponseLimit {
		return "", false
	}
	var context *string
	if err := jsonv2.Unmarshal(data, &context); err != nil || context == nil {
		return "", false
	}
	return *context, true
}
