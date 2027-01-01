package authority

import (
	"errors"
	"fmt"
	"slices"
	"strings"
)

func (k AnswerKey) valid() bool {
	if k.Choice != "" {
		return k.Decision == "" && validChoice(k.Choice)
	}
	return k.Decision == "allow" || k.Decision == "deny"
}

func validChoice(choice string) bool {
	if len(choice) > 64 {
		return false
	}
	for part := range strings.SplitSeq(choice, "-") {
		if part == "" {
			return false
		}
		for i := range len(part) {
			b := part[i]
			if !(b >= '0' && b <= '9' || b >= 'a' && b <= 'z') {
				return false
			}
		}
	}
	return true
}

func (k AnswerKey) kindMismatch(kind string) string {
	switch {
	case kind == "question" && k.Decision != "":
		return "decision answers apply only to permission requests"
	case kind == "permission_request" && k.Choice != "":
		return "choice answers apply only to question interactions"
	default:
		return ""
	}
}

func openingMatches(backend, opening, live string) bool {
	if opening == live {
		return true
	}
	const shell = "opencode-shell-permission"
	const compact = "opencode-shell-permission-compact"
	return backend == "opencode" &&
		((opening == shell && live == compact) || (opening == compact && live == shell))
}

func testedPlans(request *Request, backend string) ([]Plan, error) {
	var plans []Plan
	keys := make(map[AnswerKey]struct{})
	for _, plan := range request.Plans {
		if plan.Backend != backend || plan.Rule != request.Rule {
			continue
		}
		if plan.ID == "" || !plan.Key.valid() || plan.Key.kindMismatch(request.Kind) != "" || len(plan.Stages) == 0 {
			return nil, fmt.Errorf("invalid tested permission plan %q", plan.ID)
		}
		for _, stage := range plan.Stages {
			if len(stage.Bytes) == 0 {
				return nil, fmt.Errorf("tested permission plan %q has an empty stage", plan.ID)
			}
		}
		if _, duplicate := keys[plan.Key]; duplicate {
			return nil, fmt.Errorf("multiple tested permission plans for key %+v", plan.Key)
		}
		keys[plan.Key] = struct{}{}
		plans = append(plans, plan)
	}
	return plans, nil
}

func cloneRequest(request *Request) *Request {
	cloned := *request
	cloned.Choices = slices.Clone(cloned.Choices)
	cloned.Plans = slices.Clone(cloned.Plans)
	for i := range cloned.Plans {
		cloned.Plans[i].Stages = slices.Clone(cloned.Plans[i].Stages)
		for j := range cloned.Plans[i].Stages {
			stage := &cloned.Plans[i].Stages[j]
			stage.Bytes = slices.Clone(stage.Bytes)
		}
	}
	return &cloned
}

func sameObservation(bound, live Observation) bool {
	return sameActivity(bound, live) && live.Generation == bound.Generation &&
		sameRequestBody(bound.Request, live.Request) && bound.Request.Focus == live.Request.Focus
}

func sameActivity(bound, live Observation) bool {
	return bound.Episode == live.Episode && bound.Instance == live.Instance &&
		bound.Human == live.Human && bound.Pointer == live.Pointer && bound.Gap == live.Gap
}

func sameRequestBody(bound, live *Request) bool {
	return bound != nil && live != nil && bound.Kind == live.Kind && bound.Rule == live.Rule &&
		bound.Semantic == live.Semantic && bound.Correlation == live.Correlation &&
		slices.Equal(bound.Choices, live.Choices) && slices.EqualFunc(bound.Plans, live.Plans, samePlan)
}

func samePlan(bound, live Plan) bool {
	return bound.ID == live.ID && bound.Backend == live.Backend && bound.Rule == live.Rule &&
		bound.Choice == live.Choice && bound.Key == live.Key && bound.Persistent == live.Persistent &&
		slices.EqualFunc(bound.Stages, live.Stages, func(a, b Stage) bool {
			return a.Focus == b.Focus && slices.Equal(a.Bytes, b.Bytes)
		})
}

func (answer *pendingAnswer) stageReady(live Observation) (bool, error) {
	if live.Blocker != "" {
		return false, fmt.Errorf("permission request is blocked: %s", live.Blocker)
	}
	bound := answer.live
	if !sameActivity(bound, live) || !sameRequestBody(bound.Request, live.Request) ||
		live.OutputSeq < max(bound.OutputSeq, answer.stageOutput) {
		return false, errors.New("permission request or activity changed between stages")
	}
	focus := answer.plan.Stages[answer.nextStage].Focus
	if live.Generation == bound.Generation && live.Request.Focus == bound.Request.Focus {
		if focus == "" || focus == live.Request.Focus {
			return true, nil
		}
		if answer.nextStage == 0 {
			return false, errors.New("the first stage's gate does not hold")
		}
		return false, nil
	}
	if answer.nextStage == 0 || focus == "" || live.Request.Focus != focus ||
		bound.Request.Focus == focus || live.Generation <= bound.Generation || live.Generation-bound.Generation != 1 ||
		live.OutputSeq <= answer.stageOutput {
		return false, errors.New("permission request did not change to the next stage's focus with fresh output")
	}
	request := *bound.Request
	request.Focus = focus
	live.Request = &request
	answer.live = live
	return true, nil
}
