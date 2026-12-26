use std::fmt::Write;
use std::ops::Range;
use std::time::Instant;

use crate::broker::MessageRecord;
use crate::coding_agent::detector::{ComposerInspection, NotificationText};
use crate::coding_agent::geometry::LiveComposer;
use crate::coding_agent::terminal::{ComposerPlan, LiteralFraming};
use crate::time::Clock;

use super::super::marker::{Activity, notification_header};

const SCALAR_LIMIT: usize = 512;
const FOLD_BUDGET: usize = 16 * 1024;
const FIT_BUDGET: usize = 1024;

pub(super) struct Fit<'a, F> {
    pub(super) inspection: &'a ComposerInspection,
    pub(super) composer: &'a ComposerPlan,
    pub(super) framing: LiteralFraming,
    pub(super) plain_allowed: F,
}

impl<F: Fn(&str) -> bool> Fit<'_, F> {
    fn allowed(&self, text: &str) -> bool {
        text.chars().count() <= SCALAR_LIMIT
            && text.len() <= self.composer.max_literal_bytes(self.framing)
            && (self.framing != LiteralFraming::Plain || (self.plain_allowed)(text))
    }

    pub(super) fn insertion<'a>(&self, literal: &'a str) -> Option<&'a str> {
        let insert = self.inspection.insertion(literal, self.framing)?;
        self.allowed(insert).then_some(insert)
    }

    fn accepts(&self, literal: &str, first: bool) -> bool {
        if first {
            self.insertion(literal).is_some()
        } else {
            self.allowed(literal) && self.inspection.projected_insertion(literal, self.framing)
        }
    }
}

pub(in crate::runtime) struct HeadPlan {
    pub(super) id: i64,
    pub(super) sender: i64,
    envelope: String,
    folded: String,
    parts: Vec<Range<usize>>,
}

impl HeadPlan {
    pub(super) fn len(&self) -> usize {
        self.parts.len()
    }

    pub(super) fn literal(&self, index: usize) -> String {
        let payload = &self.folded[self.parts[index].clone()];
        if self.len() == 1 {
            format!("{} | body: {payload}", self.envelope)
        } else {
            self.part(index + 1, payload, &self.len().to_string())
        }
    }

    fn part(&self, index: usize, payload: &str, total: &str) -> String {
        format!("{} | part: {payload} [{index}/{total}]", self.envelope)
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct PlanningInput {
    pub(super) message: MessageRecord,
    pub(super) reference: Option<String>,
}

pub(in crate::runtime) struct Planning {
    pub(super) input: PlanningInput,
    trailing: usize,
    folded_at: usize,
    plan: HeadPlan,
    width: usize,
    candidate_end: Option<usize>,
    validated: usize,
    editor: NotificationText,
    geometry: LiveComposer,
    framing: LiteralFraming,
    activity: Activity,
    checked_body: bool,
    ready: bool,
}

pub(super) enum PlanningResult {
    Pending,
    TooSmall,
    Ready,
}

impl Planning {
    pub(super) fn new(
        input: PlanningInput,
        inspection: &ComposerInspection,
        framing: LiteralFraming,
        activity: Activity,
    ) -> Self {
        let message_id = input.message.message_id;
        let from_member_id = input.message.from_member_id;
        Self {
            trailing: input.message.text.len(),
            input,
            folded_at: 0,
            plan: HeadPlan {
                id: message_id,
                sender: from_member_id,
                envelope: format!(
                    "{} resume your work if something was running",
                    notification_header(message_id, from_member_id)
                ),
                folded: String::new(),
                parts: Vec::new(),
            },
            width: 1,
            candidate_end: None,
            validated: 0,
            editor: inspection
                .notification()
                .expect("planning requires a verified editor")
                .clone(),
            geometry: inspection
                .live_composer()
                .expect("planning requires live geometry")
                .clone(),
            framing,
            activity,
            checked_body: false,
            ready: false,
        }
    }

    pub(super) fn matches(
        &self,
        inspection: &ComposerInspection,
        framing: LiteralFraming,
        activity: Activity,
    ) -> bool {
        self.framing == framing
            && self.activity == activity
            && inspection.notification() == Some(&self.editor)
            && inspection.live_composer() == Some(&self.geometry)
    }

    pub(super) fn plan(&self) -> &HeadPlan {
        assert!(self.ready, "only a validated plan can be delivered");
        &self.plan
    }

    pub(super) fn into_plan(self) -> HeadPlan {
        assert!(self.ready, "only a validated plan can own a reservation");
        self.plan
    }

    pub(super) fn advance(
        &mut self,
        fit: &Fit<'_, impl Fn(&str) -> bool>,
        clock: &dyn Clock,
        deadline: Instant,
    ) -> PlanningResult {
        if self.ready {
            return PlanningResult::Ready;
        }
        if let Some(reference) = &self.input.reference {
            let literal = format!("{} | body: {reference}", self.plan.envelope);
            if !fit.accepts(&literal, true) {
                return PlanningResult::TooSmall;
            }
            self.plan.folded.clone_from(reference);
            self.plan.parts.push(0..reference.len());
            self.ready = true;
            return PlanningResult::Ready;
        }
        if !self.fold() {
            return PlanningResult::Pending;
        }
        if !self.checked_body {
            self.checked_body = true;
            if self.plan.folded.chars().take(SCALAR_LIMIT + 1).count() <= SCALAR_LIMIT {
                let literal = format!("{} | body: {}", self.plan.envelope, self.plan.folded);
                if fit.accepts(&literal, true) {
                    self.plan.parts.push(0..self.plan.folded.len());
                    self.ready = true;
                    return PlanningResult::Ready;
                }
            }
        }
        for _ in 0..FIT_BUDGET {
            if clock.now() >= deadline {
                return PlanningResult::Pending;
            }
            let start = self.plan.parts.last().map_or(0, |part| part.end);
            if start == self.plan.folded.len() {
                if self.plan.len() < 2 {
                    return PlanningResult::TooSmall;
                }
                if self.validated == self.plan.len() {
                    self.ready = true;
                    return PlanningResult::Ready;
                }
                if !fit.accepts(&self.plan.literal(self.validated), self.validated == 0) {
                    return PlanningResult::TooSmall;
                }
                self.validated += 1;
                continue;
            }
            let index = self.plan.len() + 1;
            if max_index_width(index) > self.width {
                self.width += 1;
                self.plan.parts.clear();
                self.candidate_end = None;
                continue;
            }
            let total = "9".repeat(self.width);
            let suffix_len = 4 + max_index_width(index) + self.width;
            let overhead = self.plan.envelope.chars().count() + " | part: ".len() + suffix_len;
            if overhead >= SCALAR_LIMIT {
                return PlanningResult::TooSmall;
            }
            let end = self.candidate_end.unwrap_or_else(|| {
                self.plan.folded[start..]
                    .char_indices()
                    .nth(SCALAR_LIMIT - overhead)
                    .map_or(self.plan.folded.len(), |(offset, _)| start + offset)
            });
            if end == start {
                return PlanningResult::TooSmall;
            }
            let payload = &self.plan.folded[start..end];
            if fit.accepts(&self.plan.part(index, payload, &total), index == 1) {
                self.plan.parts.push(start..end);
                self.candidate_end = None;
            } else {
                self.candidate_end = Some(
                    start
                        + payload
                            .char_indices()
                            .next_back()
                            .expect("nonempty candidate")
                            .0,
                );
            }
        }
        PlanningResult::Pending
    }

    fn fold(&mut self) -> bool {
        if self.folded_at == 0 {
            let mut examined = 0;
            for ch in self.input.message.text[..self.trailing].chars().rev() {
                if !ch.is_whitespace() {
                    break;
                }
                let len = ch.len_utf8();
                self.trailing -= len;
                examined += len;
                if examined >= FOLD_BUDGET {
                    return false;
                }
            }
        }
        let start = self.folded_at;
        let mut chars = self.input.message.text[start..].char_indices().peekable();
        while let Some((offset, ch)) = chars.next() {
            let index = start + offset;
            self.folded_at = index + ch.len_utf8();
            match ch {
                '\r' => {
                    if chars.next_if(|&(_, next)| next == '\n').is_some() {
                        self.folded_at += 1;
                    }
                    self.plan.folded.push('⏎');
                }
                '\n' => self.plan.folded.push('⏎'),
                '\t' => self.plan.folded.push('␉'),
                '\0'..='\x1f' | '\x7f' => {
                    write!(self.plan.folded, "\\x{:02x}", u32::from(ch))
                        .expect("writing to a String");
                }
                ' ' if index >= self.trailing => self.plan.folded.push('␠'),
                ch if ch.is_control() || index >= self.trailing => {
                    write!(self.plan.folded, "\\u{{{:x}}}", u32::from(ch))
                        .expect("writing to a String");
                }
                _ => self.plan.folded.push(ch),
            }
            if self.folded_at - start >= FOLD_BUDGET {
                break;
            }
        }
        self.folded_at == self.input.message.text.len()
    }
}

fn max_index_width(index: usize) -> usize {
    index.ilog10() as usize + 1
}
