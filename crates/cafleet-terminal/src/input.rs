pub const PASTE_START: &[u8] = b"\x1b[200~";
pub const PASTE_END: &[u8] = b"\x1b[201~";

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;
const CSI_PARAMETER_LIMIT: usize = 64;
const STRING_BODY_LIMIT: usize = 4096;
const MAX_INPUT_BYTES: usize = 2 + STRING_BODY_LIMIT + 2;
const X10_REPORT_BYTES: usize = 6;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputKind {
    Manual,
    Paste,
    Pointer { motion_only: bool },
    Reply,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PasteBoundary {
    Start,
    End,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PasteState {
    #[default]
    Outside,
    Opening {
        matched: usize,
    },
    Active,
}

#[derive(Debug)]
pub struct Resolved<'a> {
    pub bytes: &'a [u8],
    pub kind: InputKind,
}

#[derive(Debug)]
pub struct InputUpdate<'a> {
    pub resolved: Option<Resolved<'a>>,
    pub boundary: Option<PasteBoundary>,
}

#[derive(Clone, Copy, Default)]
enum State {
    #[default]
    Ground,
    Escape,
    Csi {
        intermediate: bool,
    },
    X10,
    StringBody {
        bell_terminated: bool,
    },
    StringEscape,
}

enum Step {
    Pending(State),
    Complete(InputKind),
    Invalid,
}

pub struct InputClassifier {
    bytes: [u8; MAX_INPUT_BYTES],
    length: usize,
    state: State,
    paste: PasteState,
    closing_matched: usize,
}

impl Default for InputClassifier {
    fn default() -> Self {
        Self {
            bytes: [0; MAX_INPUT_BYTES],
            length: 0,
            state: State::Ground,
            paste: PasteState::Outside,
            closing_matched: 0,
        }
    }
}

impl InputClassifier {
    pub fn push(&mut self, byte: u8) -> InputUpdate<'_> {
        let in_paste = self.paste == PasteState::Active;
        let boundary = self.advance_paste(byte);
        match self.state {
            State::Ground => self.length = 0,
            State::Escape => {
                self.bytes[0] = ESC;
                self.length = 1;
            }
            _ => {}
        }
        self.bytes[self.length] = byte;
        self.length += 1;
        let step = if in_paste {
            Step::Complete(InputKind::Paste)
        } else {
            self.protocol_step(byte)
        };
        let (state, resolved) = match step {
            Step::Pending(state) => (state, None),
            Step::Complete(kind) => (State::Ground, Some((kind, self.length))),
            Step::Invalid if byte == ESC => {
                (State::Escape, Some((InputKind::Manual, self.length - 1)))
            }
            Step::Invalid => (State::Ground, Some((InputKind::Manual, self.length))),
        };
        self.state = state;
        InputUpdate {
            resolved: resolved.map(|(kind, end)| Resolved {
                kind,
                bytes: &self.bytes[..end],
            }),
            boundary,
        }
    }

    pub fn flush(&mut self) -> Option<&[u8]> {
        match std::mem::take(&mut self.state) {
            State::Ground => None,
            State::Escape => Some(b"\x1b"),
            _ => Some(&self.bytes[..self.length]),
        }
    }

    pub fn has_pending_prefix(&self) -> bool {
        !matches!(self.state, State::Ground)
    }

    pub fn paste_state(&self) -> PasteState {
        self.paste
    }

    fn advance_paste(&mut self, byte: u8) -> Option<PasteBoundary> {
        if self.paste == PasteState::Active {
            self.closing_matched = delimiter_match(PASTE_END, self.closing_matched, byte);
            if self.closing_matched == PASTE_END.len() {
                self.closing_matched = 0;
                self.paste = PasteState::Outside;
                return Some(PasteBoundary::End);
            }
            return None;
        }
        let matched = match self.paste {
            PasteState::Opening { matched } => matched,
            PasteState::Outside => 0,
            PasteState::Active => unreachable!("active paste matches the closing delimiter"),
        };
        self.paste = match delimiter_match(PASTE_START, matched, byte) {
            0 => PasteState::Outside,
            count if count == PASTE_START.len() => PasteState::Active,
            matched => PasteState::Opening { matched },
        };
        (self.paste == PasteState::Active).then_some(PasteBoundary::Start)
    }

    fn protocol_step(&self, byte: u8) -> Step {
        match self.state {
            State::Ground if byte == ESC => Step::Pending(State::Escape),
            State::Ground => Step::Complete(InputKind::Manual),
            State::Escape => match byte {
                b'[' => Step::Pending(State::Csi {
                    intermediate: false,
                }),
                b']' | b'P' | b'_' => Step::Pending(State::StringBody {
                    bell_terminated: byte == b']',
                }),
                _ => Step::Invalid,
            },
            State::Csi { intermediate } => {
                let parameters = &self.bytes[2..self.length - 1];
                match byte {
                    0x20..=0x3f if parameters.len() == CSI_PARAMETER_LIMIT => Step::Invalid,
                    0x30..=0x3f if !intermediate => Step::Pending(self.state),
                    0x20..=0x2f => Step::Pending(State::Csi { intermediate: true }),
                    0x40..=0x7e => complete_csi(parameters, byte),
                    _ => Step::Invalid,
                }
            }
            State::X10 => match byte {
                0x20..=0xff if self.length == X10_REPORT_BYTES => {
                    Step::Complete(InputKind::Pointer {
                        motion_only: buttonless_motion(self.bytes[3] - 0x20),
                    })
                }
                0x20..=0xff => Step::Pending(State::X10),
                _ => Step::Invalid,
            },
            State::StringBody { bell_terminated } => match byte {
                0x20..=0x7e | 0x80..=0xff if self.length > 2 + STRING_BODY_LIMIT => Step::Invalid,
                0x20..=0x7e | 0x80..=0xff => Step::Pending(self.state),
                BEL if bell_terminated => Step::Complete(InputKind::Reply),
                ESC => Step::Pending(State::StringEscape),
                _ => Step::Invalid,
            },
            State::StringEscape if byte == b'\\' => Step::Complete(InputKind::Reply),
            State::StringEscape => Step::Invalid,
        }
    }
}

fn delimiter_match(delimiter: &[u8], matched: usize, byte: u8) -> usize {
    if byte == delimiter[matched] {
        matched + 1
    } else if byte == ESC {
        1
    } else {
        0
    }
}

fn complete_csi(parameters: &[u8], final_byte: u8) -> Step {
    if parameters.is_empty() && final_byte == b'M' {
        return Step::Pending(State::X10);
    }
    if matches!(final_byte, b'M' | b'm')
        && let Some(list) = parameters.strip_prefix(b"<")
        && parameter_count(list) == Some(3)
    {
        let code = list
            .split(|&byte| byte == b';')
            .next()
            .expect("three SGR parameters");
        let motion_only = final_byte == b'M'
            && std::str::from_utf8(code)
                .expect("validated decimal SGR parameter")
                .parse::<u8>()
                .is_ok_and(buttonless_motion);
        return Step::Complete(InputKind::Pointer { motion_only });
    }
    if is_csi_reply(parameters, final_byte) {
        return Step::Complete(InputKind::Reply);
    }
    Step::Complete(InputKind::Manual)
}

fn buttonless_motion(code: u8) -> bool {
    const MODIFIERS: u8 = 4 | 8 | 16;
    const MOTION: u8 = 32;
    const NO_BUTTON: u8 = 3;
    code & !MODIFIERS == (MOTION | NO_BUTTON)
}

fn is_csi_reply(parameters: &[u8], final_byte: u8) -> bool {
    let (marker, rest) = match parameters.split_first() {
        Some((&marker @ (b'?' | b'>'), rest)) => (Some(marker), rest),
        _ => (None, parameters),
    };
    let split = rest
        .iter()
        .position(|byte| (0x20..=0x2f).contains(byte))
        .unwrap_or(rest.len());
    let (list, intermediates) = rest.split_at(split);
    let arity = |min, max| parameter_count(list).is_some_and(|count| (min..=max).contains(&count));
    match (marker, intermediates, final_byte) {
        (None, b"", b'R') => arity(2, 2),
        (Some(b'?'), b"", b'R') => arity(2, 3),
        (None, b"", b'n') => list == b"0" || list == b"3",
        (Some(b'?'), b"", b'n') => arity(1, 4),
        (Some(b'?'), b"", b'c') => arity(1, 32),
        (Some(b'>'), b"", b'c') => arity(1, 4),
        (Some(b'?') | None, b"$", b'y') => arity(2, 2),
        (None, b"", b't') => arity(1, 3),
        (Some(b'?'), b"", b'u') => arity(1, 1),
        (None, b"", b'I' | b'O') => list.is_empty(),
        _ => false,
    }
}

/// Counts `;`-joined digit parameters, or `None` when any parameter is empty
/// or holds a non-digit byte.
fn parameter_count(list: &[u8]) -> Option<usize> {
    list.split(|&byte| byte == b';')
        .map(|parameter| !parameter.is_empty() && parameter.iter().all(u8::is_ascii_digit))
        .try_fold(0, |count, valid| valid.then_some(count + 1))
}

#[cfg(test)]
mod tests {
    use super::{InputClassifier, InputKind, PASTE_END, PASTE_START, PasteBoundary, PasteState};

    const POINTER_REPORTS: &[&[u8]] = &[
        b"\x1b[<0;10;20M",
        b"\x1b[<0;10;20m",
        b"\x1b[<35;120;40M",
        b"\x1b[<64;5;5M",
        b"\x1b[<65;5;5M",
        b"\x1b[M !!",
        b"\x1b[M\xff\x80\x7f",
    ];

    #[test]
    fn flush_resolves_a_partial_reply_without_erasing_paste_delimiter_progress() {
        for split in 1..PASTE_START.len() {
            let mut classifier = InputClassifier::default();
            assert!(matches!(classifier.paste_state(), PasteState::Outside));
            for (index, &byte) in PASTE_START[..split].iter().enumerate() {
                let update = classifier.push(byte);
                assert!(update.resolved.is_none(), "split={split}, index={index}");
                assert!(update.boundary.is_none(), "split={split}, index={index}");
                assert!(
                    matches!(classifier.paste_state(), PasteState::Opening { matched } if matched == index + 1)
                );
            }
            assert!(classifier.has_pending_prefix(), "split={split}");
            assert_eq!(
                classifier.flush(),
                Some(&PASTE_START[..split]),
                "split={split}"
            );
            assert!(!classifier.has_pending_prefix(), "split={split}");
            assert!(
                matches!(classifier.paste_state(), PasteState::Opening { matched } if matched == split)
            );
            assert!(classifier.flush().is_none(), "split={split}");

            for (offset, &byte) in PASTE_START[split..].iter().enumerate() {
                let update = classifier.push(byte);
                let resolved = update
                    .resolved
                    .expect("the flushed opener suffix resolves immediately");
                assert!(
                    matches!(resolved.kind, InputKind::Manual),
                    "split={split}, offset={offset}"
                );
                assert_eq!(resolved.bytes, [byte], "split={split}, offset={offset}");
                assert_eq!(
                    matches!(update.boundary, Some(PasteBoundary::Start)),
                    split + offset + 1 == PASTE_START.len(),
                    "split={split}, offset={offset}"
                );
            }
            assert!(matches!(classifier.paste_state(), PasteState::Active));

            let paste = [b"\x1b[I\r".as_slice(), PASTE_END].concat();
            for (offset, &byte) in paste.iter().enumerate() {
                let update = classifier.push(byte);
                let resolved = update.resolved.expect("active paste resolves every byte");
                assert!(
                    matches!(resolved.kind, InputKind::Paste),
                    "split={split}, offset={offset}"
                );
                assert_eq!(resolved.bytes, [byte], "split={split}, offset={offset}");
                assert_eq!(
                    matches!(update.boundary, Some(PasteBoundary::End)),
                    offset + 1 == paste.len(),
                    "split={split}, offset={offset}"
                );
                assert!(
                    !classifier.has_pending_prefix(),
                    "split={split}, offset={offset}"
                );
                assert!(
                    classifier.flush().is_none(),
                    "split={split}, offset={offset}"
                );
            }
            assert!(matches!(classifier.paste_state(), PasteState::Outside));
            for byte in b"\x1b[" {
                assert!(classifier.push(*byte).resolved.is_none(), "split={split}");
            }
            let update = classifier.push(b'I');
            let resolved = update.resolved.expect("a focus reply follows the paste");
            assert!(matches!(resolved.kind, InputKind::Reply), "split={split}");
            assert_eq!(resolved.bytes, b"\x1b[I", "split={split}");
        }
    }

    #[test]
    fn malformed_continuations_release_the_prefix_at_the_recovery_byte() {
        for (name, prefix, invalid) in [
            ("CSI control", b"\x1b[1;".as_slice(), b'\r'),
            ("X10 control", b"\x1b[M !".as_slice(), b'\r'),
            ("DCS bell", b"\x1bPbody".as_slice(), b'\x07'),
            ("OSC string escape", b"\x1b]body\x1b".as_slice(), b'x'),
            ("new Escape", b"\x1b[1;".as_slice(), b'\x1b'),
        ] {
            let mut classifier = InputClassifier::default();
            for &byte in prefix {
                assert!(classifier.push(byte).resolved.is_none(), "{name}");
            }
            let resolved = classifier
                .push(invalid)
                .resolved
                .expect("the prefix resolves");
            assert!(matches!(resolved.kind, InputKind::Manual), "{name}");
            let mut manual = prefix.to_vec();
            if invalid != b'\x1b' {
                manual.push(invalid);
            }
            assert_eq!(resolved.bytes, manual, "{name}");
            assert_eq!(
                classifier.has_pending_prefix(),
                invalid == b'\x1b',
                "{name}"
            );
            let fresh_escape = classifier.flush();
            assert_eq!(
                fresh_escape,
                (invalid == b'\x1b').then_some(b"\x1b".as_slice()),
                "{name}"
            );
            assert!(!classifier.has_pending_prefix(), "{name}");
        }
    }

    #[test]
    fn complete_pointer_reports_classify_motion_after_clearing_modifiers() {
        for (report, motion) in [
            (b"\x1b[MCAA".as_slice(), true),
            (b"\x1b[M_AA".as_slice(), true),
            (b"\x1b[M@AA".as_slice(), false),
            (b"\x1b[<35;10;20M".as_slice(), true),
            (b"\x1b[<63;10;20M".as_slice(), true),
            (b"\x1b[<63;10;20m".as_slice(), false),
            (b"\x1b[<291;10;20M".as_slice(), false),
        ] {
            let (&last, prefix) = report.split_last().unwrap();
            let mut classifier = InputClassifier::default();
            for (index, &byte) in prefix.iter().enumerate() {
                assert!(
                    classifier.push(byte).resolved.is_none(),
                    "{report:?} index={index}"
                );
                assert!(classifier.has_pending_prefix(), "{report:?} index={index}");
            }
            let resolved = classifier
                .push(last)
                .resolved
                .expect("the last byte completes the report");
            assert!(
                matches!(resolved.kind, InputKind::Pointer { motion_only } if motion_only == motion),
                "{report:?}"
            );
            assert_eq!(resolved.bytes, report, "{report:?}");
            assert!(!classifier.has_pending_prefix(), "{report:?}");
        }
    }

    #[test]
    fn flush_returns_every_partial_x10_prefix_once() {
        let report = b"\x1b[M !!";
        for split in 1..report.len() {
            let mut classifier = InputClassifier::default();
            for &byte in &report[..split] {
                assert!(classifier.push(byte).resolved.is_none(), "split={split}");
            }
            assert_eq!(classifier.flush(), Some(&report[..split]), "split={split}");
            assert!(!classifier.has_pending_prefix(), "split={split}");
            assert!(classifier.flush().is_none(), "split={split}");
        }
    }

    #[test]
    fn x10_accepts_each_payload_position_from_space_through_ff() {
        for position in 3..6 {
            for byte in 0x20..=0xff {
                let mut report = *b"\x1b[M !!";
                report[position] = byte;
                let mut classifier = InputClassifier::default();
                for &prefix in &report[..5] {
                    assert!(
                        classifier.push(prefix).resolved.is_none(),
                        "{position}: {byte:#04x}"
                    );
                }
                let resolved = classifier
                    .push(report[5])
                    .resolved
                    .expect("the last byte completes X10");
                assert!(
                    matches!(resolved.kind, InputKind::Pointer { .. }),
                    "{position}: {byte:#04x}"
                );
                assert_eq!(resolved.bytes, report, "{position}: {byte:#04x}");
            }
        }
    }

    #[test]
    fn the_first_byte_past_each_prefix_limit_releases_the_whole_run() {
        for (name, start, body, limit) in [
            ("CSI", b"\x1b[".as_slice(), b'1', 64),
            ("OSC", b"\x1b]".as_slice(), b'x', 4096),
            ("DCS", b"\x1bP".as_slice(), b'x', 4096),
            ("APC", b"\x1b_".as_slice(), b'x', 4096),
        ] {
            let mut classifier = InputClassifier::default();
            let mut expected = start.to_vec();
            expected.extend(std::iter::repeat_n(body, limit));
            for &byte in &expected {
                assert!(classifier.push(byte).resolved.is_none(), "{name}");
            }
            assert!(classifier.has_pending_prefix(), "{name}");
            expected.push(body);
            let resolved = classifier
                .push(body)
                .resolved
                .expect("the prefix reached its limit");
            assert!(matches!(resolved.kind, InputKind::Manual), "{name}");
            assert_eq!(resolved.bytes, expected, "{name}");
            assert!(!classifier.has_pending_prefix(), "{name}");
        }
    }

    mod allowlist {
        use super::*;

        const CSI_PARAMETER_LIMIT: usize = 64;
        const STRING_BODY_LIMIT: usize = 4096;

        #[derive(Clone, Copy, Debug)]
        enum Expected {
            Reply,
            Manual,
            Pointer,
            Counts { manual: usize, pointer: usize },
        }

        use Expected::Counts;
        use Expected::Manual;
        use Expected::Pointer;
        use Expected::Reply;

        struct OneRead {
            name: &'static str,
            inputs: &'static [&'static [u8]],
            classified: Expected,
        }

        const ONE_READS: &[OneRead] = &[
            OneRead {
                name: "cursor position reports are replies",
                inputs: &[
                    b"\x1b[24;80R",
                    b"\x1b[1;1R",
                    b"\x1b[?24;80R",
                    b"\x1b[?24;80;1R",
                ],
                classified: Reply,
            },
            OneRead {
                name: "a modified F3 collides with a cursor position report",
                inputs: &[b"\x1b[1;5R"],
                classified: Reply,
            },
            OneRead {
                name: "device status reports are replies",
                inputs: &[
                    b"\x1b[0n",
                    b"\x1b[3n",
                    b"\x1b[?1n",
                    b"\x1b[?997;1n",
                    b"\x1b[?1;2;3;4n",
                ],
                classified: Reply,
            },
            OneRead {
                name: "device attribute reports are replies",
                inputs: &[
                    b"\x1b[?1;2c",
                    b"\x1b[?62;22c",
                    b"\x1b[>0c",
                    b"\x1b[>1;10;0c",
                    b"\x1b[>41;380;0;1c",
                ],
                classified: Reply,
            },
            OneRead {
                name: "mode reports are replies",
                inputs: &[b"\x1b[?1004;1$y", b"\x1b[?2026;2$y", b"\x1b[4;2$y"],
                classified: Reply,
            },
            OneRead {
                name: "window reports are replies",
                inputs: &[b"\x1b[1t", b"\x1b[2t", b"\x1b[4;600;800t", b"\x1b[8;24;80t"],
                classified: Reply,
            },
            OneRead {
                name: "the kitty keyboard flags report is a reply",
                inputs: &[b"\x1b[?1u", b"\x1b[?31u"],
                classified: Reply,
            },
            OneRead {
                name: "focus events are replies",
                inputs: &[b"\x1b[I", b"\x1b[O"],
                classified: Reply,
            },
            OneRead {
                name: "OSC replies terminate with BEL or ST",
                inputs: &[
                    b"\x1b]11;rgb:0000/0000/0000\x07",
                    b"\x1b]10;rgb:ffff/ffff/ffff\x1b\\",
                    b"\x1b]4;1;rgb:cdcd/0000/0000\x1b\\",
                ],
                classified: Reply,
            },
            OneRead {
                name: "an OSC body accepts bytes at or above 0x80",
                inputs: &["\x1b]2;caf\u{e9}\x07".as_bytes()],
                classified: Reply,
            },
            OneRead {
                name: "DCS replies terminate with ST",
                inputs: &[
                    b"\x1bP>|XTerm(380)\x1b\\",
                    b"\x1bP1+r544e=787465726d\x1b\\",
                    b"\x1bP1$r0m\x1b\\",
                    b"\x1bP!|00000000\x1b\\",
                ],
                classified: Reply,
            },
            OneRead {
                name: "APC replies terminate with ST",
                inputs: &[
                    b"\x1b_Gi=31;OK\x1b\\",
                    b"\x1b_Gi=1;ENOENT:file not found\x1b\\",
                ],
                classified: Reply,
            },
            OneRead {
                name: "a burst of replies counts zero",
                inputs: &[
                    b"\x1b[I\x1b]11;rgb:0000/0000/0000\x07\x1b[24;80R\x1b[O\x1bP>|XTerm(380)\x1b\\",
                ],
                classified: Reply,
            },
            OneRead {
                name: "a window report with four parameters is manual",
                inputs: &[b"\x1b[8;24;80;1t"],
                classified: Manual,
            },
            OneRead {
                name: "a cursor position report with one parameter is manual",
                inputs: &[b"\x1b[5R", b"\x1b[?5R", b"\x1b[?1;2;3;4R"],
                classified: Manual,
            },
            OneRead {
                name: "empty parameters are manual",
                inputs: &[
                    b"\x1b[8;t",
                    b"\x1b[;24R",
                    b"\x1b[24;;80R",
                    b"\x1b[?n",
                    b"\x1b[?c",
                ],
                classified: Manual,
            },
            OneRead {
                name: "device status outside its forms is manual",
                inputs: &[b"\x1b[1n", b"\x1b[5n", b"\x1b[?1;2;3;4;5n"],
                classified: Manual,
            },
            OneRead {
                name: "device attributes outside their arity are manual",
                inputs: &[b"\x1b[>1;2;3;4;5c", b"\x1b[1c"],
                classified: Manual,
            },
            OneRead {
                name: "mode reports outside their arity are manual",
                inputs: &[b"\x1b[?1$y", b"\x1b[?1;2;3$y", b"\x1b[4$y"],
                classified: Manual,
            },
            OneRead {
                name: "kitty flags with more than one parameter are manual",
                inputs: &[b"\x1b[?1;2u"],
                classified: Manual,
            },
            OneRead {
                name: "focus with parameters or intermediates is manual",
                inputs: &[b"\x1b[1I", b"\x1b[?I", b"\x1b[ O"],
                classified: Manual,
            },
            OneRead {
                name: "an unlisted intermediate is manual",
                inputs: &[b"\x1b[1;1 R", b"\x1b[1$t"],
                classified: Manual,
            },
            OneRead {
                name: "text and C0 controls are manual immediately",
                inputs: &[
                    b"hello",
                    "caf\u{e9} \u{65e5}\u{672c}".as_bytes(),
                    b"\r",
                    b"\t",
                    b"\x03",
                    b"\x7f",
                    b"\x07",
                ],
                classified: Manual,
            },
            OneRead {
                name: "cursor and function keys are manual",
                inputs: &[
                    b"\x1b[A",
                    b"\x1b[1;5C",
                    b"\x1b[3~",
                    b"\x1b[15;2~",
                    b"\x1b[Z",
                ],
                classified: Manual,
            },
            OneRead {
                name: "kitty key events are manual",
                inputs: &[b"\x1b[97u", b"\x1b[97;5u", b"\x1b[97;5;97u"],
                classified: Manual,
            },
            OneRead {
                name: "SS3 and alt-modified keys are manual",
                inputs: &[b"\x1bOP", b"\x1bOA", b"\x1ba", b"\x1bx", b"\x1b\r"],
                classified: Manual,
            },
            OneRead {
                name: "SOS and PM strings are manual",
                inputs: &[b"\x1bXhello\x1b\\", b"\x1b^hi\x1b\\"],
                classified: Manual,
            },
            OneRead {
                name: "eight-bit C1 bytes are manual",
                inputs: &[&[0x9b], &[0x9d], &[0x90], &[0x9f], b"\x9b1;1R", b"\x9bI"],
                classified: Manual,
            },
            OneRead {
                name: "a mixed read counts only the text around a reply",
                inputs: &[b"ab\x1b[Icd"],
                classified: Counts {
                    manual: 4,
                    pointer: 0,
                },
            },
            OneRead {
                name: "a bracketed paste counts every byte including reply forms",
                inputs: &[b"\x1b[200~\x1b[1;1R\x1b[Ipasted\x1b]11;x\x07\x1b[201~"],
                classified: Manual,
            },
            OneRead {
                name: "an escape inside CSI restarts a reply",
                inputs: &[b"\x1b[1;\x1b[I"],
                classified: Counts {
                    manual: 4,
                    pointer: 0,
                },
            },
            OneRead {
                name: "an escape before a reply counts one",
                inputs: &[b"\x1b\x1b[I"],
                classified: Counts {
                    manual: 1,
                    pointer: 0,
                },
            },
            OneRead {
                name: "a control byte inside CSI counts the prefix and the byte",
                inputs: &[
                    &[0x1b, b'[', b'1', 0x18],
                    &[0x1b, b'[', b'1', 0x1a],
                    &[0x1b, b'[', b'1', 0x00],
                    &[0x1b, b'[', b'1', 0x03],
                    &[0x1b, b'[', b'1', 0x07],
                    &[0x1b, b'[', b'1', 0x0d],
                    &[0x1b, b'[', b'1', 0x7f],
                    &[0x1b, b'[', b'1', 0x80],
                    &[0x1b, b'[', b'1', 0xc3],
                    &[0x1b, b'[', b'1', 0xff],
                ],
                classified: Counts {
                    manual: 4,
                    pointer: 0,
                },
            },
            OneRead {
                name: "a control byte inside CSI is followed by classification from ground",
                inputs: &[b"\x1b[1\x18\x1b[I"],
                classified: Counts {
                    manual: 4,
                    pointer: 0,
                },
            },
            OneRead {
                name: "a parameter byte after an intermediate is manual",
                inputs: &[b"\x1b[1$1y"],
                classified: Manual,
            },
            OneRead {
                name: "BEL inside DCS or APC is manual",
                inputs: &[b"\x1bP1$r\x07", b"\x1b_Gi=1\x07"],
                classified: Manual,
            },
            OneRead {
                name: "BEL inside DCS resolves before a following reply",
                inputs: &[b"\x1bP1$r\x07\x1b[I"],
                classified: Counts {
                    manual: 6,
                    pointer: 0,
                },
            },
            OneRead {
                name: "an escape without backslash inside OSC is manual",
                inputs: &[b"\x1b]11;x\x1ba", b"\x1b]1\x1b[I"],
                classified: Manual,
            },
            OneRead {
                name: "an escape without backslash inside OSC reclassifies the next byte",
                inputs: &[b"\x1b]1\x1b\x1b[I"],
                classified: Counts {
                    manual: 4,
                    pointer: 0,
                },
            },
            OneRead {
                name: "an escape without backslash inside DCS or APC is manual",
                inputs: &[b"\x1bP1$r\x1bq", b"\x1b_G\x1bq"],
                classified: Manual,
            },
            OneRead {
                name: "a control byte inside a string body is manual",
                inputs: &[b"\x1b]11;x\x18", b"\x1bP1\r"],
                classified: Manual,
            },
            OneRead {
                name: "an escape with an invalid continuation counts both bytes",
                inputs: &[b"\x1b1", b"\x1b\x7f"],
                classified: Manual,
            },
            OneRead {
                name: "pointer reports classify every byte as pointer input",
                inputs: POINTER_REPORTS,
                classified: Pointer,
            },
            OneRead {
                name: "an X10 report consumes exactly three payload bytes",
                inputs: &[b"\x1b[M !!xy\x1b[I"],
                classified: Counts {
                    manual: 2,
                    pointer: 6,
                },
            },
            OneRead {
                name: "an SGR report requires exactly three numeric parameters",
                inputs: &[
                    b"\x1b[<0;10M",
                    b"\x1b[<0;10;20;30M",
                    b"\x1b[<;10;20M",
                    b"\x1b[<0;;20m",
                    b"\x1b[<0;10;m",
                    b"\x1b[<0:10:20M",
                    b"\x1b[<0;10;20 M",
                    b"\x1b[?0;10;20M",
                    b"\x1b[0;10;20M",
                    b"\x1b[<0;10;20R",
                ],
                classified: Manual,
            },
            OneRead {
                name: "an X10 report requires a parameterless CSI without intermediates",
                inputs: &[b"\x1b[1M !!", b"\x1b[?M !!", b"\x1b[ M !!", b"\x1b[1 M !!"],
                classified: Manual,
            },
            OneRead {
                name: "an invalid escape inside an X10 report restarts the reply classifier",
                inputs: &[b"\x1b[M \x1b[I"],
                classified: Counts {
                    manual: 4,
                    pointer: 0,
                },
            },
            OneRead {
                name: "mixed keyboard, reports and replies keep independent counts",
                inputs: &[b"ab\x1b[<0;10;20M\x1b[I\x1b[M !!cd\x1b[24;80R"],
                classified: Counts {
                    manual: 4,
                    pointer: 17,
                },
            },
        ];

        struct BuiltRead {
            name: &'static str,
            input: fn() -> Vec<u8>,
            classified: Expected,
        }

        const BUILT_READS: &[BuiltRead] = &[
            BuiltRead {
                name: "primary device attributes accept thirty-two parameters",
                input: || {
                    let reply = format!("\x1b[?{}c", ["1"; 32].join(";"));
                    assert_eq!(
                        reply.len() - 3,
                        CSI_PARAMETER_LIMIT,
                        "the private marker and 32 parameters fill the CSI parameter limit exactly"
                    );
                    reply.into_bytes()
                },
                classified: Reply,
            },
            BuiltRead {
                name: "a string body at the limit is a reply",
                input: || {
                    let mut reply = b"\x1b]".to_vec();
                    reply.extend(std::iter::repeat_n(b'x', STRING_BODY_LIMIT));
                    reply.push(0x07);
                    reply
                },
                classified: Reply,
            },
            BuiltRead {
                name: "an OSC 52 clipboard read over the limit counts every byte",
                input: || {
                    let mut input = b"\x1b]52;c;".to_vec();
                    input.extend(std::iter::repeat_n(b'A', STRING_BODY_LIMIT));
                    input.push(0x07);
                    input
                },
                classified: Manual,
            },
            BuiltRead {
                name: "a DCS body over the limit counts every byte",
                input: || {
                    let mut input = b"\x1bP".to_vec();
                    input.extend(std::iter::repeat_n(b'x', STRING_BODY_LIMIT + 1));
                    input.extend(b"\x1b\\");
                    input
                },
                classified: Manual,
            },
            BuiltRead {
                name: "an APC body over the limit counts every byte",
                input: || {
                    let mut input = b"\x1b_".to_vec();
                    input.extend(std::iter::repeat_n(b'x', STRING_BODY_LIMIT + 1));
                    input.extend(b"\x1b\\");
                    input
                },
                classified: Manual,
            },
        ];

        fn assert_classification(name: &str, input: &[u8], expected: Expected) {
            let (expected_human, expected_pointer) = match expected {
                Reply => (0, 0),
                Manual => (input.len(), 0),
                Pointer => (0, input.len()),
                Counts { manual, pointer } => (manual, pointer),
            };
            let mut classifier = InputClassifier::default();
            let mut accounted = 0;
            let mut human = 0;
            let mut pointer = 0;
            for &byte in input {
                if let Some(resolved) = classifier.push(byte).resolved {
                    let end = accounted + resolved.bytes.len();
                    assert_eq!(resolved.bytes, &input[accounted..end], "{name}");
                    accounted = end;
                    match resolved.kind {
                        InputKind::Manual | InputKind::Paste => human += resolved.bytes.len(),
                        InputKind::Pointer { .. } => pointer += resolved.bytes.len(),
                        InputKind::Reply => {}
                    }
                }
            }
            assert_eq!(accounted, input.len(), "{name}");
            assert_eq!(
                (human, pointer),
                (expected_human, expected_pointer),
                "{name}"
            );
            assert!(!classifier.has_pending_prefix(), "{name}");
            assert!(classifier.flush().is_none(), "{name}");
        }

        #[test]
        fn complete_inputs_resolve_every_byte_in_stream_order() {
            for case in ONE_READS {
                for input in case.inputs {
                    assert_classification(case.name, input, case.classified);
                }
            }
            for case in BUILT_READS {
                assert_classification(case.name, &(case.input)(), case.classified);
            }
        }
    }
}
