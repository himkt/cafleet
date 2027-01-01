package backend

import (
	"os"
	"slices"
	"testing"
)

func TestResolvePolicyPreservesDefaultAndExplicitSelection(t *testing.T) {
	for _, tc := range []struct {
		agent        Agent
		defaultID    string
		defaultArgs  []string
		explicit     string
		explicitArgs []string
	}{
		{Claude, "auto", []string{"--permission-mode", "auto"}, "dontAsk", []string{"--permission-mode", "dontAsk"}},
		{Codex, "approve-for-me", []string{"--approve-for-me"}, "on-request", []string{"--ask-for-approval", "on-request", "--sandbox", "workspace-write"}},
		{OpenCode, "cafleet-ask", []string{"--agent", "cafleet-ask"}, "cafleet", []string{"--agent", "cafleet"}},
	} {
		t.Run(string(tc.agent), func(t *testing.T) {
			if selected, ok := Lookup(string(tc.agent)); !ok || selected != tc.agent {
				t.Fatalf("lookup %q = %q, %t; want the registered agent", tc.agent, selected, ok)
			}
			got, err := tc.agent.ResolvePolicy(nil)
			if err != nil || got.RequestedMode != nil || got.ResolvedMode != tc.defaultID || !slices.Equal(got.PermissionArgv(), tc.defaultArgs) {
				t.Fatalf("omitted policy = %+v, %v; want %q and args %v", got, err, tc.defaultID, tc.defaultArgs)
			}
			chosen, err := tc.agent.ResolvePolicy(&tc.defaultID)
			if err != nil || chosen.RequestedMode == nil || *chosen.RequestedMode != tc.defaultID ||
				chosen.ResolvedMode != got.ResolvedMode || !slices.Equal(chosen.PermissionArgv(), tc.defaultArgs) {
				t.Fatalf("explicit default = %+v, %v; want explicit %q with the default args", chosen, err, tc.defaultID)
			}
			chosen, err = tc.agent.ResolvePolicy(&tc.explicit)
			if err != nil || chosen.RequestedMode == nil || *chosen.RequestedMode != tc.explicit ||
				chosen.ResolvedMode != tc.explicit || !slices.Equal(chosen.PermissionArgv(), tc.explicitArgs) {
				t.Fatalf("selected policy = %+v, %v; want %q and args %v", chosen, err, tc.explicit, tc.explicitArgs)
			}
		})
	}
	if selected, ok := Lookup("Codex"); ok {
		t.Fatalf("mixed-case backend resolved to %q; want a registry miss", selected)
	}
	for _, tc := range []struct {
		agent      Agent
		mode, want string
	}{
		{Claude, "dontask", "--permission-mode for claude must be one of default, manual, dontAsk, acceptEdits, auto, bypassPermissions, plan (got 'dontask')"},
		{Codex, "auto", "--permission-mode for codex must be one of on-request, never, approve-for-me (got 'auto')"},
		{OpenCode, "", "--permission-mode for opencode must be one of cafleet, cafleet-ask (got '')"},
	} {
		_, err := tc.agent.ResolvePolicy(&tc.mode)
		backendLaunchCheckError(t, err, tc.want)
	}
}

func TestBackendLaunchValidatesModelAndEffortByAgent(t *testing.T) {
	for _, model := range []string{"model", "/model", "provider/"} {
		backendLaunchCheckError(t, OpenCode.ValidateModel(&model),
			"--model for the opencode backend must be '<provider-id>/<model-id>' (got '"+model+"').")
	}
	for _, tc := range []struct {
		agent Agent
		model string
	}{
		{OpenCode, "vendor/model/variant"}, {Claude, "model with spaces"}, {Codex, "model"},
	} {
		if err := tc.agent.ValidateModel(&tc.model); err != nil {
			t.Fatalf("%s rejected model %q: %v", tc.agent, tc.model, err)
		}
	}
	for _, tc := range []struct {
		agent        Agent
		effort, want string
	}{
		{Claude, "max", ""},
		{Claude, "minimal", "--effort for the claude backend must be one of low, medium, high, xhigh, max (got 'minimal')."},
		{Codex, "minimal", ""},
		{Codex, "max", "--effort for the codex backend must be one of minimal, low, medium, high, xhigh (got 'max')."},
		{OpenCode, "high", "opencode does not support reasoning effort."},
	} {
		backendLaunchCheckError(t, tc.agent.ValidateEffort(&tc.effort), tc.want)
	}
	if err := OpenCode.ValidateEffort(nil); err != nil {
		t.Fatalf("omitted OpenCode effort: %v", err)
	}
}

func TestBackendLaunchPreservesLiteralArgvAndFlagOrder(t *testing.T) {
	const program = "/private/selected tools/../bin/native executable"
	const prompt = "--model 'not parsed by CAFleet'\n$body * | {member_id}"
	const display = "7 - Worker 'name'"
	model, maximum, minimum, explicit := "provider/model with spaces", "max", "minimal", "never"
	for _, tc := range []struct {
		agent               Agent
		mode, model, effort *string
		args                []string
	}{
		{Claude, nil, &model, &maximum, []string{program, "--permission-mode", "auto", "--prompt-suggestions", "false",
			"--allowedTools", "Bash(cafleet message *)", "--name", display, "--model", model, "--effort", maximum, prompt}},
		{Codex, nil, nil, nil, []string{program, "--no-daemon", "--approve-for-me", prompt}},
		{Codex, &explicit, &model, &minimum, []string{program, "--no-daemon", "--ask-for-approval", "never", "--sandbox",
			"workspace-write", "--model", model, "--config=model_reasoning_effort=minimal", prompt}},
		{OpenCode, nil, &model, nil, []string{program, "mini", "--standalone", "--agent", "cafleet-ask", "--model", model, "--prompt", prompt}},
	} {
		policy := backendLaunchPolicy(t, tc.agent, tc.mode)
		got, err := tc.agent.LaunchArgv(program, prompt, display, tc.model, tc.effort, policy)
		if err != nil || !slices.Equal(got, tc.args) {
			t.Fatalf("%s argv = %q, %v; want %q", tc.agent, got, err, tc.args)
		}
	}
	for _, tc := range []struct{ path, displayed string }{
		{"bin/tool", "bin/tool"},
		{"/tmp/" + string([]byte{0xff}), "/tmp/�"},
	} {
		_, err := Codex.LaunchArgv(tc.path, prompt, display, nil, nil, backendLaunchPolicy(t, Codex, nil))
		backendLaunchCheckError(t, err, "native executable must be an absolute UTF-8 path (got "+tc.displayed+")")
	}
}

func TestSpawnPermissionArgvVerifiesRecordedCommandGrammar(t *testing.T) {
	mode, model, effort := "on-request", "model with spaces", "minimal"
	policy := backendLaunchPolicy(t, Codex, &mode)
	argv, err := Codex.LaunchArgv("/tmp/private/codex", "work on the fixture", "worker", &model, &effort, policy)
	if err != nil {
		t.Fatal(err)
	}
	want := []string{"--ask-for-approval", "on-request", "--sandbox", "workspace-write"}
	for _, candidate := range [][]string{argv, argv[:len(argv)-1]} {
		got, err := Codex.SpawnPermissionArgv(candidate, policy)
		if err != nil || !slices.Equal(got, want) {
			t.Fatalf("descriptor argv %q yields %q, %v; want %q", candidate, got, err, want)
		}
	}
	for _, tc := range []struct {
		name   string
		change func([]string) []string
	}{
		{"changed native prefix", func(args []string) []string { args[1] = "--other"; return args }},
		{"changed approval mode", func(args []string) []string { args[3] = "never"; return args }},
		{"changed sandbox", func(args []string) []string { args[5] = "danger-full-access"; return args }},
		{"invalid reasoning effort", func(args []string) []string { args[len(args)-2] = "--config=model_reasoning_effort=max"; return args }},
		{"trailing option instead of prompt", func(args []string) []string { args[len(args)-1] = "--help"; return args }},
		{"argument after prompt", func(args []string) []string { return append(args, "other") }},
	} {
		t.Run(tc.name, func(t *testing.T) {
			_, err := Codex.SpawnPermissionArgv(tc.change(slices.Clone(argv)), policy)
			backendLaunchCheckError(t, err, "native spawn argv does not match the registered permission policy")
		})
	}
}

func TestBackendLaunchForwardsOnlySelectedConfigOverride(t *testing.T) {
	overrides := []struct {
		agent Agent
		name  string
	}{
		{Claude, "CLAUDE_CONFIG_DIR"}, {Codex, "CODEX_HOME"}, {OpenCode, "OPENCODE_CONFIG_DIR"},
	}
	for _, tc := range overrides {
		t.Run(string(tc.agent), func(t *testing.T) {
			for _, other := range overrides {
				t.Setenv(other.name, "ignored relative value")
			}
			if err := os.Unsetenv(tc.name); err != nil {
				t.Fatal(err)
			}
			if got, err := tc.agent.ForwardedConfig(); err != nil || got != nil {
				t.Fatalf("unset override = %v, %v; want nil, nil", got, err)
			}
			path := t.TempDir() + "/missing/../cfg with spaces/"
			t.Setenv(tc.name, path)
			if got, err := tc.agent.ForwardedConfig(); err != nil || got == nil || *got != [2]string{tc.name, path} {
				t.Fatalf("override = %v, %v; want exact %s=%q", got, err, tc.name, path)
			}
			t.Setenv(tc.name, "relative")
			_, err := tc.agent.ForwardedConfig()
			backendLaunchCheckError(t, err, tc.name+" must be an absolute path (got 'relative')")
			t.Setenv(tc.name, "/"+string([]byte{0xff}))
			_, err = tc.agent.ForwardedConfig()
			backendLaunchCheckError(t, err, tc.name+" is not valid UTF-8")
		})
	}
}

func backendLaunchPolicy(t *testing.T, agent Agent, mode *string) LaunchPolicy {
	t.Helper()
	policy, err := agent.ResolvePolicy(mode)
	if err != nil {
		t.Fatal(err)
	}
	return policy
}

func backendLaunchCheckError(t *testing.T, err error, want string) {
	t.Helper()
	if want == "" && err == nil {
		return
	}
	if err == nil || err.Error() != want {
		t.Fatalf("error = %v; want %q", err, want)
	}
}
