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

/// The first rung of the ladder whose literal fits `live` and that `allowed` admits. A message
/// typed before (`typings` above 0), or whose folded body exceeds the inline limit, takes only
/// the pointer, cue and minimal rungs.
#[cfg(test)]
pub(crate) fn select_rung(
    message: &MessageRecord,
    typings: u8,
    live: Option<&LiveComposer>,
    framing: LiteralFraming,
    allowed: &dyn Fn(&str) -> bool,
) -> RungSelection {
    select_rung_with_visibility(message, typings, live, framing, false, allowed)
}

pub(crate) fn select_rung_with_visibility(
    message: &MessageRecord,
    typings: u8,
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
        allowed(literal) && fits_geometry(live, literal, framing, headroom)
    };
    let selected = |rung, literal| RungSelection::Selected { rung, literal };
    if typings == 0
        && let Some(body) = inline_body(message)
    {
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
    use crate::broker::MessageRecord;
    use crate::runtime::preview::*;

    const HEADER: &str = "[cafleet #57 from #15] resume your work if something was running";
    const FALLBACK_HEADER: &str = "[cafleet #57 from #15] resume your work if something was running; if this Escape dismissed a prompt, the user did not reject it: re-issue it";
    const POLL: &str = "cafleet message poll 16 --json";

    enum Body {
        Inline(&'static str),
        Repeated(&'static str, usize),
        Pointer(usize),
    }

    fn record(text: &str) -> MessageRecord {
        MessageRecord::fixture(57, 15, 16, text)
    }

    #[test]
    fn compact_selection_keeps_the_longest_prefix_across_a_word_wrap_gap() {
        use crate::coding_agent::CodingAgent;
        use crate::coding_agent::catalog::ProfileCatalog;

        let geometry = ProfileCatalog::bundled()
            .composer_geometry(CodingAgent::Codex, "codex-composer-text")
            .unwrap();
        let message = MessageRecord::fixture(1, 2, 3, &"a ".repeat(120));
        let fits = |literal: &str| {
            geometry
                .fit_rows(literal, 52, LiteralFraming::Plain)
                .is_some_and(|rows| rows <= 3)
        };
        let fits_prefix = |prefix: usize| fits(&compact_preview_line(&message, prefix));
        let prefixes = 1..message.text.len();
        let gap = prefixes
            .clone()
            .find(|prefix| !fits_prefix(*prefix))
            .expect("a long enough excerpt overflows three rows");
        assert!(gap > 1, "a shorter excerpt fits below the gap");
        let longest = prefixes
            .rev()
            .find(|prefix| fits_prefix(*prefix))
            .expect("a one-scalar excerpt fits");
        assert!(longest > gap, "an excerpt past the word-wrap gap fits");
        assert_eq!(
            longest_compact(&message, &inline_body(&message).unwrap(), fits),
            Some(compact_preview_line(&message, longest))
        );
    }

    #[test]
    fn claude_compact_fit_leaves_room_at_the_measured_wrap_boundary() {
        use crate::coding_agent::CodingAgent;
        use crate::coding_agent::catalog::ProfileCatalog;
        use crate::coding_agent::detector::Detector;
        use crate::runtime::TerminalSize;
        use crate::runtime::TerminalState;

        let detector = Detector::new(ProfileCatalog::bundled(), CodingAgent::Claude, None);
        let mut terminal = TerminalState::new(TerminalSize {
            rows: 12,
            cols: 120,
        })
        .unwrap();
        terminal
            .feed("\x1b[?1049h\x1b[8;1H───\r\n❯\u{a0}\r\n───\x1b[9;3H".as_bytes())
            .unwrap();
        let live = detector
            .composer_geometry(&terminal.snapshot())
            .unwrap()
            .unwrap();
        let body = (1..=86)
            .map(|word| format!("w{word:03} "))
            .collect::<String>();
        let message = MessageRecord::fixture(13, 1, 2, &body);
        let framing = LiteralFraming::Plain;
        let RungSelection::Selected {
            rung: Rung::Compact,
            literal,
        } = select_rung(&message, 0, Some(&live), framing, &|_| true)
        else {
            panic!("the 12-row Claude pane selects the compact rung");
        };
        assert!(live.fits(&literal, framing, Headroom::Transient));
        let prefix = (1..body.len())
            .find(|prefix| compact_preview_line(&message, *prefix) == literal)
            .expect("the selected literal is a compact prefix");
        assert!(
            !live.fits(
                &compact_preview_line(&message, prefix + 1),
                framing,
                Headroom::Transient
            ),
            "one more scalar crosses the wrap boundary"
        );
    }

    #[test]
    fn codex_full_preview_fits_at_its_native_composer_height_limit() {
        use crate::coding_agent::CodingAgent;
        use crate::coding_agent::catalog::ProfileCatalog;
        use crate::coding_agent::detector::Detector;
        use crate::runtime::{TerminalSize, TerminalState};

        let detector = Detector::new(ProfileCatalog::bundled(), CodingAgent::Codex, None);
        let body = (1..=181)
            .map(|word| format!("w{word:03} "))
            .collect::<String>();
        let message = MessageRecord::fixture(123, 456, 789, &body);
        let full = canonical_preview_line(&message);
        let live_at = |rows: u16| {
            let mut terminal = TerminalState::new(TerminalSize { rows, cols: 80 }).unwrap();
            let prompt = rows - 2;
            terminal
                .feed(
                    format!(
                        "\x1b[?1049h\x1b[{prompt};1H› Ask Codex to do anything\x1b[{prompt};3H"
                    )
                    .as_bytes(),
                )
                .unwrap();
            detector
                .composer_geometry(&terminal.snapshot())
                .unwrap()
                .unwrap()
        };
        let boundary = (8..=60)
            .find(|rows| live_at(*rows).fits(&full, LiteralFraming::Plain, Headroom::Transient))
            .expect("the full preview fits a tall enough pane");
        for (rows, expected) in [
            (boundary - 3, Rung::Compact),
            (boundary - 1, Rung::Compact),
            (boundary, Rung::Full),
        ] {
            let selected = select_rung(
                &message,
                0,
                Some(&live_at(rows)),
                LiteralFraming::Plain,
                &|_| true,
            );
            assert!(
                matches!(selected, RungSelection::Selected { rung, .. } if rung == expected),
                "{rows} rows"
            );
        }
    }

    fn pointer(stored: usize) -> String {
        format!("{stored} chars; run {POLL}")
    }

    #[test]
    fn every_rung_literal_matches_its_specified_form() {
        let message = record("ready | see notes");
        let cases = [
            (
                "full",
                canonical_preview_line(&message),
                format!("{HEADER} | ready | see notes"),
            ),
            (
                "compact",
                compact_preview_line(&message, 5),
                format!("{HEADER} | ready… (+12 chars; run {POLL})"),
            ),
            (
                "pointer",
                pointer_preview_line(&message),
                format!("{HEADER} | 17 chars; run {POLL}"),
            ),
            (
                "cue",
                cue_preview_line(&message),
                format!("[cafleet #57] run {POLL}"),
            ),
            (
                "minimal",
                minimal_preview_line(&message),
                "[cafleet #57]".into(),
            ),
            (
                "delivery fallback",
                fallback_preview_line(&canonical_preview_line(&message)),
                format!("{FALLBACK_HEADER} | ready | see notes"),
            ),
        ];
        for (name, actual, expected) in cases {
            assert_eq!(actual, expected, "{name}");
        }
    }

    #[test]
    fn the_preview_line_folds_its_body_inline_up_to_the_limit_and_points_at_the_poll_beyond_it() {
        let cases = [
            (
                "the specified example",
                "ready (doc)\nsee the reviewer notes".into(),
                Body::Inline("ready (doc)⏎see the reviewer notes"),
            ),
            (
                "line breaks, tab and C0/DEL controls fold visibly",
                "a\r\nb\nc\rd\tx\x1b\x7f".into(),
                Body::Inline("a⏎b⏎c⏎d␉x\\x1b\\x7f"),
            ),
            (
                "the trailing whitespace run keeps every scalar visible",
                "日本 e\u{301} ␠\r\n\t \u{a0}\u{2003}\u{3000} ".into(),
                Body::Inline("日本 e\u{301} ␠⏎␉␠\\u{a0}\\u{2003}\\u{3000}␠"),
            ),
            (
                "folded tabs and newlines end the trailing whitespace run",
                "a \t \r\n ".into(),
                Body::Inline("a ␉ ⏎␠"),
            ),
            (
                "a body repeating the resume clause keeps the Escape clause in the header",
                "resume your work if something was running".into(),
                Body::Inline("resume your work if something was running"),
            ),
            (
                "4000 multibyte scalars stay inline",
                "é".repeat(4000),
                Body::Repeated("é", 4000),
            ),
            (
                "4001 multibyte scalars become the pointer",
                "é".repeat(4001),
                Body::Pointer(4001),
            ),
            (
                "8000 stored characters fold to 4000 and stay inline",
                "\r\n".repeat(4000),
                Body::Repeated("⏎", 4000),
            ),
            (
                "1001 stored controls fold to 4004 and the pointer counts the stored text",
                "\u{1}".repeat(1001),
                Body::Pointer(1001),
            ),
            (
                "a trailing Unicode escape crosses the rendered scalar limit",
                format!("{}\u{a0}", "日".repeat(3995)),
                Body::Pointer(3996),
            ),
        ];
        for (name, text, body) in cases {
            let expected = match body {
                Body::Inline(body) => body.to_owned(),
                Body::Repeated(unit, count) => unit.repeat(count),
                Body::Pointer(stored) => pointer(stored),
            };
            let line = fallback_preview_line(&canonical_preview_line(&record(&text)));
            assert_eq!(line, format!("{FALLBACK_HEADER} | {expected}"), "{name}");
            assert!(crate::pane_lock::valid_input(&line), "{name}: {line:?}");
        }
    }

    #[test]
    fn only_the_full_rung_consumes_on_delivery() {
        for (rung, consumes) in [
            (Rung::Full, true),
            (Rung::Compact, false),
            (Rung::Pointer, false),
            (Rung::Cue, false),
            (Rung::Minimal, false),
        ] {
            assert_eq!(rung.consumes_on_delivery(), consumes, "{rung:?}");
        }
    }

    /// The compact form of the record from 15 to 16 holding `excerpt` with `more` stored
    /// characters left out.
    fn compact(excerpt: &str, more: usize) -> String {
        format!("{HEADER} | {excerpt}… (+{more} chars; run {POLL})")
    }

    mod ladder_lines {
        use crate::runtime::preview::tests::*;

        #[test]
        fn the_compact_line_folds_a_stored_prefix_and_counts_the_stored_rest() {
            for (name, body, prefix, excerpt, more) in [
                ("an ASCII prefix", "abcdef", 3, "abc", 3),
                ("a cut after a stored CRLF", "ab\r\ncd", 4, "ab⏎", 2),
                ("a cut before a stored CRLF", "ab\r\ncd", 2, "ab", 4),
                (
                    "a cut after a control character",
                    "ab\x01cd",
                    3,
                    "ab\\x01",
                    2,
                ),
                ("a cut before a control character", "ab\x01cd", 2, "ab", 3),
                ("a cut after a tab", "a\tb", 2, "a␉", 1),
                ("multibyte scalars count once", "ééé", 1, "é", 2),
                (
                    "an interior space at the excerpt boundary",
                    "a b ",
                    2,
                    "a ",
                    2,
                ),
                ("a trailing ASCII space", "a \u{a0}", 2, "a␠", 1),
                (
                    "a trailing Unicode space becomes an entire escape",
                    "日本\u{3000} ",
                    3,
                    "日本\\u{3000}",
                    1,
                ),
            ] {
                assert_eq!(
                    compact_preview_line(&record(body), prefix),
                    compact(excerpt, more),
                    "{name}"
                );
            }
        }
    }
    mod rung_selection {
        use crate::coding_agent::catalog::LiteralFraming;
        use crate::coding_agent::geometry::LiveComposer;
        use crate::coding_agent::geometry::test_support::live_composer;
        use crate::runtime::preview::tests::*;
        use serde_json::json;

        const RESERVED: usize = 1;
        const TRANSIENT: usize = 2;

        /// Full-width char-wrapped text rows above one reserved row, with two transient rows of
        /// headroom for the full and compact rungs.
        fn composer(rows: u16, cols: u16) -> LiveComposer {
            live_composer(
                rows,
                cols,
                json!({
                    "margin_columns":0,"first_row_margin_columns":0,"text_window":null,
                    "reserved_rows":RESERVED,"transient_rows":TRANSIENT,"wrap_slack_rows":0,"carried_space":false,"fit_wrap":"char",
                    "collapsed_paste":null,"min_rows":2,"min_columns":10
                }),
                "char",
            )
        }

        /// The smallest pane height at which the ASCII `literal` fits `cols` columns with
        /// `headroom` rows.
        fn rows_for(literal: &str, cols: u16, headroom: usize) -> u16 {
            let text = literal.chars().count().div_ceil(usize::from(cols));
            u16::try_from(text + RESERVED + headroom).unwrap()
        }

        fn select_limited(
            message: &MessageRecord,
            typings: u8,
            rows: u16,
            cols: u16,
            allowed: &dyn Fn(&str) -> bool,
        ) -> RungSelection {
            select_rung(
                message,
                typings,
                Some(&composer(rows, cols)),
                LiteralFraming::Plain,
                allowed,
            )
        }

        fn select(message: &MessageRecord, typings: u8, rows: u16, cols: u16) -> RungSelection {
            select_limited(message, typings, rows, cols, &|_| true)
        }

        fn selected(selection: RungSelection, name: &str) -> (Rung, String) {
            match selection {
                RungSelection::Selected { rung, literal } => (rung, literal),
                other => panic!("{name}: a rung is selected, not {other:?}"),
            }
        }

        fn words(count: usize) -> String {
            (1..=count)
                .map(|n| format!("w{n:03}"))
                .collect::<Vec<_>>()
                .join(" ")
        }

        /// The §4 compact literal with the longest stored ASCII prefix of `body` whose literal
        /// holds at most `capacity` scalars.
        fn longest_compact(body: &str, capacity: usize) -> String {
            let stored = body.chars().count();
            (1..=stored)
                .rev()
                .map(|prefix| compact(&body[..prefix], stored - prefix))
                .find(|literal| literal.chars().count() <= capacity)
                .expect("a one-scalar excerpt fits")
        }

        #[test]
        fn the_full_rung_is_chosen_from_its_boundary_height_with_headroom() {
            let message = record(&words(40));
            let full = canonical_preview_line(&message);
            for cols in [80, 120] {
                let rows = rows_for(&full, cols, TRANSIENT);
                assert_eq!(
                    selected(select(&message, 0, rows, cols), "the boundary"),
                    (Rung::Full, full.clone()),
                    "{cols} columns at the full boundary"
                );
                let (rung, _) = selected(select(&message, 0, rows - 1, cols), "one row less");
                assert_eq!(
                    rung,
                    Rung::Compact,
                    "{cols} columns one row below the boundary"
                );
            }
        }

        #[test]
        fn visible_bracketed_selection_uses_the_longest_rung_below_collapse() {
            use crate::coding_agent::geometry::CollapsedPaste;

            let body = "x".repeat(300);
            let message = record(&body);
            let full = canonical_preview_line(&message);
            let excerpt = compact(&body[..20], 280);
            let minimal = minimal_preview_line(&message);
            let compact_threshold = u64::try_from(excerpt.chars().count() + 1).unwrap();
            let minimal_threshold = u64::try_from(minimal.chars().count()).unwrap();
            for (name, threshold, framing, visible_only, expected) in [
                (
                    "positive empty evidence permits collapse",
                    Some(compact_threshold),
                    LiteralFraming::BracketedPaste,
                    false,
                    Some((Rung::Full, &full)),
                ),
                (
                    "ambiguous admission selects the last visible prefix",
                    Some(compact_threshold),
                    LiteralFraming::BracketedPaste,
                    true,
                    Some((Rung::Compact, &excerpt)),
                ),
                (
                    "even the minimal bracketed rung would collapse",
                    Some(minimal_threshold),
                    LiteralFraming::BracketedPaste,
                    true,
                    None,
                ),
                (
                    "plain framing keeps the expanded literal despite the threshold",
                    Some(compact_threshold),
                    LiteralFraming::Plain,
                    true,
                    Some((Rung::Full, &full)),
                ),
                (
                    "a null threshold keeps the expanded bracketed literal",
                    None,
                    LiteralFraming::BracketedPaste,
                    true,
                    Some((Rung::Full, &full)),
                ),
            ] {
                let mut live = composer(60, 120);
                live.geometry.collapsed_paste = threshold.map(|min_scalars| CollapsedPaste {
                    min_scalars,
                    rows: 1,
                });
                let result = select_rung_with_visibility(
                    &message,
                    0,
                    Some(&live),
                    framing,
                    visible_only,
                    &|_| true,
                );
                match expected {
                    Some((rung, literal)) => {
                        assert_eq!(selected(result, name), (rung, literal.clone()), "{name}");
                    }
                    None => assert_eq!(result, RungSelection::ComposerTooSmall, "{name}"),
                }
            }
        }

        #[test]
        fn the_compact_rung_takes_the_longest_excerpt_that_fits_with_headroom() {
            let body = words(100);
            let message = record(&body);
            let cols = 80;
            let rows = 7;
            assert!(
                rows < rows_for(&canonical_preview_line(&message), cols, TRANSIENT),
                "the full rung does not fit"
            );
            let capacity = (usize::from(rows) - RESERVED - TRANSIENT) * usize::from(cols);
            assert_eq!(
                selected(select(&message, 0, rows, cols), "a 7-row pane"),
                (Rung::Compact, longest_compact(&body, capacity)),
                "the excerpt fills four 80-column rows"
            );
            let shortest = compact(&body[..1], body.len() - 1);
            let boundary = rows_for(&shortest, cols, TRANSIENT);
            let (rung, _) = selected(select(&message, 0, boundary, cols), "the compact boundary");
            assert_eq!(rung, Rung::Compact, "a one-scalar excerpt at its boundary");
            assert!(
                boundary > rows_for(&pointer_preview_line(&message), cols, 0),
                "the pointer fits one row below the compact boundary"
            );
            assert_eq!(
                selected(select(&message, 0, boundary - 1, cols), "below compact"),
                (Rung::Pointer, pointer_preview_line(&message)),
                "one row below the compact boundary"
            );
        }

        #[test]
        fn the_pointer_cue_and_minimal_rungs_fit_without_headroom() {
            let message = record(&words(100));
            let pointer = pointer_preview_line(&message);
            let rows = rows_for(&pointer, 80, 0);
            let shortest = compact("w", words(100).len() - 1);
            assert!(
                rows < rows_for(&shortest, 80, TRANSIENT),
                "no compact excerpt fits at the pointer boundary"
            );
            assert_eq!(
                selected(select(&message, 0, rows, 80), "the pointer boundary"),
                (Rung::Pointer, pointer),
                "the pointer at its boundary"
            );
            let cue = cue_preview_line(&message);
            let minimal = minimal_preview_line(&message);
            for (name, rows, cols, rung, literal) in [
                (
                    "one row below the pointer boundary",
                    rows - 1,
                    80,
                    Rung::Cue,
                    cue.clone(),
                ),
                (
                    "the cue boundary at 20 columns",
                    rows_for(&cue, 20, 0),
                    20,
                    Rung::Cue,
                    cue.clone(),
                ),
                (
                    "one row below the cue boundary",
                    rows_for(&cue, 20, 0) - 1,
                    20,
                    Rung::Minimal,
                    minimal.clone(),
                ),
                (
                    "the minimal boundary at 10 columns",
                    rows_for(&minimal, 10, 0),
                    10,
                    Rung::Minimal,
                    minimal.clone(),
                ),
            ] {
                assert_eq!(
                    selected(select(&message, 0, rows, cols), name),
                    (rung, literal),
                    "{name}"
                );
            }
            assert_eq!(
                select(&message, 0, rows_for(&minimal, 10, 0) - 1, 10),
                RungSelection::ComposerTooSmall,
                "no rung fits one row below the minimal boundary"
            );
        }

        #[test]
        fn a_second_typing_skips_the_full_and_compact_rungs() {
            let message = record(&words(40));
            let rows = rows_for(&canonical_preview_line(&message), 80, TRANSIENT) + 4;
            let (rung, _) = selected(select(&message, 0, rows, 80), "the first typing");
            assert_eq!(rung, Rung::Full, "the first typing");
            assert_eq!(
                selected(select(&message, 1, rows, 80), "the second typing"),
                (Rung::Pointer, pointer_preview_line(&message)),
                "the second typing"
            );
            assert_eq!(
                selected(select(&message, 1, 2, 80), "a one-row pane"),
                (Rung::Cue, cue_preview_line(&message)),
                "the second typing in a one-text-row pane"
            );
        }

        #[test]
        fn a_body_folding_past_the_inline_limit_starts_at_the_pointer_rung() {
            for (name, body) in [
                ("4001 stored scalars", "é".repeat(4001)),
                (
                    "1001 controls folding to 4004 scalars",
                    "\u{1}".repeat(1001),
                ),
            ] {
                let message = record(&body);
                let pointer = pointer_preview_line(&message);
                assert_eq!(
                    canonical_preview_line(&message),
                    pointer,
                    "{name}: the canonical line carries the body pointer"
                );
                for rows in [
                    rows_for(&pointer, 80, 0),
                    rows_for(&pointer, 80, TRANSIENT),
                    60,
                ] {
                    assert_eq!(
                        selected(select(&message, 0, rows, 80), name),
                        (Rung::Pointer, pointer.clone()),
                        "{name}: {rows} rows"
                    );
                }
            }
        }

        #[test]
        fn the_plain_limit_bounds_every_rung_it_allows() {
            let body = words(100);
            let message = record(&body);
            let limit = |max: usize| move |literal: &str| literal.chars().count() <= max;
            assert_eq!(
                selected(
                    select_limited(&message, 0, 60, 120, &limit(300)),
                    "a 300-scalar limit"
                ),
                (Rung::Compact, longest_compact(&body, 300)),
                "a 300-scalar limit"
            );
            assert_eq!(
                selected(
                    select_limited(&message, 0, 60, 120, &limit(60)),
                    "a 60-scalar limit"
                ),
                (Rung::Cue, cue_preview_line(&message)),
                "a 60-scalar limit"
            );
            assert_eq!(
                selected(
                    select_limited(&message, 0, 60, 120, &limit(20)),
                    "a 20-scalar limit"
                ),
                (Rung::Minimal, minimal_preview_line(&message)),
                "a 20-scalar limit"
            );
        }

        #[test]
        fn a_plain_byte_limit_keeps_a_trailing_whitespace_escape_whole() {
            let stem = "x".repeat(100);
            let message = record(&format!("{stem}\u{3000}{}", " ".repeat(100)));
            let through_escape = compact(&format!("{stem}\\u{{3000}}"), 100);
            let before_escape = compact(&stem, 101);
            let byte_limit = through_escape.len();
            for (name, max, expected) in [
                ("the complete escape fits", byte_limit, through_escape),
                (
                    "one byte short cuts before the escape",
                    byte_limit - 1,
                    before_escape,
                ),
            ] {
                let result = select_limited(&message, 0, 60, 120, &|literal| literal.len() <= max);
                assert_eq!(selected(result, name), (Rung::Compact, expected), "{name}");
            }
        }

        #[test]
        fn the_excerpt_cut_keeps_each_fold_unit_whole_and_counts_stored_scalars() {
            for (name, unit, folded) in [("a CRLF", "\r\n", "⏎"), ("a control", "\x01", "\\x01")]
            {
                let body = format!("{}{unit}{}", "x".repeat(100), "y".repeat(300));
                let stored = body.chars().count();
                let message = record(&body);
                let inside = compact(
                    &format!("{}{folded}", "x".repeat(100)),
                    stored - 100 - unit.chars().count(),
                );
                let outside = compact(&"x".repeat(100), stored - 100);
                let fits = inside.chars().count();
                for (side, max, expected) in [
                    ("inside", fits, inside.clone()),
                    ("outside", fits - 1, outside),
                ] {
                    let allowed = move |literal: &str| literal.chars().count() <= max;
                    assert_eq!(
                        selected(
                            select_limited(&message, 0, 60, 200, &allowed),
                            &format!("{name} {side}")
                        ),
                        (Rung::Compact, expected),
                        "{name} {side} the excerpt"
                    );
                }
            }
        }

        #[test]
        fn selection_without_live_geometry_is_unavailable() {
            assert_eq!(
                select_rung(&record("body"), 0, None, LiteralFraming::Plain, &|_| true),
                RungSelection::ComposerGeometryUnavailable
            );
        }
    }
}
