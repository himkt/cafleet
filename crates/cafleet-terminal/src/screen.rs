//! Incremental VT screen modeling with borrowed views and owned snapshots.
//!
//! ```
//! use cafleet_terminal::{Size, screen::ScreenModel};
//! use std::ops::ControlFlow;
//!
//! let mut model = ScreenModel::new(Size { rows: 24, cols: 80 })?;
//! let bytes = b"ready\r\n";
//! let result = model.feed_observed(bytes, |view, _| {
//!     if view.contents() == "ready" {
//!         ControlFlow::Break(view.snapshot())
//!     } else {
//!         ControlFlow::Continue(())
//!     }
//! });
//! if let ControlFlow::Break((end, matched)) = result {
//!     assert_eq!(matched.view().cursor_position(), (0, 5));
//!     model.feed(&bytes[end..]);
//! }
//! # Ok::<(), cafleet_terminal::InvalidSize>(())
//! ```

use std::num::NonZeroU16;
use std::ops::ControlFlow;

use crate::{InvalidSize, Size};

type TitleHandler = Box<dyn FnMut(&[u8]) + Send>;

struct Callbacks(TitleHandler);

impl vt100::Callbacks for Callbacks {
    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        (self.0)(title);
    }
}

#[derive(Default)]
struct ScreenControls {
    insert_cells: bool,
    synchronized_output: bool,
}

impl vte::Perform for ScreenControls {
    fn csi_dispatch(
        &mut self,
        params: &vte::Params,
        intermediates: &[u8],
        ignore: bool,
        action: char,
    ) {
        self.insert_cells = intermediates.is_empty() && action == '@';
        if !ignore
            && intermediates == b"?"
            && matches!(action, 'h' | 'l')
            && params.iter().any(|p| p == [2026])
        {
            self.synchronized_output = action == 'h';
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if !ignore && intermediates.is_empty() && byte == b'c' {
            self.synchronized_output = false;
        }
    }

    fn terminated(&self) -> bool {
        self.insert_cells
    }
}

pub struct ScreenModel {
    parser: vt100::Parser<Callbacks>,
    sequences: vte::Parser,
    controls: ScreenControls,
}

impl ScreenModel {
    pub fn new(size: Size) -> Result<Self, InvalidSize> {
        Self::with_title_handler(size, |_| {})
    }

    pub fn with_title_handler(
        size: Size,
        handler: impl FnMut(&[u8]) + Send + 'static,
    ) -> Result<Self, InvalidSize> {
        let (rows, cols) = grid_size(size)?;
        Ok(Self {
            parser: vt100::Parser::new_with_callbacks(rows, cols, 0, Callbacks(Box::new(handler))),
            sequences: vte::Parser::new(),
            controls: ScreenControls::default(),
        })
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        // vte 0.15 can skip valid text after a split scalar if its partial UTF-8
        // buffer also takes in the start of a later scalar.
        let continuation_bytes = bytes
            .iter()
            .take(3)
            .take_while(|&&byte| matches!(byte, 0x80..=0xbf))
            .count();
        for byte in &bytes[..continuation_bytes] {
            self.process(std::slice::from_ref(byte));
        }
        self.process(&bytes[continuation_bytes..]);
    }

    fn process(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let consumed = self
                .sequences
                .advance_until_terminated(&mut self.controls, bytes);
            let (chunk, rest) = bytes.split_at(consumed);
            self.parser.process(chunk);
            bytes = rest;
            if std::mem::take(&mut self.controls.insert_cells) {
                let screen = self.view();
                let (row, col) = screen.cursor_position();
                if screen
                    .cell(row, col)
                    .is_some_and(|cell| cell.is_wide_continuation())
                {
                    // vt100 marks the first inserted blank as a continuation. Deleting
                    // and reinserting it clears the cut pair and restores the suffix.
                    self.parser.process(b"\x1b[P\x1b[@");
                }
            }
        }
    }

    pub fn feed_observed<B>(
        &mut self,
        bytes: &[u8],
        mut observe: impl FnMut(ScreenView<'_>, usize) -> ControlFlow<B>,
    ) -> ControlFlow<(usize, B)> {
        let mut end = 0;
        while end < bytes.len() {
            let start = end;
            end += if bytes[start].is_ascii_control() {
                1
            } else {
                bytes[start..]
                    .iter()
                    .take_while(|byte| !byte.is_ascii_control())
                    .count()
            };
            self.feed(&bytes[start..end]);
            observe(self.view(), end).map_break(|value| (end, value))?;
        }
        ControlFlow::Continue(())
    }

    pub fn resize(&mut self, size: Size) -> Result<(), InvalidSize> {
        let (rows, cols) = grid_size(size)?;
        self.parser.set_size(rows, cols);
        Ok(())
    }

    pub fn view(&self) -> ScreenView<'_> {
        ScreenView(self.parser.screen(), self.controls.synchronized_output)
    }

    pub fn snapshot(&self) -> ScreenSnapshot {
        self.view().snapshot()
    }
}

fn grid_size(size: Size) -> Result<(NonZeroU16, NonZeroU16), InvalidSize> {
    size.validate()?;
    let rows = NonZeroU16::new(size.rows).expect("validated rows");
    let cols = NonZeroU16::new(size.cols).expect("validated columns");
    // The parser requires at least two columns for wide and combining characters.
    Ok((rows, cols.max(NonZeroU16::new(2).unwrap())))
}

#[derive(Clone, Debug)]
pub struct ScreenSnapshot(vt100::Screen, bool);

impl ScreenSnapshot {
    pub fn view(&self) -> ScreenView<'_> {
        ScreenView(&self.0, self.1)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ScreenView<'a>(&'a vt100::Screen, bool);

impl<'a> ScreenView<'a> {
    pub fn synchronized_output(self) -> bool {
        self.1
    }

    pub fn size(self) -> Size {
        let (rows, cols) = self.0.size();
        Size {
            rows: rows.get(),
            cols: cols.get(),
        }
    }

    pub fn cursor_position(self) -> (u16, u16) {
        self.0.cursor_position()
    }

    pub fn alternate_screen(self) -> bool {
        self.0.alternate_screen()
    }

    pub fn bracketed_paste(self) -> bool {
        self.0.bracketed_paste()
    }

    pub fn hide_cursor(self) -> bool {
        self.0.hide_cursor()
    }

    pub fn contents(self) -> String {
        self.0.contents()
    }

    pub fn rows(self, start: u16, width: u16) -> impl Iterator<Item = String> + 'a {
        self.0.rows(start, width)
    }

    pub fn row_wrapped(self, row: u16) -> bool {
        self.0.row_wrapped(row)
    }

    pub fn contents_between(
        self,
        start_row: u16,
        start_col: u16,
        end_row: u16,
        end_col: u16,
    ) -> String {
        self.0
            .contents_between(start_row, start_col, end_row, end_col)
    }

    pub fn cell(self, row: u16, col: u16) -> Option<Cell<'a>> {
        self.0.cell(row, col).map(Cell)
    }

    pub fn snapshot(self) -> ScreenSnapshot {
        ScreenSnapshot(self.0.clone(), self.1)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cell<'a>(&'a vt100::Cell);

impl<'a> Cell<'a> {
    pub fn contents(self) -> &'a str {
        self.0.contents()
    }

    pub fn has_contents(self) -> bool {
        self.0.has_contents()
    }

    pub fn is_wide(self) -> bool {
        self.0.is_wide()
    }

    pub fn is_wide_continuation(self) -> bool {
        self.0.is_wide_continuation()
    }

    pub fn fgcolor(self) -> Color {
        Color::from_parser(self.0.fgcolor())
    }

    pub fn bgcolor(self) -> Color {
        Color::from_parser(self.0.bgcolor())
    }

    pub fn bold(self) -> bool {
        self.0.bold()
    }

    pub fn dim(self) -> bool {
        self.0.dim()
    }

    pub fn italic(self) -> bool {
        self.0.italic()
    }

    pub fn underline(self) -> bool {
        self.0.underline()
    }

    pub fn inverse(self) -> bool {
        self.0.inverse()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Color {
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl Color {
    fn from_parser(color: vt100::Color) -> Self {
        match color {
            vt100::Color::Default => Self::Default,
            vt100::Color::Idx(index) => Self::Indexed(index),
            vt100::Color::Rgb(r, g, b) => Self::Rgb(r, g, b),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::ScreenModel;
    use crate::Size;

    #[test]
    fn fragmented_utf8_and_csi_resume_at_every_byte_boundary() {
        let bytes = "\x1b[2;3H界e\u{301} ✓".as_bytes();
        for split in 0..=bytes.len() {
            let mut model = ScreenModel::new(Size { rows: 3, cols: 12 }).unwrap();
            model.feed(&bytes[..split]);
            model.feed(&bytes[split..]);
            let view = model.view();
            assert_eq!(
                view.rows(0, 12).collect::<Vec<_>>(),
                ["", "  界e\u{301} ✓", ""],
                "split at {split}"
            );
            assert_eq!(view.cursor_position(), (1, 7), "split at {split}");
        }
    }

    #[test]
    fn private_modes_survive_fragmented_and_restarted_escapes() {
        let mut model = ScreenModel::new(Size { rows: 2, cols: 8 }).unwrap();
        for (sequence, enabled) in [(b"\x1b(\x1b[?2004h", true), (b"\x1b(\x1b[?2004l", false)] {
            model.feed(sequence);
            assert_eq!(model.view().bracketed_paste(), enabled, "{sequence:?}");
        }
        model.feed(b"\x1b[?20");
        model.feed(b"26h");
        let frame = model.snapshot();
        model.feed(b"\x1b[?2026");
        assert!(model.view().synchronized_output());
        model.feed(b"l");
        assert!(frame.view().synchronized_output());
        assert!(!model.view().synchronized_output());
        model.feed(b"\x1b[?2026h\x1bc");
        assert!(!model.view().synchronized_output());
    }

    #[test]
    fn insert_and_delete_cells_clear_a_cut_wide_pair_across_split_input() {
        use super::Color::{Default, Indexed};

        let prefix = "\x1b[1;3;4;7;31;44m界\x1b[0;32mZ\x1b[0;2;35;46m\x1b[1;2H";
        for (name, final_byte, suffix_col, blank_cols, expected_text) in [
            ("DCH", 'P', 1, [2, 3], " Z  !"),
            ("ICH", '@', 3, [1, 2], "   Z!"),
        ] {
            let input = format!("{prefix}\x1b[1{final_byte}\x1b[1;5H!");
            let bytes = input.as_bytes();
            for split in 0..=bytes.len() {
                let case = format!("{name}, split at {split}");
                let mut model = ScreenModel::new(Size { rows: 2, cols: 6 }).unwrap();
                model.feed(&bytes[..split]);
                model.feed(&bytes[split..]);
                let view = model.view();
                let cell = |col| view.cell(0, col).unwrap();

                let lead = cell(0);
                assert_eq!(lead.contents(), "", "{case}");
                assert!(!lead.is_wide() && !lead.is_wide_continuation(), "{case}");
                assert_eq!(
                    (lead.fgcolor(), lead.bgcolor()),
                    (Indexed(1), Indexed(4)),
                    "{case}"
                );
                assert!(
                    lead.bold() && lead.italic() && lead.underline() && lead.inverse(),
                    "{case}"
                );
                assert!(!lead.dim(), "{case}");

                let default = cell(5);
                for col in blank_cols {
                    assert_eq!(cell(col), default, "{case}, column {col}");
                }
                let suffix = cell(suffix_col);
                assert_eq!(suffix.contents(), "Z", "{case}");
                assert_eq!(
                    (suffix.fgcolor(), suffix.bgcolor()),
                    (Indexed(2), Default),
                    "{case}"
                );
                let continued = cell(4);
                assert_eq!(continued.contents(), "!", "{case}");
                assert_eq!(
                    (continued.fgcolor(), continued.bgcolor()),
                    (Indexed(5), Indexed(6)),
                    "{case}"
                );
                assert!(continued.dim(), "{case}");
                assert_eq!(view.contents(), expected_text, "{case}");
                assert_eq!(view.cursor_position(), (0, 5), "{case}");
            }
        }
    }

    #[test]
    fn zero_dimensions_are_rejected_without_changing_the_grid() {
        let valid = Size { rows: 2, cols: 8 };
        let mut model = ScreenModel::new(valid).unwrap();
        model.feed(b"ready");
        for size in [Size { rows: 0, cols: 8 }, Size { rows: 2, cols: 0 }] {
            assert!(ScreenModel::new(size).is_err(), "create at {size:?}");
            assert!(model.resize(size).is_err(), "resize to {size:?}");
            assert_eq!(model.view().size(), valid, "resize to {size:?}");
            assert_eq!(model.view().contents(), "ready", "resize to {size:?}");
        }
    }

    #[test]
    fn title_handler_receives_completed_updates_synchronously_as_raw_bytes() {
        let titles = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&titles);
        let mut model = ScreenModel::with_title_handler(Size { rows: 2, cols: 8 }, move |title| {
            observed.lock().unwrap().push(title.to_vec());
        })
        .unwrap();
        model.feed(b"\x1b]0;first\xff");
        assert!(titles.lock().unwrap().is_empty());
        model.feed(b"\x07");
        assert_eq!(*titles.lock().unwrap(), [b"first\xff".to_vec()]);
        model.feed(b"\x1b]2;second\x1b\\");
        assert_eq!(
            *titles.lock().unwrap(),
            [b"first\xff".to_vec(), b"second".to_vec()]
        );
        assert_eq!(model.view().contents(), "");
    }
}
