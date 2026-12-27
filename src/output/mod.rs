pub(crate) use crate::output::text::*;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

pub(crate) mod json;
mod text;

#[derive(Clone, Copy)]
pub(crate) enum MemberInput<'a> {
    Prompt(&'a str),
    Exec(&'a str),
}

impl MemberInput<'_> {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Prompt(_) => "prompt",
            Self::Exec(_) => "native command",
        }
    }
}

pub(crate) struct MemberInputReceipt<'a> {
    pub(crate) member_id: i64,
    pub(crate) pane_id: &'a str,
    pub(crate) name: &'a str,
    pub(crate) coding_agent: &'a str,
    pub(crate) input: MemberInput<'a>,
    pub(crate) input_id: Option<i64>,
    pub(crate) delivery: &'a crate::broker::runtime::DeliveryProjection,
}

#[cfg(test)]
mod test_support {
    use super::{MemberInput, MemberInputReceipt};
    use crate::broker::runtime::DeliveryProjection;

    pub(super) fn receipt<'a>(
        input: MemberInput<'a>,
        id: i64,
        delivery: &'a DeliveryProjection,
    ) -> MemberInputReceipt<'a> {
        MemberInputReceipt {
            member_id: 7,
            pane_id: "%2",
            name: "worker",
            coding_agent: "codex",
            input,
            input_id: Some(id),
            delivery,
        }
    }
}

static ANSI_ESCAPE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").expect("the CSI pattern is valid"));

pub(crate) fn is_visually_blank(line: &str) -> bool {
    ANSI_ESCAPE_RE.replace_all(line, "").trim().is_empty()
}

pub(crate) fn strip_ansi(text: &str) -> String {
    let cleaned = ANSI_ESCAPE_RE.replace_all(text, "");
    cleaned
        .split('\n')
        .map(|line| {
            line.trim_end_matches('\r')
                .rsplit('\r')
                .next()
                .expect("rsplit yields a segment")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn format_json(data: &Value) -> String {
    serde_json::to_string(data).expect("a JSON value always serializes")
}

pub(crate) fn truncate_text(value: &str, limit: usize) -> String {
    match value.char_indices().nth(limit) {
        Some((byte, _)) => format!("{}…", &value[..byte]),
        None => value.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use crate::output::*;

    #[test]
    fn capture_cleanup_removes_csi_and_keeps_the_final_carriage_return_segment() {
        for (raw, expected) in [
            ("", ""),
            ("plain\ntext", "plain\ntext"),
            ("\x1b[31mred\x1b[0m", "red"),
            ("\x1b[38;5;196mX\x1b[0m", "X"),
            ("\x1b[2J\x1b[Hclear", "clear"),
            ("one\rONE\ntwo\rTWO", "ONE\nTWO"),
            ("a\rb\rc", "c"),
            ("\x1b[2Kspinner\rdone", "done"),
            ("\x1b]0;title\x07 done", "\x1b]0;title\x07 done"),
            ("one\r\ntwo\r\nthree", "one\ntwo\nthree"),
            ("row1\r\nrow2\r", "row1\nrow2"),
            ("row\r", "row"),
            ("row\r\r\n", "row\n"),
            ("spin\rDONE\r\nnext", "DONE\nnext"),
            ("kept\x1b[0m\r\n", "kept\n"),
        ] {
            assert_eq!(strip_ansi(raw), expected);
        }
        assert!(is_visually_blank("\x1b[31m \t\x1b[0m"));
        assert!(!is_visually_blank("\x1b[31mX\x1b[0m"));
    }
}
