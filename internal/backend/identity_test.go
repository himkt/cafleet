package backend

import (
	"errors"
	"testing"
)

func TestNativeLaunchIdentityProjectsVersionOrWarning(t *testing.T) {
	for _, agent := range []Agent{Claude, Codex, OpenCode} {
		t.Run(string(agent), func(t *testing.T) {
			const version = "0.178.0-rc.2+native.3"
			got := NativeLaunchIdentity(agent, version, nil)
			if got.NativeVersion == nil || *got.NativeVersion != version || got.Warning != nil {
				t.Fatalf("successful probe = %+v; want original version %q without a warning", got, version)
			}
			const cause = "probe failed: exit status 7\nread-only detail"
			got = NativeLaunchIdentity(agent, version, errors.New(cause))
			want := "Warning: native version unavailable for " + string(agent) + ": " + cause + "."
			if got.NativeVersion != nil || got.Warning == nil || *got.Warning != want {
				t.Fatalf("failed probe = %+v; want absent version and warning %q", got, want)
			}
		})
	}
}

func TestSupportsAutomaticLookupRequiresExactBackendVersion(t *testing.T) {
	for _, tc := range []struct {
		agent                  Agent
		accepted, older, newer string
	}{
		{Claude, "2.1.350", "2.1.349", "2.1.351"},
		{Codex, "0.178.0", "0.177.3", "0.178.1"},
		{OpenCode, "2.5.1", "2.5.0", "2.5.2"},
	} {
		t.Run(string(tc.agent), func(t *testing.T) {
			if !tc.agent.SupportsAutomaticLookup(&tc.accepted) {
				t.Fatalf("lookup refused allowlisted version %s", tc.accepted)
			}
			if tc.agent.SupportsAutomaticLookup(nil) {
				t.Fatal("lookup accepted an unavailable native version")
			}
			for _, version := range []string{"", tc.older, tc.newer, "v" + tc.accepted, tc.accepted + "-rc.1", tc.accepted + "+local"} {
				if tc.agent.SupportsAutomaticLookup(&version) {
					t.Errorf("lookup accepted unlisted version %q", version)
				}
			}
		})
	}
	codexVersion := "0.178.0"
	if Claude.SupportsAutomaticLookup(&codexVersion) || OpenCode.SupportsAutomaticLookup(&codexVersion) || Agent("unknown").SupportsAutomaticLookup(&codexVersion) {
		t.Fatal("lookup allowed the Codex version for a different or unknown agent")
	}
}

func TestSharedServerSignatureRequiresProgramBasenameBeforeExactSubcommand(t *testing.T) {
	for _, tc := range []struct {
		name string
		argv []string
		want bool
	}{
		{"direct", []string{"codex", "app-server"}, true},
		{"wrapper and flag", []string{"node", "/opt/native tools/codex", "--quiet", "app-server", "--list"}, true},
		{"reversed", []string{"app-server", "codex"}, false},
		{"program directory only", []string{"/opt/codex/bin/node", "app-server"}, false},
		{"program token has a suffix", []string{"codex-sandbox", "app-server"}, false},
		{"program token has a prefix", []string{"xcodex", "app-server"}, false},
		{"program token has no final component", []string{"/opt/codex/", "app-server"}, false},
		{"subcommand token has a suffix", []string{"codex", "app-server-other"}, false},
		{"collapsed argv", []string{"codex app-server"}, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			label, ok := Codex.SharedServerLabel(tc.argv)
			if ok != tc.want || (ok && label != "codex app-server") || (!ok && label != "") {
				t.Fatalf("shared server in %q = %q, %t; want match %t", tc.argv, label, ok, tc.want)
			}
			for _, agent := range []Agent{Claude, OpenCode} {
				if label, ok := agent.SharedServerLabel(tc.argv); ok || label != "" {
					t.Errorf("%s matched a Codex signature: %q, %t", agent, label, ok)
				}
			}
		})
	}
}
