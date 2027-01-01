use crate::coding_agent::terminal::LiteralFraming;
use crate::coding_agent::terminal::TextWrap;
use std::borrow::Cow;
use unicode_width::UnicodeWidthChar;

/// How much text the native composer shows at a pane size.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ComposerGeometry {
    pub(crate) margin_columns: u16,
    pub(crate) first_row_margin_columns: u16,
    pub(crate) text_window: TextWindow,
    pub(crate) reserved_rows: ReservedRows,
    pub(crate) transient_rows: u16,
    pub(crate) wrap_slack_rows: u16,
    pub(crate) carried_space: bool,
    pub(crate) fit_wrap: TextWrap,
    pub(crate) collapsed_paste: Option<CollapsedPaste>,
    pub(crate) min_rows: u16,
    pub(crate) min_columns: u16,
}

/// The composer's internal window `W(rows)`, past which the native scrolls its text.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TextWindow {
    /// `max(min, floor(fraction × rows) − offset)`.
    Fraction {
        fraction: f64,
        offset: u16,
        min: u16,
    },
    /// The window of the last `(min_rows, rows)` step at or below the pane height.
    Steps {
        steps: Cow<'static, [(u16, u16)]>,
        uncapped_from: Option<u16>,
    },
}

/// The non-text rows extraction needs on screen at a pane height.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReservedRows {
    Fixed(u16),
    /// The reserved rows of the last `(min_rows, rows)` step at or below the pane height.
    Steps(Cow<'static, [(u16, u16)]>),
}

/// A bracketed literal of at least `min_scalars` scalars renders as `rows` placeholder rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CollapsedPaste {
    pub(crate) min_scalars: u64,
    pub(crate) rows: u16,
}

/// Messages use the visible rows. Explicit input reserves room for transient chrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Headroom {
    Zero,
    Transient,
}

/// A screen's live size and the effective geometry and wrap of the `composer.text` rule it
/// selects.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LiveComposer {
    pub(crate) rows: u16,
    pub(crate) cols: u16,
    pub(crate) geometry: ComposerGeometry,
    pub(crate) wrap: TextWrap,
    pub(crate) measured_reserved_rows: Option<u16>,
    pub(crate) wrap_margin_columns: u16,
    pub(crate) visible_rows_cap: Option<u16>,
}

impl LiveComposer {
    /// Whether the rendered `literal` fits the visible text rows with `headroom`.
    pub(crate) fn fits(&self, literal: &str, framing: LiteralFraming, headroom: Headroom) -> bool {
        self.geometry
            .fit_rows(literal, self.fit_columns(), framing)
            .is_some_and(|rows| rows <= self.available_rows(headroom))
    }

    pub(crate) fn fits_visible(
        &self,
        literal: &str,
        framing: LiteralFraming,
        headroom: Headroom,
    ) -> bool {
        self.fits_visible_insertion(literal, literal, framing, headroom, None)
    }

    pub(super) fn fits_visible_insertion(
        &self,
        literal: &str,
        combined: &str,
        framing: LiteralFraming,
        headroom: Headroom,
        row_cap: Option<usize>,
    ) -> bool {
        let available_rows = self.available_rows(headroom);
        let available_rows = row_cap.map_or(available_rows, |cap| available_rows.min(cap));
        self.geometry.collapsed_rows(literal, framing).is_none()
            && self
                .geometry
                .expanded_rows(combined, self.fit_columns())
                .is_some_and(|rows| rows <= available_rows)
    }

    fn fit_columns(&self) -> u16 {
        self.cols.saturating_sub(self.wrap_margin_columns)
    }

    fn available_rows(&self, headroom: Headroom) -> usize {
        let extra = self
            .measured_reserved_rows
            .zip(self.geometry.reserved_rows_at(self.rows))
            .map_or(0, |(measured, baseline)| {
                usize::from(measured.saturating_sub(baseline))
            });
        let available = self
            .geometry
            .visible_text_rows(self.rows, headroom)
            .saturating_sub(extra);
        self.visible_rows_cap
            .map_or(available, |cap| available.min(usize::from(cap)))
    }
}

/// The value of the last `(min_rows, value)` step at or below `rows`, or `None` below the
/// first step.
fn step_value(steps: &[(u16, u16)], rows: u16) -> Option<u16> {
    steps
        .iter()
        .rev()
        .find(|(min_rows, _)| *min_rows <= rows)
        .map(|(_, value)| *value)
}

impl ComposerGeometry {
    /// The text columns `T` at `cols`, or `None` when `T` or the first row's cells fall below
    /// one cell.
    pub(crate) fn text_columns(&self, cols: u16) -> Option<usize> {
        let text = usize::from(cols)
            .checked_sub(usize::from(self.margin_columns))
            .filter(|text| *text >= 1)?;
        (text > usize::from(self.first_row_margin_columns)).then_some(text)
    }

    fn reserved_rows_at(&self, rows: u16) -> Option<u16> {
        match &self.reserved_rows {
            ReservedRows::Fixed(reserved) => Some(*reserved),
            ReservedRows::Steps(steps) => step_value(steps, rows),
        }
    }

    /// The composer window `W(rows)`, or `None` when it is unbounded.
    pub(super) fn window(&self, rows: u16) -> Option<usize> {
        match &self.text_window {
            TextWindow::Fraction {
                fraction,
                offset,
                min,
            } => {
                // The epsilon keeps a product such as 0.3 × 30 from flooring one row short.
                let scaled = (fraction * f64::from(rows) + 1e-9).floor() as i64;
                Some(
                    usize::try_from((scaled - i64::from(*offset)).max(i64::from(*min)))
                        .expect("a window of at least min rows is positive"),
                )
            }
            TextWindow::Steps {
                steps,
                uncapped_from,
            } => match uncapped_from {
                Some(uncapped) if rows >= *uncapped => None,
                _ => Some(step_value(steps, rows).map_or(0, usize::from)),
            },
        }
    }

    /// The visible text rows `V` at `rows`: the window, bounded by the rows left beside the
    /// reserved rows and the headroom; 0 below the first step of either step list.
    pub(crate) fn visible_text_rows(&self, rows: u16, headroom: Headroom) -> usize {
        let Some(reserved) = self.reserved_rows_at(rows) else {
            return 0;
        };
        let headroom = match headroom {
            Headroom::Zero => 0,
            Headroom::Transient => self.transient_rows,
        };
        let room = usize::from(rows).saturating_sub(usize::from(reserved) + usize::from(headroom));
        self.window(rows).map_or(room, |window| window.min(room))
    }

    /// The rows `R` the rendered `literal` takes at `cols` under `fit_wrap`, or `None` when no
    /// text column remains.
    pub(crate) fn fit_rows(
        &self,
        literal: &str,
        cols: u16,
        framing: LiteralFraming,
    ) -> Option<usize> {
        let text = self.text_columns(cols)?;
        Some(
            self.collapsed_rows(literal, framing)
                .unwrap_or_else(|| self.wrapped_rows(literal, text)),
        )
    }

    fn collapsed_rows(&self, literal: &str, framing: LiteralFraming) -> Option<usize> {
        if framing != LiteralFraming::BracketedPaste {
            return None;
        }
        let paste = self.collapsed_paste?;
        let scalars = u64::try_from(literal.chars().count()).expect("a scalar count fits in u64");
        (scalars >= paste.min_scalars).then_some(usize::from(paste.rows))
    }

    fn expanded_rows(&self, literal: &str, cols: u16) -> Option<usize> {
        self.text_columns(cols)
            .map(|text| self.wrapped_rows(literal, text))
    }

    fn wrapped_rows(&self, literal: &str, text: usize) -> usize {
        let mut rows = Rows::new(text - usize::from(self.first_row_margin_columns), text);
        for (index, line) in literal.split('\n').enumerate() {
            if index > 0 {
                rows.break_row();
            }
            match self.fit_wrap {
                TextWrap::Char => line.chars().for_each(|scalar| rows.fill(width(scalar))),
                TextWrap::Word => {
                    let body = line.trim_start_matches(' ');
                    for _ in body.len()..line.len() {
                        rows.fill(1);
                    }
                    for (index, word) in body.split(' ').enumerate() {
                        rows.place_word(word, index > 0, self.carried_space);
                    }
                }
            }
        }
        match self.fit_wrap {
            TextWrap::Char => rows.count,
            TextWrap::Word => rows.count + usize::from(self.wrap_slack_rows),
        }
    }
}

fn width(scalar: char) -> usize {
    scalar.width().unwrap_or(0)
}

/// Greedy row filling: the first row holds `first` cells and every later row `text` cells.
struct Rows {
    count: usize,
    used: usize,
    limit: usize,
    text: usize,
}

impl Rows {
    fn new(first: usize, text: usize) -> Self {
        Self {
            count: 1,
            used: 0,
            limit: first,
            text,
        }
    }

    fn break_row(&mut self) {
        self.count += 1;
        self.used = 0;
        self.limit = self.text;
    }

    /// Places one scalar of `cells` width, starting the next row when it does not fit.
    fn fill(&mut self, cells: usize) {
        if self.used > 0 && self.used + cells > self.limit {
            self.break_row();
        }
        self.used += cells;
    }

    /// Places `word`, after the separating space when `spaced`: on the current row when it
    /// fits, else at the start of the next, hard-broken when longer than a row. With
    /// `carried_space`, a space that follows a row filled to its last cell starts the next row.
    fn place_word(&mut self, word: &str, spaced: bool, carried_space: bool) {
        let cells = word.chars().map(width).sum::<usize>();
        let space = usize::from(spaced && self.used > 0);
        if self.used > 0 && self.used + space + cells <= self.limit {
            self.used += space + cells;
            return;
        }
        let carried = carried_space && space == 1 && self.used == self.limit;
        if self.used > 0 {
            self.break_row();
        }
        if carried {
            self.used = 1;
        }
        if self.used + cells <= self.limit {
            self.used += cells;
        } else {
            word.chars().for_each(|scalar| self.fill(width(scalar)));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "explicit differential scalar-width entry"]
    fn go_width_peer() {
        use std::io::Write as _;
        use unicode_width::UnicodeWidthStr as _;

        let path = std::env::var_os("CAFLEET_RUST_WIDTH_OUTPUT").expect("new scalar width output");
        let mut widths = Vec::with_capacity(0x110000 - 0x800);
        for scalar in (0..=0x10ffff).filter_map(char::from_u32) {
            // vt100 stores at most two columns even for Unicode scalars with width three.
            let columns = super::width(scalar).min(2);
            let promotes = columns == 1 && {
                let mut bytes = [0; 7];
                let end = scalar.encode_utf8(&mut bytes).len();
                let selector = '\u{fe0f}'.encode_utf8(&mut bytes[end..]).len();
                std::str::from_utf8(&bytes[..end + selector])
                    .expect("encoded scalar and variation selector are UTF-8")
                    .width()
                    == 2
            };
            widths.push((columns as u8) | (u8::from(promotes) << 2));
        }
        let mut output = std::fs::File::create_new(path).expect("create scalar width output");
        output.write_all(&widths).expect("write scalar widths");
    }

    use super::{Headroom, LiteralFraming};
    use crate::coding_agent::{claude, codex};

    #[test]
    fn visible_rows_follow_reserved_rows_and_window_boundaries() {
        let cases = [
            ("Claude below step", claude::composer_geometry(), 11, 3, 0),
            ("Claude at step", claude::composer_geometry(), 12, 3, 3),
            ("Codex capped", codex::composer_geometry(), 20, 10, 10),
            ("Codex uncapped", codex::composer_geometry(), 21, 19, 17),
        ];
        for (name, geometry, rows, visible, transient) in cases {
            let zero = geometry.visible_text_rows(rows, Headroom::Zero);
            let reserved = geometry.visible_text_rows(rows, Headroom::Transient);
            assert_eq!((zero, reserved), (visible, transient), "{name}");
        }
    }

    #[test]
    fn word_fit_counts_indentation_at_each_hard_line_boundary() {
        let geometry = claude::composer_geometry();
        for (name, literal, available, needed) in [
            ("first line fits", "    a", 1, 1),
            ("first line overflows", "     a", 1, 2),
            ("later line fits", "a\n    b", 2, 2),
            ("later line overflows", "a\n     b", 2, 3),
            ("spaces fill a row", "     ", 1, 1),
            ("spaces cross a row", "      ", 1, 2),
        ] {
            let composer = super::LiveComposer {
                rows: 24,
                cols: 9,
                geometry: geometry.clone(),
                wrap: geometry.fit_wrap,
                measured_reserved_rows: None,
                wrap_margin_columns: 0,
                visible_rows_cap: Some(available),
            };
            assert_eq!(
                geometry.fit_rows(literal, composer.cols, LiteralFraming::Plain),
                Some(needed),
                "{name}"
            );
            assert_eq!(
                composer.fits(literal, LiteralFraming::Plain, Headroom::Zero),
                needed <= usize::from(available),
                "{name}"
            );
        }
    }

    #[test]
    fn fit_counts_display_cells_and_wraps_whole_words() {
        let geometry = claude::composer_geometry();
        let cases = [
            ("no text cells", 4, "a", None),
            ("combining mark", 7, "a\u{301}界", Some(1)),
            ("wide overflow", 7, "aa界", Some(2)),
            ("hard break", 7, "a\nb", Some(2)),
            ("word break", 9, "abc def gh", Some(3)),
        ];
        for (name, cols, literal, expected) in cases {
            let rows = geometry.fit_rows(literal, cols, LiteralFraming::Plain);
            assert_eq!(rows, expected, "{name}");
        }
    }
}
