package backend

import (
	"bytes"
	"slices"
	"strings"
	"testing"
)

func TestComposerPlanUsesMeasuredLimitsForEachOperation(t *testing.T) {
	for _, tc := range []struct {
		agent                      Agent
		rows, columns              uint16
		framing                    LiteralFraming
		promptScalars, execScalars int
	}{
		{Claude, 9, 80, "plain", 456, 454},
		{Codex, 5, 40, "bracketed_paste", 512, 499},
		{OpenCode, 4, 40, "plain", 380, 378},
	} {
		t.Run(string(tc.agent), func(t *testing.T) {
			if rows, columns := tc.agent.ComposerMinimum(); rows != tc.rows || columns != tc.columns {
				t.Fatalf("composer minimum = %dx%d; want %dx%d", rows, columns, tc.rows, tc.columns)
			}
			for _, operation := range []struct {
				name    ComposerOperation
				scalars int
			}{{"prompt", tc.promptScalars}, {"exec", tc.execScalars}} {
				plan := tc.agent.ComposerPlan(operation.name)
				exact := strings.Repeat("é", operation.scalars)
				if plan.LiteralFraming() != tc.framing || !bytes.Equal(plan.Submit(), []byte{'\r'}) ||
					!plan.PlainLiteralAllowed(exact) || plan.PlainLiteralAllowed(exact+"é") {
					t.Fatalf("%s plan framing=%q submit=%q; want %q, CR, and a limit of %d fixture scalars", operation.name, plan.LiteralFraming(), plan.Submit(), tc.framing, operation.scalars)
				}
			}
		})
	}
	for _, tc := range []struct {
		agent         Agent
		literal, want string
	}{
		{Claude, strings.Repeat("é", 455), "the input is 457 characters, above the claude plain-input limit of 456 characters, and the claude profile has no bracketed-paste delivery"},
		{Codex, strings.Repeat("é", 500), "the input is 1002 bytes, above the codex plain-input limit of 1000 bytes, and the native CLI has not enabled bracketed paste"},
	} {
		if got := tc.agent.ComposerPlan("exec").PlainLimitRefusal(tc.literal); got != tc.want {
			t.Fatalf("%s plain refusal = %q; want %q", tc.agent, got, tc.want)
		}
	}
}

func TestComposerStagesPreserveLiteralAndSeparateTheSubmitByte(t *testing.T) {
	const literal = " x='two'; 日本語\t\r\n$body | * "
	for _, tc := range []struct {
		agent     Agent
		operation ComposerOperation
		framing   LiteralFraming
		want      string
	}{
		{Claude, "prompt", "plain", literal},
		{Claude, "exec", "plain", "! " + literal},
		{Codex, "prompt", "bracketed_paste", "\x1b[200~" + literal + "\x1b[201~"},
		{Codex, "exec", "bracketed_paste", "! \x1b[200~" + literal + "\x1b[201~"},
		{Codex, "exec", "plain", "! " + literal},
		{OpenCode, "exec", "plain", "! " + literal},
	} {
		plan := tc.agent.ComposerPlan(tc.operation)
		got, err := plan.Stages(literal, tc.framing)
		if err != nil || string(got[0]) != tc.want || !bytes.Equal(got[1], []byte{'\r'}) {
			t.Fatalf("%s %s %s stages = %q, %v; want %q then CR", tc.agent, tc.operation, tc.framing, got, err, tc.want)
		}
	}

	for _, agent := range []Agent{Claude, OpenCode} {
		if _, err := agent.ComposerPlan("exec").LiteralStage(literal, "bracketed_paste"); err == nil || err.Error() != "native composer plan requires plain literal framing" {
			t.Fatalf("%s paste framing refusal = %v", agent, err)
		}
	}
}

func TestComposerPayloadCapReservesOperationMarkersAndSubmit(t *testing.T) {
	plan := Codex.ComposerPlan("exec")
	if got := plan.MaxLiteralBytes("bracketed_paste"); got != 65521 {
		t.Fatalf("maximum pasted exec literal = %d; want 65521", got)
	}
	if got := plan.MaxLiteralBytes("plain"); got != 65533 {
		t.Fatalf("maximum plain exec literal = %d; want 65533", got)
	}
	const prefix = " private 日本語\t\r\n"
	literal := prefix + strings.Repeat("x", 65521-len(prefix))
	got, err := plan.Stages(literal, "bracketed_paste")
	if err != nil || string(got[0]) != "! \x1b[200~"+literal+"\x1b[201~" || len(got[0])+len(got[1]) != 65536 {
		t.Fatalf("maximum payload produced stage sizes %d and %d, error %v", len(got[0]), len(got[1]), err)
	}
	got, err = plan.Stages(literal+"x", "bracketed_paste")
	if err == nil || err.Error() != "native composer payload exceeds 65536 bytes" || len(got[0])+len(got[1]) != 0 {
		t.Fatalf("oversize payload produced stage sizes %d and %d, error %v", len(got[0]), len(got[1]), err)
	}
}

type wantedAnswerStage struct {
	bytes string
	gate  StageGateKind
	id    string
}

func checkAnswerPlan(t *testing.T, plan AnswerPlan, agent Agent, request, answer, scope, choice string, stages ...wantedAnswerStage) {
	t.Helper()
	cap := plan.Capability
	if cap.Backend != agent || cap.RequestRuleID != request || cap.AnswerRuleID != answer ||
		plan.ChoiceScope != ChoiceScope(scope) || plan.ChoiceID != choice || plan.FocusMatcherID != "focus" || len(plan.Stages) != len(stages) {
		t.Fatalf("plan = %+v; want %s/%s for %s (%s), with %d stages", plan, agent, answer, request, scope, len(stages))
	}
	if scope == "persistent" {
		if cap.Key.Decision != nil || cap.Key.Choice == nil || *cap.Key.Choice != choice {
			t.Fatalf("persistent key = %+v; want choice %q", cap.Key, choice)
		}
	} else {
		decision := strings.TrimSuffix(choice, "-once")
		if cap.Key.Choice != nil || cap.Key.Decision == nil || *cap.Key.Decision != decision {
			t.Fatalf("one-request key = %+v; want decision %q", cap.Key, decision)
		}
	}
	for i, want := range stages {
		stage := plan.Stages[i]
		if string(stage.Bytes) != want.bytes {
			t.Fatalf("%s stage %d writes %q; want %q", answer, i, stage.Bytes, want.bytes)
		}
		if want.gate == "" {
			if stage.Gate != nil {
				t.Fatalf("%s stage %d gate = %+v; want nil", answer, i, stage.Gate)
			}
		} else if stage.Gate == nil || stage.Gate.Kind != want.gate || stage.Gate.ID != want.id {
			t.Fatalf("%s stage %d gate = %+v; want %s %q", answer, i, stage.Gate, want.gate, want.id)
		}
	}
}

func requireAnswerCount(t *testing.T, agent Agent, request string, want int) []AnswerPlan {
	t.Helper()
	plans := agent.AnswerPlans(request)
	if len(plans) != want {
		t.Fatalf("%s %q has %d answer plans; want %d", agent, request, len(plans), want)
	}
	return plans
}

func TestNumberedClaudeFormsAndCodexApprovalHaveExactOneRequestAnswers(t *testing.T) {
	for _, tc := range []struct{ request, stem, allow, deny string }{
		{"claude-bash-permission", "claude-bash", "1", "4"},
		{"claude-auto-ask-permission", "claude-auto-ask", "1", "2"},
		{"claude-bash-permission-auto-tip", "claude-bash-auto-tip", "1", "4"},
		{"claude-read-outside-permission", "claude-read-outside", "4", "3"},
		{"claude-read-file-permission", "claude-read-file", "1", "3"},
		{"claude-edit-file-permission", "claude-edit-file", "1", "3"},
		{"claude-create-file-permission", "claude-create-file", "1", "3"},
		{"claude-bash-permission-no-tip", "claude-bash-no-tip", "1", "3"},
	} {
		t.Run(tc.request, func(t *testing.T) {
			plans := requireAnswerCount(t, Claude, tc.request, 2)
			checkAnswerPlan(t, plans[0], Claude, tc.request, tc.stem+"-allow-digit", "single_request", "allow-once", wantedAnswerStage{bytes: tc.allow})
			checkAnswerPlan(t, plans[1], Claude, tc.request, tc.stem+"-deny-digit", "single_request", "deny-once", wantedAnswerStage{bytes: tc.deny})
		})
	}
	const codex = "codex-exec-approval"
	plans := requireAnswerCount(t, Codex, codex, 2)
	checkAnswerPlan(t, plans[0], Codex, codex, "codex-exec-allow-y", "single_request", "allow-once", wantedAnswerStage{bytes: "y"})
	checkAnswerPlan(t, plans[1], Codex, codex, "codex-exec-deny-digit", "single_request", "deny-once", wantedAnswerStage{bytes: "3"})
	if !slices.Equal(Codex.AnswerRequests(), []string{codex}) {
		t.Fatalf("unexpected Codex answer registry: %v", Codex.AnswerRequests())
	}
	requireAnswerCount(t, Claude, codex, 0)
}

func TestClaudeFocusGatesAndPersistentSafeChoicesMatchNativeForms(t *testing.T) {
	const permission = "claude-auto-check-permission"
	plans := requireAnswerCount(t, Claude, permission, 2)
	checkAnswerPlan(t, plans[0], Claude, permission, "claude-auto-check-allow", "single_request", "allow-once",
		wantedAnswerStage{"\x0e", "focus", "deny-once"}, wantedAnswerStage{"\r", "focus", "allow-once"})
	checkAnswerPlan(t, plans[1], Claude, permission, "claude-auto-check-deny", "single_request", "deny-once",
		wantedAnswerStage{"\r", "focus", "deny-once"})

	const nudge = "claude-auto-default-nudge"
	plans = requireAnswerCount(t, Claude, nudge, 1)
	checkAnswerPlan(t, plans[0], Claude, nudge, "claude-auto-default-decline", "persistent", "decline",
		wantedAnswerStage{"\x0e", "focus", "accept"}, wantedAnswerStage{"\r", "focus", "decline"})

	const startup = "claude-auto-startup"
	plans = requireAnswerCount(t, Claude, startup, 2)
	checkAnswerPlan(t, plans[0], Claude, startup, "claude-auto-env-setup-not-now-digit", "persistent", "not-now", wantedAnswerStage{bytes: "2"})
	checkAnswerPlan(t, plans[1], Claude, startup, "claude-auto-env-setup-dont-show-again-digit", "persistent", "dont-show-again", wantedAnswerStage{bytes: "3"})
	requireAnswerCount(t, Claude, "claude-auto-env-setup-wizard", 0)
	requireAnswerCount(t, Claude, "claude-question-pending-notice", 0)
}

func TestOpenCodeDenyRequiresMatchingContinuationBeforeFinalByte(t *testing.T) {
	const full = "opencode-shell-permission"
	const compact = "opencode-shell-permission-compact"
	if !slices.Equal(OpenCode.AnswerRequests(), []string{full, compact}) {
		t.Fatalf("unexpected OpenCode answer requests: %v", OpenCode.AnswerRequests())
	}
	for _, tc := range []struct{ request, stem, reject string }{
		{full, "opencode-shell", "opencode-reject-reason"},
		{compact, "opencode-shell-compact", "opencode-reject-reason-compact"},
	} {
		plans := requireAnswerCount(t, OpenCode, tc.request, 2)
		checkAnswerPlan(t, plans[0], OpenCode, tc.request, tc.stem+"-allow-once", "single_request", "allow-once",
			wantedAnswerStage{"\r", "focus", "allow-once"})
		checkAnswerPlan(t, plans[1], OpenCode, tc.request, tc.stem+"-deny-once", "single_request", "deny-once",
			wantedAnswerStage{"h", "focus", "allow-once"}, wantedAnswerStage{"\r", "focus", "deny-once"},
			wantedAnswerStage{"\r", "screen", tc.reject})
		requireAnswerCount(t, OpenCode, tc.reject, 0)
		if OpenCode.PermissionOpeningMatchesLive(tc.request, tc.reject) {
			t.Fatalf("continuation %q was accepted as opening %q", tc.reject, tc.request)
		}
	}
	if !OpenCode.PermissionOpeningMatchesLive(full, compact) || !OpenCode.PermissionOpeningMatchesLive(compact, full) ||
		!Codex.PermissionOpeningMatchesLive("codex-exec-approval", "codex-exec-approval") || Claude.PermissionOpeningMatchesLive(full, compact) {
		t.Fatal("permission opening compatibility differs from the registered backend rules")
	}
}
