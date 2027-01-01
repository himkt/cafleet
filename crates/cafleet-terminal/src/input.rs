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
    use super::InputKind::{Manual, Paste, Pointer, Reply};
    use super::{InputClassifier, InputKind, PasteBoundary, PasteState};

    #[test]
    #[ignore = "explicit differential input replay entry"]
    fn go_input_peer() {
        use std::fmt::Write as _;
        use std::io::Write as _;

        let operations = std::env::var_os("CAFLEET_INPUT_TRACE_INPUT").expect("input trace path");
        let output = std::env::var_os("CAFLEET_INPUT_TRACE_OUTPUT").expect("new trace output path");
        let operations = std::fs::read(operations).expect("read input trace operations");
        let mut operations = operations.into_iter();
        let mut input = InputClassifier::default();
        let mut trace = String::new();
        while let Some(operation) = operations.next() {
            match operation {
                b'p' => {
                    let byte = operations.next().expect("push operation byte");
                    let update = input.push(byte);
                    let boundary = match update.boundary {
                        None => "none",
                        Some(PasteBoundary::Start) => "start",
                        Some(PasteBoundary::End) => "end",
                    };
                    write!(trace, "push {byte:02x} {boundary} ").unwrap();
                    if let Some(resolved) = update.resolved {
                        let (kind, motion_only) = match resolved.kind {
                            Manual => ("manual", false),
                            Paste => ("paste", false),
                            Pointer { motion_only } => ("pointer", motion_only),
                            Reply => ("reply", false),
                        };
                        write!(trace, "{kind} {motion_only} ").unwrap();
                        trace_input_bytes(&mut trace, Some(resolved.bytes));
                    } else {
                        trace.push_str("unresolved");
                    }
                }
                b'f' => {
                    trace.push_str("flush ");
                    trace_input_bytes(&mut trace, input.flush());
                }
                _ => panic!("unknown input trace operation {operation:02x}"),
            }
            let (phase, matched) = match input.paste_state() {
                PasteState::Outside => ("outside", 0),
                PasteState::Opening { matched } => ("opening", matched),
                PasteState::Active => ("active", 0),
            };
            writeln!(trace, " {} {phase} {matched}", input.has_pending_prefix()).unwrap();
        }
        let mut output = std::fs::File::create_new(output).expect("create input trace output");
        output
            .write_all(trace.as_bytes())
            .expect("write input trace");
    }

    fn trace_input_bytes(trace: &mut String, bytes: Option<&[u8]>) {
        use std::fmt::Write as _;

        match bytes {
            Some(bytes) => {
                for byte in bytes {
                    write!(trace, "{byte:02x}").unwrap();
                }
            }
            None => trace.push_str("none"),
        }
    }

    fn pending(input: &mut InputClassifier, case: &str, bytes: &[u8]) {
        for &byte in bytes {
            let update = input.push(byte);
            assert!(update.resolved.is_none(), "{case}");
            assert!(update.boundary.is_none(), "{case}");
            assert!(input.has_pending_prefix(), "{case}");
        }
    }

    fn resolves(input: &mut InputClassifier, case: &str, bytes: &[u8], kind: InputKind) {
        let (&last, prefix) = bytes.split_last().unwrap();
        pending(input, case, prefix);
        let update = input.push(last);
        let result = update.resolved.expect(case);
        assert_eq!((result.kind, result.bytes), (kind, bytes), "{case}");
        assert_eq!(update.boundary, None, "{case}");
        assert!(!input.has_pending_prefix(), "{case}");
    }

    #[test]
    fn flushed_opener_resumes_paste_until_the_closing_delimiter() {
        let mut input = InputClassifier::default();
        pending(&mut input, "opening", b"\x1b[20");
        assert_eq!(input.flush(), Some(b"\x1b[20".as_slice()));
        assert!(!input.has_pending_prefix());
        assert_eq!(input.paste_state(), PasteState::Opening { matched: 4 });
        assert_eq!(input.flush(), None);

        let cases = [
            ("open", b"0~".as_slice(), Manual, PasteBoundary::Start),
            ("paste", b"\x1b[I\x1b[201~", Paste, PasteBoundary::End),
        ];
        for (case, bytes, kind, boundary) in cases {
            for (index, &byte) in bytes.iter().enumerate() {
                let update = input.push(byte);
                let result = update.resolved.expect(case);
                assert_eq!(result.kind, kind, "{case}");
                assert_eq!(result.bytes, [byte], "{case}");
                let expected = (index + 1 == bytes.len()).then_some(boundary);
                assert_eq!(update.boundary, expected, "{case}");
                assert!(!input.has_pending_prefix(), "{case}");
            }
            let active = input.paste_state() == PasteState::Active;
            assert_eq!(active, boundary == PasteBoundary::Start, "{case}");
        }
        resolves(&mut input, "after paste", b"\x1b[I", Reply);
    }

    #[test]
    fn the_first_byte_past_each_prefix_limit_releases_the_whole_run() {
        let mut input = InputClassifier::default();
        let csi = format!("\x1b[?{}", ["1"; 32].join(";"));
        let osc = format!("\x1b]{}", "x".repeat(4096));
        let cases = [
            ("64 CSI bytes", format!("{csi}c"), Reply),
            ("CSI excess", format!("{csi}1"), Manual),
            ("4096 OSC bytes", format!("{osc}\x1b\\"), Reply),
            ("OSC excess", format!("{osc}x"), Manual),
        ];
        for (case, bytes, kind) in cases {
            resolves(&mut input, case, bytes.as_bytes(), kind);
        }
    }

    #[test]
    fn complete_inputs_resolve_every_byte_in_stream_order() {
        let motion = Pointer { motion_only: true };
        let activity = Pointer { motion_only: false };
        let cases: &[(&str, &[u8], InputKind)] = &[
            ("modified F3", b"\x1b[1;5R", Reply),
            ("private cursor", b"\x1b[?24;80;1R", Reply),
            ("device ready", b"\x1b[0n", Reply),
            ("device malfunction", b"\x1b[3n", Reply),
            ("private status", b"\x1b[?997;1n", Reply),
            ("secondary attributes", b"\x1b[>1;10;0c", Reply),
            ("mode", b"\x1b[4;2$y", Reply),
            ("private mode", b"\x1b[?1004;1$y", Reply),
            ("window", b"\x1b[8;24;80t", Reply),
            ("keyboard flags", b"\x1b[?31u", Reply),
            ("focus in", b"\x1b[I", Reply),
            ("focus out", b"\x1b[O", Reply),
            ("OSC bell", b"\x1b]2;\x80\x07", Reply),
            ("DCS", b"\x1bP>|XTerm(380)\x1b\\", Reply),
            ("APC", b"\x1b_Gi=31;OK\x1b\\", Reply),
            ("wrong marker", b"\x1b[>1;2R", Manual),
            ("extra field", b"\x1b[8;24;80;1t", Manual),
            ("empty field", b"\x1b[;24R", Manual),
            ("intermediate", b"\x1b[1;2 R", Manual),
            ("invalid status", b"\x1b[1n", Manual),
            ("DCS bell", b"\x1bP1$r\x07", Manual),
            ("invalid ST", b"\x1b]1\x1ba", Manual),
            ("keyboard event", b"\x1b[97u", Manual),
            ("arrow", b"\x1b[A", Manual),
            ("C1", b"\x9b", Manual),
            ("CSI control", b"\x1b[1\r", Manual),
            ("X10 bounds", b"\x1b[M \x80\xff", activity),
            ("X10 motion", b"\x1b[M_AA", motion),
            ("X10 control", b"\x1b[M !\x1f", Manual),
            ("SGR motion", b"\x1b[<63;10;20M", motion),
            ("SGR release", b"\x1b[<63;10;20m", activity),
            ("oversized code", b"\x1b[<291;10;20M", activity),
            ("missing coordinate", b"\x1b[<0;10M", Manual),
        ];
        let mut input = InputClassifier::default();
        for &(case, bytes, kind) in cases {
            resolves(&mut input, case, bytes, kind);
        }
        pending(&mut input, "restart", b"\x1b[1;");
        let prefix = input.push(0x1b).resolved.unwrap();
        assert_eq!(prefix.kind, Manual);
        assert_eq!(prefix.bytes, b"\x1b[1;");
        assert!(input.has_pending_prefix());
        pending(&mut input, "restarted CSI", b"[");
        let focus = input.push(b'I').resolved.unwrap();
        assert_eq!(focus.kind, Reply);
        assert_eq!(focus.bytes, b"\x1b[I");
        assert!(!input.has_pending_prefix());
    }
}
