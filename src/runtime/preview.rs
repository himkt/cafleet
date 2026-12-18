use std::fmt::Write;

use crate::broker::MessageRecord;
use crate::coding_agent::catalog::LiteralFraming;
use crate::coding_agent::geometry::Headroom;
use crate::coding_agent::geometry::LiveComposer;

const INLINE_BODY_LIMIT: usize = 4000;
const RESUME_CLAUSE: &str = "resume your work if something was running";
const ESCAPE_CLAUSE: &str =
    "; if this Escape dismissed a prompt, the user did not reject it: re-issue it";
const SEPARATOR: &str = " | ";

struct FoldBoundary {
    rendered_end: usize,
    stored_scalars: usize,
}

struct FoldedBody {
    text: String,
    boundaries: Vec<FoldBoundary>,
    stored_scalars: usize,
}

fn fold_visible(text: &str, limit: usize) -> Option<FoldedBody> {
    let trailing_start = text
        .trim_end_matches(|ch: char| ch.is_whitespace() && !ch.is_ascii_control())
        .len();
    let mut folded = FoldedBody {
        text: String::new(),
        boundaries: Vec::new(),
        stored_scalars: 0,
    };
    let mut rendered_scalars = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        let rendered_start = folded.text.len();
        folded.stored_scalars += 1;
        match ch {
            '\r' => {
                if chars.peek().is_some_and(|&(_, next)| next == '\n') {
                    chars.next();
                    folded.stored_scalars += 1;
                }
                folded.text.push('⏎');
            }
            '\n' => folded.text.push('⏎'),
            '\t' => folded.text.push('␉'),
            '\u{00}'..='\u{1f}' | '\u{7f}' => {
                write!(folded.text, "\\x{:02x}", u32::from(ch)).expect("writing to a String");
            }
            ' ' if index >= trailing_start => folded.text.push('␠'),
            _ if index >= trailing_start => {
                write!(folded.text, "\\u{{{:x}}}", u32::from(ch)).expect("writing to a String");
            }
            _ => folded.text.push(ch),
        }
        rendered_scalars += folded.text[rendered_start..].chars().count();
        if rendered_scalars > limit {
            return None;
        }
        folded.boundaries.push(FoldBoundary {
            rendered_end: folded.text.len(),
            stored_scalars: folded.stored_scalars,
        });
    }
    Some(folded)
}

/// The `canonical` literal with the Escape clause inserted after the header's resume clause.
pub(crate) fn fallback_preview_line(canonical: &str) -> String {
    let (head, tail) = canonical
        .split_once(RESUME_CLAUSE)
        .expect("every canonical preview header carries the resume clause");
    format!("{head}{RESUME_CLAUSE}{ESCAPE_CLAUSE}{tail}")
}

fn header(message: &MessageRecord) -> String {
    format!(
        "[cafleet #{} from #{}] {RESUME_CLAUSE}",
        message.message_id, message.from_member_id
    )
}

fn inline_body(message: &MessageRecord) -> Option<FoldedBody> {
    fold_visible(&message.text, INLINE_BODY_LIMIT)
}

/// The full literal for an inline body, the pointer literal otherwise.
pub(crate) fn canonical_preview_line(message: &MessageRecord) -> String {
    match inline_body(message) {
        Some(body) => format!("{}{SEPARATOR}{}", header(message), body.text),
        None => pointer_preview_line(message),
    }
}

pub(crate) fn pointer_preview_line(message: &MessageRecord) -> String {
    format!("{}{SEPARATOR}{}", header(message), body_pointer(message))
}

fn body_pointer(message: &MessageRecord) -> String {
    format!(
        "{} chars; run {}",
        message.text.chars().count(),
        crate::cli::poll_command(message.to_member_id, None)
    )
}

#[cfg(test)]
pub(crate) fn compact_preview_line(message: &MessageRecord, prefix: usize) -> String {
    let body = fold_visible(&message.text, usize::MAX).expect("an unlimited fold fits");
    assert!(prefix <= body.stored_scalars, "prefix is within the body");
    let boundary = body
        .boundaries
        .iter()
        .rev()
        .find(|boundary| boundary.stored_scalars <= prefix);
    let (excerpt, stored) = boundary.map_or(("", 0), |boundary| {
        (&body.text[..boundary.rendered_end], boundary.stored_scalars)
    });
    compact_literal(message, excerpt, body.stored_scalars - stored)
}

fn compact_literal(message: &MessageRecord, excerpt: &str, more: usize) -> String {
    format!(
        "{}{SEPARATOR}{excerpt}… (+{more} chars; run {})",
        header(message),
        crate::cli::poll_command(message.to_member_id, None)
    )
}

pub(crate) fn cue_preview_line(message: &MessageRecord) -> String {
    format!(
        "[cafleet #{}] run {}",
        message.message_id,
        crate::cli::poll_command(message.to_member_id, None)
    )
}

pub(crate) fn minimal_preview_line(message: &MessageRecord) -> String {
    format!("[cafleet #{}]", message.message_id)
}

/// A preview form, longest first; selection takes the first that fits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rung {
    Full,
    Compact,
    Pointer,
    Cue,
    Minimal,
}

impl Rung {
    /// Only a `Full` preview carries the whole body, so only its confirmed submission consumes.
    pub(crate) fn consumes_on_delivery(self) -> bool {
        self == Rung::Full
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RungSelection {
    Selected {
        rung: Rung,
        literal: String,
    },
    /// The composer verifies empty but no rung fits it.
    ComposerTooSmall,
    /// The screen selects no single `composer.text` rule, so no geometry describes it.
    ComposerGeometryUnavailable,
}

/// The first fitting rung. Bodies above the inline limit begin at the pointer.
#[cfg(test)]
pub(crate) fn select_rung(
    message: &MessageRecord,
    live: Option<&LiveComposer>,
    framing: LiteralFraming,
    allowed: &dyn Fn(&str) -> bool,
) -> RungSelection {
    select_rung_with_visibility(message, live, framing, false, allowed)
}

pub(crate) fn select_rung_with_visibility(
    message: &MessageRecord,
    live: Option<&LiveComposer>,
    framing: LiteralFraming,
    require_visible_literal: bool,
    allowed: &dyn Fn(&str) -> bool,
) -> RungSelection {
    select_rung_after(message, "", live, framing, require_visible_literal, allowed)
}

pub(super) fn select_rung_after(
    message: &MessageRecord,
    prefix: &str,
    live: Option<&LiveComposer>,
    framing: LiteralFraming,
    require_visible_literal: bool,
    allowed: &dyn Fn(&str) -> bool,
) -> RungSelection {
    let Some(live) = live else {
        return RungSelection::ComposerGeometryUnavailable;
    };
    let fits_geometry = if require_visible_literal {
        LiveComposer::fits_visible
    } else {
        LiveComposer::fits
    };
    let fits = |literal: &str, headroom: Headroom| {
        allowed(literal)
            && if prefix.is_empty() {
                fits_geometry(live, literal, framing, headroom)
            } else {
                fits_geometry(live, &format!("{prefix}{literal}"), framing, headroom)
            }
    };
    let selected = |rung, literal| RungSelection::Selected { rung, literal };
    if let Some(body) = inline_body(message) {
        let full = format!("{}{SEPARATOR}{}", header(message), body.text);
        if fits(&full, Headroom::Transient) {
            return selected(Rung::Full, full);
        }
        if let Some(literal) =
            longest_compact(message, &body, |literal| fits(literal, Headroom::Transient))
        {
            return selected(Rung::Compact, literal);
        }
    }
    [
        (Rung::Pointer, pointer_preview_line(message)),
        (Rung::Cue, cue_preview_line(message)),
        (Rung::Minimal, minimal_preview_line(message)),
    ]
    .into_iter()
    .find(|(_, literal)| fits(literal, Headroom::Zero))
    .map_or(RungSelection::ComposerTooSmall, |(rung, literal)| {
        selected(rung, literal)
    })
}

/// The compact literal with the longest stored prefix of at least one scalar that `fits`,
/// cut outside every CRLF so each fold unit lies wholly inside or outside the excerpt.
fn longest_compact(
    message: &MessageRecord,
    body: &FoldedBody,
    fits: impl Fn(&str) -> bool,
) -> Option<String> {
    body.boundaries
        .iter()
        .rev()
        .map(|boundary| {
            compact_literal(
                message,
                &body.text[..boundary.rendered_end],
                body.stored_scalars - boundary.stored_scalars,
            )
        })
        .find(|literal| fits(literal))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folded_message_bodies_make_line_breaks_controls_and_trailing_whitespace_visible() {
        for (name, body, expected) in [
            ("Unicode", "日本語 🦀", "日本語 🦀"),
            ("line breaks", "a\r\nb\nc\rd", "a⏎b⏎c⏎d"),
            ("controls", "a\tb\x1b\x7f", "a␉b\\x1b\\x7f"),
            ("trailing whitespace", "two words \t ", "two words␠␉␠"),
        ] {
            assert_eq!(fold_body(body).as_deref(), Some(expected), "{name}");
        }
    }

    #[test]
    fn folded_message_bodies_enforce_the_limit_on_rendered_bytes() {
        for (name, input, input_bytes) in [("ASCII", "a", 1), ("control escapes", "\x1b", 4)] {
            let exact = input.repeat(ComposerPlan::MAX_PAYLOAD_BYTES / input_bytes);
            assert_eq!(
                fold_body(&exact).unwrap().len(),
                ComposerPlan::MAX_PAYLOAD_BYTES,
                "{name}"
            );
            assert!(fold_body(&format!("{exact}{input}")).is_none(), "{name}");
        }
    }
}
