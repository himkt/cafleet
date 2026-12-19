use super::CodingAgent;
use super::terminal::{
    AnswerCapability, AnswerKey, AnswerPlan, AnswerStage, ChoiceScope, ComposerOperation,
    ComposerPlan, LiteralFraming, LiteralUnit, PlainLiteralLimit, StageGate,
};
use crate::broker::runtime::PermissionDecision;
use std::num::NonZeroU64;

pub(super) fn submission(
    operation: ComposerOperation,
    framing: LiteralFraming,
    limit: PlainLiteralLimit,
) -> ComposerPlan {
    ComposerPlan {
        operation,
        submit: vec![b'\r'],
        literal_framing: framing,
        plain_literal_limit: Some(limit),
    }
}

pub(super) fn bytes(max: u64) -> PlainLiteralLimit {
    PlainLiteralLimit {
        unit: LiteralUnit::Bytes,
        max: NonZeroU64::new(max).expect("a measured limit is positive"),
    }
}

pub(super) fn scalars(max: u64) -> PlainLiteralLimit {
    PlainLiteralLimit {
        unit: LiteralUnit::Scalars,
        max: NonZeroU64::new(max).expect("a measured limit is positive"),
    }
}

pub(super) fn answer(
    backend: CodingAgent,
    request: &str,
    answer: &str,
    key: AnswerKey,
    choice: &str,
    scope: ChoiceScope,
    stages: &[(u8, Option<StageGate>)],
) -> AnswerPlan {
    AnswerPlan {
        capability: AnswerCapability {
            backend,
            request_rule_id: request.into(),
            answer_rule_id: answer.into(),
            key,
        },
        choice_id: choice.into(),
        choice_scope: scope,
        focus_matcher_id: "focus".into(),
        stages: stages
            .iter()
            .map(|(byte, gate)| AnswerStage {
                bytes: vec![*byte],
                gate: gate.clone(),
            })
            .collect(),
    }
}

pub(super) fn decision_answers(
    backend: CodingAgent,
    request: &str,
    allow: (&str, &[(u8, Option<StageGate>)]),
    deny: (&str, &[(u8, Option<StageGate>)]),
) -> [AnswerPlan; 2] {
    [
        answer(
            backend,
            request,
            allow.0,
            AnswerKey::Decision(PermissionDecision::Allow),
            "allow-once",
            ChoiceScope::SingleRequest,
            allow.1,
        ),
        answer(
            backend,
            request,
            deny.0,
            AnswerKey::Decision(PermissionDecision::Deny),
            "deny-once",
            ChoiceScope::SingleRequest,
            deny.1,
        ),
    ]
}
