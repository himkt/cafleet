package backend

import (
	"errors"
	"fmt"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/terminal"
)

type ComposerOperation string
type LiteralFraming string

const (
	composerPlain          LiteralFraming = "plain"
	composerBracketedPaste LiteralFraming = "bracketed_paste"
	composerPayloadLimit                  = 65536
	composerSubmitByte                    = '\r'
)

type composerProfile struct {
	rows, columns          uint16
	framing                LiteralFraming
	promptLimit, execLimit int
	unit                   string
}

func (agent Agent) composerProfile() composerProfile {
	switch agent {
	case Claude:
		return composerProfile{9, 80, composerPlain, 456, 456, "characters"}
	case Codex:
		return composerProfile{5, 40, composerBracketedPaste, 1024, 1000, "bytes"}
	case OpenCode:
		return composerProfile{4, 40, composerPlain, 380, 380, "characters"}
	default:
		panic("missing composer profile for " + string(agent))
	}
}

type ComposerPlan struct {
	agent   Agent
	prefix  string
	framing LiteralFraming
	limit   int
	unit    string
}

func (agent Agent) ComposerMinimum() (rows, columns uint16) {
	profile := agent.composerProfile()
	return profile.rows, profile.columns
}

func (agent Agent) ComposerPlan(operation ComposerOperation) ComposerPlan {
	profile := agent.composerProfile()
	plan := ComposerPlan{agent: agent, framing: profile.framing, unit: profile.unit}
	switch operation {
	case "prompt":
		plan.limit = profile.promptLimit
	case "exec":
		plan.prefix = "! "
		plan.limit = profile.execLimit
	default:
		panic("unknown composer operation " + string(operation))
	}
	return plan
}

func (plan ComposerPlan) LiteralFraming() LiteralFraming {
	return plan.framing
}

func (plan ComposerPlan) plainSize(literal string) int {
	switch plan.unit {
	case "bytes":
		return len(plan.prefix) + len(literal)
	case "characters":
		return len(plan.prefix) + utf8.RuneCountInString(literal)
	default:
		panic("unknown plain composer limit unit " + plan.unit)
	}
}

func (plan ComposerPlan) PlainLiteralAllowed(literal string) bool {
	return plan.plainSize(literal) <= plan.limit
}

func (plan ComposerPlan) PlainLimitRefusal(literal string) string {
	reason := "the native CLI has not enabled bracketed paste"
	if plan.framing == composerPlain {
		reason = fmt.Sprintf("the %s profile has no bracketed-paste delivery", plan.agent)
	}
	return fmt.Sprintf("the input is %d %s, above the %s plain-input limit of %d %s, and %s",
		plan.plainSize(literal), plan.unit, plan.agent, plan.limit, plan.unit, reason)
}

func composerMarkers(framing LiteralFraming) (open, close string) {
	switch framing {
	case composerPlain:
		return "", ""
	case composerBracketedPaste:
		return terminal.PasteStart, terminal.PasteEnd
	default:
		panic("unknown composer framing " + string(framing))
	}
}

func (plan ComposerPlan) MaxLiteralBytes(framing LiteralFraming) int {
	open, close := composerMarkers(framing)
	return composerPayloadLimit - len(plan.prefix) - len(open) - len(close) - 1
}

func (plan ComposerPlan) Submit() []byte {
	return []byte{composerSubmitByte}
}

var errComposerPayloadSize = errors.New("native composer payload exceeds 65536 bytes")

func (plan ComposerPlan) LiteralStage(literal string, framing LiteralFraming) ([]byte, error) {
	if len(literal) > plan.MaxLiteralBytes(composerPlain) {
		return nil, errComposerPayloadSize
	}
	switch framing {
	case composerPlain:
	case composerBracketedPaste:
		if plan.framing != composerBracketedPaste {
			return nil, errors.New("native composer plan requires plain literal framing")
		}
		if len(literal) > plan.MaxLiteralBytes(framing) {
			return nil, errComposerPayloadSize
		}
	default:
		return nil, errors.New("invalid native composer literal framing")
	}
	open, close := composerMarkers(framing)
	return []byte(plan.prefix + open + literal + close), nil
}

func (plan ComposerPlan) Stages(literal string, framing LiteralFraming) ([2][]byte, error) {
	stage, err := plan.LiteralStage(literal, framing)
	if err != nil {
		return [2][]byte{}, err
	}
	return [2][]byte{stage, plan.Submit()}, nil
}

type AnswerKey struct {
	Decision, Choice *string
}

type AnswerCapability struct {
	Backend                     Agent
	RequestRuleID, AnswerRuleID string
	Key                         AnswerKey
}

type ChoiceScope string
type StageGateKind string

const (
	answerSingleRequest       ChoiceScope   = "single_request"
	answerPersistent          ChoiceScope   = "persistent"
	answerFocus               StageGateKind = "focus"
	answerScreen              StageGateKind = "screen"
	openCodePermission                      = "opencode-shell-permission"
	openCodeCompactPermission               = "opencode-shell-permission-compact"
)

type StageGate struct {
	Kind StageGateKind
	ID   string
}

type AnswerStage struct {
	Bytes []byte
	Gate  *StageGate
}

type AnswerPlan struct {
	Capability     AnswerCapability
	ChoiceID       string
	ChoiceScope    ChoiceScope
	FocusMatcherID string
	Stages         []AnswerStage
}

type answerStep struct {
	key      byte
	gateKind StageGateKind
	gateID   string
}

type answerRecipe struct {
	id, choice, decision string
	steps                []answerStep
}

type answerRequest struct {
	id      string
	recipes []answerRecipe
}

func decisionRecipes(allowID, denyID string, allow, deny []answerStep) []answerRecipe {
	return []answerRecipe{
		{id: allowID, choice: "allow-once", decision: "allow", steps: allow},
		{id: denyID, choice: "deny-once", decision: "deny", steps: deny},
	}
}

func numberedRequest(id, stem string, allow, deny byte) answerRequest {
	return answerRequest{id, decisionRecipes(stem+"-allow-digit", stem+"-deny-digit",
		[]answerStep{{key: allow}}, []answerStep{{key: deny}})}
}

func openCodeRequest(id, stem, reject string) answerRequest {
	return answerRequest{id, decisionRecipes(stem+"-allow-once", stem+"-deny-once",
		[]answerStep{{'\r', answerFocus, "allow-once"}},
		[]answerStep{{'h', answerFocus, "allow-once"}, {'\r', answerFocus, "deny-once"}, {'\r', answerScreen, reject}})}
}

var nativeAnswerRequests = map[Agent][]answerRequest{
	Claude: {
		{"claude-auto-check-permission", decisionRecipes("claude-auto-check-allow", "claude-auto-check-deny",
			[]answerStep{{0x0e, answerFocus, "deny-once"}, {'\r', answerFocus, "allow-once"}},
			[]answerStep{{'\r', answerFocus, "deny-once"}})},
		numberedRequest("claude-bash-permission", "claude-bash", '1', '4'),
		numberedRequest("claude-auto-ask-permission", "claude-auto-ask", '1', '2'),
		numberedRequest("claude-bash-permission-auto-tip", "claude-bash-auto-tip", '1', '4'),
		numberedRequest("claude-read-outside-permission", "claude-read-outside", '4', '3'),
		numberedRequest("claude-read-file-permission", "claude-read-file", '1', '3'),
		numberedRequest("claude-edit-file-permission", "claude-edit-file", '1', '3'),
		numberedRequest("claude-create-file-permission", "claude-create-file", '1', '3'),
		numberedRequest("claude-bash-permission-no-tip", "claude-bash-no-tip", '1', '3'),
		{"claude-auto-default-nudge", []answerRecipe{
			{id: "claude-auto-default-decline", choice: "decline", steps: []answerStep{{0x0e, answerFocus, "accept"}, {'\r', answerFocus, "decline"}}},
		}},
		{"claude-auto-startup", []answerRecipe{
			{id: "claude-auto-env-setup-not-now-digit", choice: "not-now", steps: []answerStep{{key: '2'}}},
			{id: "claude-auto-env-setup-dont-show-again-digit", choice: "dont-show-again", steps: []answerStep{{key: '3'}}},
		}},
	},
	Codex: {
		{"codex-exec-approval", decisionRecipes("codex-exec-allow-y", "codex-exec-deny-digit",
			[]answerStep{{key: 'y'}}, []answerStep{{key: '3'}})},
	},
	OpenCode: {
		openCodeRequest(openCodePermission, "opencode-shell", "opencode-reject-reason"),
		openCodeRequest(openCodeCompactPermission, "opencode-shell-compact", "opencode-reject-reason-compact"),
	},
}

func (agent Agent) AnswerRequests() []string {
	requests := nativeAnswerRequests[agent]
	ids := make([]string, len(requests))
	for i, request := range requests {
		ids[i] = request.id
	}
	return ids
}

func (agent Agent) AnswerPlans(requestID string) []AnswerPlan {
	for _, request := range nativeAnswerRequests[agent] {
		if request.id == requestID {
			plans := make([]AnswerPlan, len(request.recipes))
			for i, recipe := range request.recipes {
				plans[i] = recipe.plan(agent, requestID)
			}
			return plans
		}
	}
	return nil
}

func (recipe answerRecipe) plan(agent Agent, request string) AnswerPlan {
	capability := AnswerCapability{Backend: agent, RequestRuleID: request, AnswerRuleID: recipe.id}
	scope := answerPersistent
	if recipe.decision == "" {
		capability.Key.Choice = new(recipe.choice)
	} else {
		scope = answerSingleRequest
		capability.Key.Decision = new(recipe.decision)
	}
	stages := make([]AnswerStage, len(recipe.steps))
	for i, step := range recipe.steps {
		stages[i].Bytes = []byte{step.key}
		if step.gateKind != "" {
			stages[i].Gate = &StageGate{Kind: step.gateKind, ID: step.gateID}
		}
	}
	return AnswerPlan{
		Capability: capability, ChoiceID: recipe.choice, ChoiceScope: scope,
		FocusMatcherID: "focus", Stages: stages,
	}
}

func (agent Agent) PermissionOpeningMatchesLive(opening, live string) bool {
	return opening == live || agent == OpenCode &&
		(opening == openCodePermission && live == openCodeCompactPermission ||
			opening == openCodeCompactPermission && live == openCodePermission)
}
