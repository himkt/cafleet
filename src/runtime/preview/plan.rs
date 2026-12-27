use std::fmt::Write;

use crate::broker::MessageRecord;
use crate::coding_agent::detector::ComposerInspection;
use crate::coding_agent::terminal::{ComposerPlan, LiteralFraming};

use super::super::marker::notification_header;

const SCALAR_LIMIT: usize = 512;

pub(super) struct Fit<'a, F> {
    pub(super) inspection: &'a ComposerInspection,
    pub(super) composer: &'a ComposerPlan,
    pub(super) framing: LiteralFraming,
    pub(super) plain_allowed: F,
}

impl<F: Fn(&str) -> bool> Fit<'_, F> {
    fn allows(&self, literal: &str) -> bool {
        literal.chars().take(SCALAR_LIMIT + 1).count() <= SCALAR_LIMIT
            && literal.len() <= self.composer.max_literal_bytes(self.framing)
            && self.inspection.insertion(literal, self.framing).is_some()
            && (self.framing != LiteralFraming::Plain || (self.plain_allowed)(literal))
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct PlanningInput {
    pub(super) message: MessageRecord,
    pub(super) reference: Option<String>,
}

impl PlanningInput {
    pub(super) fn literal(&self, fit: &Fit<'_, impl Fn(&str) -> bool>) -> Option<String> {
        let header = notification_header(self.message.message_id, self.message.from_member_id);
        let envelope = format!("{header} resume your work if something was running");
        let mut inline = format!("{envelope} | body: ");
        if let Some(reference) = &self.reference {
            inline.push_str(reference);
            return fit.allows(&inline).then_some(inline);
        }

        let budget = SCALAR_LIMIT - inline.chars().count();
        let body = &self.message.text;
        // CRLF is the only pair that folds to one scalar.
        if body.chars().nth(2 * budget).is_none() {
            fold(body, &mut inline);
            if fit.allows(&inline) {
                return Some(inline);
            }
        }

        let fetch = format!("{envelope} | fetch");
        fit.allows(&fetch).then_some(fetch)
    }
}

fn fold(body: &str, literal: &mut String) {
    let trailing = body.trim_end().len();
    let mut chars = body.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        match ch {
            '\r' => {
                chars.next_if(|&(_, next)| next == '\n');
                literal.push('⏎');
            }
            '\n' => literal.push('⏎'),
            '\t' => literal.push('␉'),
            '\0'..='\x1f' | '\x7f' => {
                write!(literal, "\\x{:02x}", u32::from(ch)).expect("writing to a String");
            }
            ' ' if index >= trailing => literal.push('␠'),
            ch if ch.is_control() || index >= trailing => {
                write!(literal, "\\u{{{:x}}}", u32::from(ch)).expect("writing to a String");
            }
            _ => literal.push(ch),
        }
    }
}
