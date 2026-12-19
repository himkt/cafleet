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

pub struct ScreenModel {
    parser: vt100::Parser<Callbacks>,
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
            self.parser.process(std::slice::from_ref(byte));
        }
        self.parser.process(&bytes[continuation_bytes..]);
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
        ScreenView(self.parser.screen())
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
pub struct ScreenSnapshot(vt100::Screen);

impl ScreenSnapshot {
    pub fn view(&self) -> ScreenView<'_> {
        ScreenView(&self.0)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ScreenView<'a>(&'a vt100::Screen);

impl<'a> ScreenView<'a> {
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
        ScreenSnapshot(self.0.clone())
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
    use std::ops::ControlFlow;
    use std::sync::{Arc, Mutex};

    use super::{Color, ScreenModel};
    use crate::Size;

    #[test]
    fn observed_steps_split_ascii_controls_and_leave_the_suffix_to_the_caller() {
        let mut model = ScreenModel::new(Size { rows: 3, cols: 12 }).unwrap();
        let input = "界a\r\nnext\x7f!".as_bytes();
        let mut seen = Vec::new();
        let result = model.feed_observed(input, |view, end| {
            seen.push((end, view.cursor_position()));
            if end == 6 {
                ControlFlow::Break(view.snapshot())
            } else {
                ControlFlow::Continue(())
            }
        });
        let ControlFlow::Break((end, matched)) = result else {
            panic!("the observer stopped after the line feed");
        };
        assert_eq!(seen, [(4, (0, 3)), (5, (0, 0)), (6, (1, 0))]);
        assert_eq!(end, 6);
        assert_eq!(model.view().contents(), "界a");

        let mut offsets = Vec::new();
        assert_eq!(
            model.feed_observed(&input[end..], |_, end| {
                offsets.push(end);
                ControlFlow::<()>::Continue(())
            }),
            ControlFlow::Continue(())
        );
        assert_eq!(offsets, [4, 5, 6]);
        assert_eq!(model.view().contents(), "界a\nnext!");
        drop(model);
        assert_eq!(matched.view().contents(), "界a");
        assert_eq!(matched.view().cursor_position(), (1, 0));
    }

    #[test]
    fn empty_feed_has_no_observation_step() {
        let mut model = ScreenModel::new(Size { rows: 2, cols: 12 }).unwrap();
        model.feed(b"ready");
        assert_eq!(
            model.feed_observed(b"", |_, _| -> ControlFlow<()> {
                panic!("empty input has no observation step")
            }),
            ControlFlow::Continue(())
        );
        assert_eq!(model.view().contents(), "ready");
    }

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
    fn resize_preserves_contents_and_models_at_least_two_columns() {
        let mut model = ScreenModel::new(Size { rows: 2, cols: 1 }).unwrap();
        assert_eq!(model.view().size(), Size { rows: 2, cols: 2 });
        model.feed("界".as_bytes());
        let before = model.snapshot();

        model.resize(Size { rows: 3, cols: 6 }).unwrap();
        assert_eq!(model.view().size(), Size { rows: 3, cols: 6 });
        assert_eq!(model.view().contents(), "界");
        assert_eq!(before.view().size(), Size { rows: 2, cols: 2 });

        model.resize(Size { rows: 3, cols: 1 }).unwrap();
        assert_eq!(model.view().size(), Size { rows: 3, cols: 2 });
        model.feed("\r\ne\u{301}".as_bytes());
        assert_eq!(model.view().contents(), "界\ne\u{301}");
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

    #[test]
    fn alternate_screen_exit_recovers_the_primary_grid() {
        let mut model = ScreenModel::new(Size { rows: 2, cols: 12 }).unwrap();
        model.feed(b"primary\x1b[?1049h\x1b[Halternate\x1b[?25l\x1b[?2004h");
        let alternate = model.snapshot();
        assert!(alternate.view().alternate_screen());
        assert!(alternate.view().hide_cursor());
        assert!(alternate.view().bracketed_paste());
        assert_eq!(alternate.view().contents(), "alternate");
        model.feed(b"\x1b[?1049l\x1b[?25h\x1b[?2004l");
        let view = model.view();
        assert!(!view.alternate_screen());
        assert!(!view.hide_cursor());
        assert!(!view.bracketed_paste());
        assert_eq!(view.contents(), "primary");
        assert_eq!(alternate.view().contents(), "alternate");
    }

    #[test]
    fn wide_cells_expose_continuations_and_style_at_zero_based_coordinates() {
        let mut model = ScreenModel::new(Size { rows: 2, cols: 5 }).unwrap();
        model.feed("\x1b[2;3;4;7;38;5;42;48;2;7;8;9m界\x1b[0;1mx".as_bytes());
        let view = model.view();
        let cell = view.cell(0, 0).unwrap();
        assert_eq!(cell.contents(), "界");
        assert!(cell.is_wide());
        assert!(!cell.is_wide_continuation());
        assert_eq!(cell.fgcolor(), Color::Indexed(42));
        assert_eq!(cell.bgcolor(), Color::Rgb(7, 8, 9));
        assert!(cell.dim());
        assert!(cell.italic());
        assert!(cell.underline());
        assert!(cell.inverse());
        assert!(view.cell(0, 1).unwrap().is_wide_continuation());
        let next = view.cell(0, 2).unwrap();
        assert!(next.bold());
        assert_eq!(next.fgcolor(), Color::Default);
        assert!(view.cell(2, 0).is_none());
        assert!(view.cell(0, 5).is_none());
    }

    #[test]
    fn rows_and_text_ranges_follow_screen_wrap_boundaries() {
        let mut model = ScreenModel::new(Size { rows: 3, cols: 4 }).unwrap();
        model.feed(b"abcde\r\nf");
        let view = model.view();
        assert_eq!(view.rows(1, 2).collect::<Vec<_>>(), ["bc", "", ""]);
        assert_eq!(view.contents_between(0, 2, 1, 1), "cde");
        assert!(view.row_wrapped(0));
        assert!(!view.row_wrapped(1));
    }

    #[test]
    fn live_grid_discards_scrollback_and_keeps_owned_snapshots() {
        let mut model = ScreenModel::new(Size { rows: 2, cols: 10 }).unwrap();
        assert_eq!(model.view().contents(), "");
        model.feed(b"first");
        let before = model.snapshot();
        model.feed(b"\r\nsecond\r\nthird");
        assert_eq!(model.view().contents(), "second\nthird");
        assert_eq!(before.view().contents(), "first");
    }
}
