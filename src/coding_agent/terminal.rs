use crate::broker::runtime::PermissionDecision;
use crate::coding_agent::CodingAgent;
#[cfg(test)]
use crate::coding_agent::Detector;
use crate::coding_agent::detector::{ComposerLayout, ScreenRegion};
use crate::coding_agent::geometry::ComposerGeometry;
use crate::error::CafleetError;
#[cfg(test)]
use crate::error::Result;
use crate::runtime::ScreenSnapshot;
use cafleet_terminal::input::{PASTE_END, PASTE_START};
use cafleet_terminal::screen::{Cell, Color};
use regex::Regex;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AnswerKey {
    Decision(PermissionDecision),
    Choice(String),
}
impl AnswerKey {
    pub(crate) fn decision(&self) -> Option<PermissionDecision> {
        match self {
            Self::Decision(decision) => Some(*decision),
            Self::Choice(_) => None,
        }
    }
    pub(crate) fn choice(&self) -> Option<&str> {
        match self {
            Self::Decision(_) => None,
            Self::Choice(choice) => Some(choice),
        }
    }
}

pub(crate) fn valid_choice_id(value: &str) -> bool {
    value.len() <= 64
        && !value.is_empty()
        && value.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AnswerCapability {
    pub(super) backend: CodingAgent,
    pub(super) request_rule_id: String,
    pub(super) answer_rule_id: String,
    pub(super) key: AnswerKey,
}
impl AnswerCapability {
    pub(crate) fn backend(&self) -> CodingAgent {
        self.backend
    }
    pub(crate) fn request_rule_id(&self) -> &str {
        &self.request_rule_id
    }
    pub(crate) fn answer_rule_id(&self) -> &str {
        &self.answer_rule_id
    }
    pub(crate) fn key(&self) -> &AnswerKey {
        &self.key
    }
}

#[derive(Clone)]
struct TextPrefixes {
    first_prefix: Regex,
    continuation_prefix: Regex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LiteralFraming {
    Plain,
    BracketedPaste,
}

impl LiteralFraming {
    fn markers(self) -> (&'static [u8], &'static [u8]) {
        match self {
            Self::Plain => (b"", b""),
            Self::BracketedPaste => (PASTE_START, PASTE_END),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LiteralUnit {
    Bytes,
    Scalars,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PlainLiteralLimit {
    pub(super) unit: LiteralUnit,
    pub(super) max: std::num::NonZeroU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ChoiceScope {
    SingleRequest,
    Persistent,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ScreenSelector {
    Primary,
    Alternate,
    Either,
}
#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CursorRule {
    AtEnd,
    /// On the region's first row, right after the region's `start_pattern` match.
    AfterPrompt,
    Inside,
    Any,
}
/// The cell style a native CLI draws an inline suggestion in; such cells are not input.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SuggestionStyle {
    Faint,
    Foreground(Color),
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AnswerStage {
    pub(super) bytes: Vec<u8>,
    pub(super) gate: Option<StageGate>,
}
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum StageGate {
    Focus(String),
    Screen(String),
}
impl AnswerStage {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub(crate) fn gate(&self) -> Option<&StageGate> {
        self.gate.as_ref()
    }
    #[cfg(test)]
    pub(crate) fn required_focus_choice_id(&self) -> Option<&str> {
        match &self.gate {
            Some(StageGate::Focus(choice)) => Some(choice),
            _ => None,
        }
    }
    #[cfg(test)]
    pub(crate) fn required_screen_rule_id(&self) -> Option<&str> {
        match &self.gate {
            Some(StageGate::Screen(rule)) => Some(rule),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AnswerPlan {
    pub(super) capability: AnswerCapability,
    pub(super) choice_id: String,
    pub(super) choice_scope: ChoiceScope,
    pub(super) focus_matcher_id: String,
    pub(super) stages: Vec<AnswerStage>,
}
impl AnswerPlan {
    pub(crate) fn capability(&self) -> &AnswerCapability {
        &self.capability
    }
    pub(crate) fn choice_id(&self) -> &str {
        &self.choice_id
    }
    pub(crate) fn choice_scope(&self) -> ChoiceScope {
        self.choice_scope
    }
    pub(crate) fn focus_matcher_id(&self) -> &str {
        &self.focus_matcher_id
    }
    pub(crate) fn stages(&self) -> &[AnswerStage] {
        &self.stages
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TextWrap {
    /// Wrap at the next cell that exceeds the text width.
    Char,
    /// Wrap at a word boundary when the next word and its separator exceed the text width.
    Word,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlaceholderUnit {
    Scalars,
    #[cfg(test)]
    Lines,
}

#[derive(Clone)]
struct Placeholder {
    regex: Regex,
    unit: PlaceholderUnit,
}

/// Text conventions for the backend's editable rows.
#[derive(Clone)]
pub(super) struct ComposerTextSpec {
    #[cfg(test)]
    rule_id: String,
    prefixes: TextPrefixes,
    mode_prefix: Option<String>,
    /// A framed capture starts one row before the editable text.
    framed: bool,
    wrap: TextWrap,
    placeholders: Vec<Placeholder>,
}

/// The fit fields a `composer_text` rule's `text_geometry` replaces.

#[derive(Debug, Clone)]
pub(crate) struct ComposerText {
    #[cfg(test)]
    region: crate::coding_agent::detector::ScreenRegion,
    #[cfg(test)]
    rows: usize,
    #[cfg(test)]
    rule_id: String,
    #[cfg(test)]
    segments: Vec<Segment>,
    /// Leading literal text the native CLI consumes as a mode switch instead of drawing it.
    mode_prefix: Option<String>,
    /// The screen's bottom edge closed the region.
    clipped: bool,
    /// The native's window hides earlier text rows: its scroll marker shows, or, for a rule
    /// without one, the text fills the native window `V₀`.
    scrolled: bool,
    #[cfg(test)]
    explicit_scroll: bool,
    measured: Option<MeasuredEditor>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ComposerMode {
    Chat,
    Shell,
}

#[derive(Clone, Copy)]
pub(super) struct EditorTextEvidence {
    pub(super) clipped: bool,
    pub(super) scrolled: bool,
    pub(super) mode: ComposerMode,
    pub(super) layout: ComposerLayout,
}

#[derive(Debug, Clone)]
struct MeasuredEditor {
    mode: ComposerMode,
    visible: Vec<Segment>,
    rows: Vec<EditorRow>,
    wrap: TextWrap,
    collapsed: Option<Vec<Segment>>,
    opaque_offset: Option<usize>,
    trailing_blank_rows: usize,
    cursor_suffix: usize,
    painted_suffix: bool,
    uncertain_suffix: bool,
    unreadable_placeholder: bool,
    has_unproven_wrap: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EditorRow {
    payload: String,
    payload_offset: usize,
    remaining: usize,
    painted_remaining: usize,
    first_cell_width: usize,
    first_word_width: usize,
    terminal_wrap: bool,
    caret: Option<usize>,
    cursor_suffix: usize,
    painted_suffix: bool,
    uncertain_suffix: bool,
}

impl EditorRow {
    fn notification_join(&self, next: &Self, wrap: TextWrap) -> Option<&'static str> {
        if self.payload.is_empty() || next.payload.is_empty() {
            Some("\n")
        } else if self.terminal_wrap {
            Some("")
        } else if wrap == TextWrap::Char && self.painted_remaining >= next.first_cell_width {
            Some("\n")
        } else {
            None
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct NotificationRows(Vec<EditorRow>);

pub(super) struct NotificationDraft {
    pub(super) text: String,
    pub(super) complete: bool,
    pub(super) caret: Option<usize>,
    pub(super) rows: NotificationRows,
}

fn paint_style(cell: Cell<'_>) -> (Color, Color, bool, bool, bool, bool, bool) {
    (
        cell.fgcolor(),
        cell.bgcolor(),
        cell.bold(),
        cell.dim(),
        cell.inverse(),
        cell.italic(),
        cell.underline(),
    )
}

pub(super) fn claude_block_cursor(screen: &ScreenSnapshot, row: u16) -> Option<u16> {
    let (cursor_row, col) = screen.cursor?;
    if cursor_row != row || !screen.view().hide_cursor() {
        return None;
    }
    let cell = screen.view().cell(row, col)?;
    (cell.contents() == " "
        && paint_style(cell)
            == (
                Color::Default,
                Color::Default,
                false,
                false,
                true,
                false,
                false,
            ))
        .then_some(col)
}

/// How pre-submit composer text compares with the written literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompareOutcome {
    /// The segments consume the whole literal.
    Complete,
    /// A clipped or scrolled region holds a contiguous run of the literal: from its first
    /// scalar when only clipped, from any offset when scrolled.
    Partial,
    /// Any other text, including text extending beyond the literal.
    Contradicts,
    TrailingNewline,
    Unreadable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Text(Vec<TextItem>),
    Scalars(usize),
    #[cfg(test)]
    Lines(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextItem {
    Char(char),
    #[cfg(test)]
    /// A word-wrap row break, which can hide consecutive literal spaces.
    Break,
    RowJoin {
        remaining: usize,
        painted_remaining: usize,
        word_width: usize,
        next_cell_width: usize,
        terminal_wrap: bool,
        word_wrap: bool,
    },
}

fn text_items<'a>(
    text: &'a str,
    breaks: &'a BTreeMap<usize, TextItem>,
) -> impl Iterator<Item = TextItem> + 'a {
    text.char_indices().flat_map(|(index, character)| {
        breaks
            .get(&index)
            .copied()
            .into_iter()
            .chain([TextItem::Char(character)])
    })
}

fn match_text_item(
    literal: &[char],
    positions: BTreeSet<usize>,
    item: TextItem,
    allow_unproven_wrap: bool,
) -> BTreeSet<usize> {
    match item {
        TextItem::Char(character) => positions
            .into_iter()
            .filter(|&at| literal.get(at) == Some(&character))
            .map(|at| at + 1)
            .collect(),
        #[cfg(test)]
        TextItem::Break => {
            let mut joined = BTreeSet::new();
            for at in positions {
                if joined.last().is_some_and(|last| *last >= at) {
                    continue;
                }
                let spaces = literal[at..].iter().take_while(|&&ch| ch == ' ').count();
                joined.extend(at..=at + spaces);
            }
            joined
        }
        TextItem::RowJoin {
            remaining,
            painted_remaining,
            word_width,
            next_cell_width,
            terminal_wrap,
            word_wrap,
        } => {
            let remaining = if allow_unproven_wrap {
                painted_remaining
            } else {
                remaining
            };
            let mut joined = BTreeSet::new();
            for at in positions {
                if literal.get(at) == Some(&'\n') {
                    joined.insert(at + 1);
                }
                if terminal_wrap || next_cell_width > remaining {
                    joined.insert(at);
                }
                if word_wrap {
                    let spaces = literal[at..]
                        .iter()
                        .take_while(|&&character| character == ' ')
                        .take(remaining + 1)
                        .count();
                    for spaces in 1..=spaces {
                        if word_width + spaces > remaining {
                            joined.insert(at + spaces);
                        }
                    }
                }
            }
            joined
        }
    }
}

/// The offset where `regex` matches `text` when the match starts at offset 0.
fn anchored_end(regex: &Regex, text: &str) -> Option<usize> {
    regex
        .find(text)
        .filter(|found| found.start() == 0)
        .map(|found| found.end())
}

#[derive(Clone, Copy)]
pub(super) struct EditorFormat<'a> {
    #[cfg(test)]
    rule_id: &'a str,
    prefixes: &'a TextPrefixes,
    framed: bool,
    pub(super) wrap: TextWrap,
    scroll_marker: Option<&'a Regex>,
}

impl ComposerTextSpec {
    pub(super) fn native_format<'a>(
        &'a self,
        scroll_marker: Option<&'a Regex>,
    ) -> EditorFormat<'a> {
        EditorFormat {
            #[cfg(test)]
            rule_id: &self.rule_id,
            prefixes: &self.prefixes,
            framed: self.framed,
            wrap: self.wrap,
            scroll_marker,
        }
    }

    pub(super) fn native(
        _id: &str,
        first_prefix: &Regex,
        continuation_prefix: &Regex,
        framed: bool,
        placeholder: Option<&Regex>,
    ) -> Self {
        Self {
            #[cfg(test)]
            rule_id: _id.to_owned(),
            prefixes: TextPrefixes {
                first_prefix: first_prefix.clone(),
                continuation_prefix: continuation_prefix.clone(),
            },
            mode_prefix: Some("!".into()),
            framed,
            wrap: TextWrap::Word,
            placeholders: placeholder
                .into_iter()
                .map(|regex| Placeholder {
                    regex: regex.clone(),
                    unit: PlaceholderUnit::Scalars,
                })
                .collect(),
        }
    }

    #[cfg(test)]
    pub(super) fn synthetic(
        id: &str,
        first_prefix: &Regex,
        continuation_prefix: &Regex,
        placeholder: &Regex,
    ) -> Self {
        let mut spec = Self::native(
            id,
            first_prefix,
            continuation_prefix,
            false,
            Some(placeholder),
        );
        spec.mode_prefix = None;
        spec.wrap = TextWrap::Char;
        spec
    }

    pub(super) fn read_formatted_editor(
        &self,
        format: EditorFormat<'_>,
        screen: &ScreenSnapshot,
        editable: ScreenRegion,
        geometry: &ComposerGeometry,
        evidence: EditorTextEvidence,
    ) -> Option<ComposerText> {
        if editable.top >= editable.bottom
            || editable.top < screen.covered_rows.start
            || editable.bottom > screen.covered_rows.end
            || (format.framed && editable.top == screen.covered_rows.start)
        {
            return None;
        }
        let (wrap_cols, inset_padding) =
            if evidence.layout == ComposerLayout::CodexBlankInsets && screen.cursor.is_none() {
                (screen.cols, Self::codex_inset_padding(screen, editable))
            } else {
                (screen.painted_cols, None)
            };
        let width = geometry.text_columns(wrap_cols)?;
        let painted_width = geometry
            .text_columns(screen.painted_cols)
            .map_or(width, |painted| painted.min(width));
        let prefixes = format.prefixes;
        let mut rows = (editable.top..editable.bottom)
            .map(|row| {
                let first = row == editable.top;
                let inset = usize::from(geometry.first_row_margin_columns) * usize::from(first);
                let prefix = if first {
                    &prefixes.first_prefix
                } else {
                    &prefixes.continuation_prefix
                };
                let alternate_prefix =
                    (first && evidence.scrolled).then_some(&prefixes.continuation_prefix);
                Self::read_editor_row(
                    format.scroll_marker,
                    screen,
                    row,
                    (prefix, alternate_prefix),
                    (width - inset, painted_width - inset),
                    inset_padding,
                    if evidence.layout == ComposerLayout::ClaudeFrame {
                        claude_block_cursor(screen, row).map(usize::from)
                    } else {
                        None
                    },
                )
            })
            .collect::<Option<Vec<_>>>()?;
        let mut joined = String::new();
        let mut breaks = BTreeMap::new();
        let mut previous: Option<&EditorRow> = None;
        for row in &mut rows {
            if let Some(previous) = previous {
                if previous.payload.is_empty() || row.payload.is_empty() {
                    joined.push('\n');
                } else {
                    let codex_wrap = matches!(
                        evidence.layout,
                        ComposerLayout::CodexBlankInsets | ComposerLayout::CodexHorizontalRules
                    ) && format.wrap == TextWrap::Word
                        && row.first_word_width > previous.remaining
                        && (previous.payload.ends_with('-')
                            || (previous.payload.ends_with(':') && row.payload.starts_with('{')));
                    breaks.insert(
                        joined.len(),
                        TextItem::RowJoin {
                            remaining: previous.remaining,
                            painted_remaining: previous.painted_remaining,
                            word_width: row.first_word_width,
                            next_cell_width: row.first_cell_width,
                            terminal_wrap: previous.terminal_wrap || codex_wrap,
                            word_wrap: format.wrap == TextWrap::Word,
                        },
                    );
                }
            }
            row.payload_offset = joined.len();
            joined.push_str(&row.payload);
            previous = Some(row);
        }
        let trailing_blank_rows = rows
            .iter()
            .rev()
            .take_while(|row| row.payload.is_empty())
            .count()
            .min(rows.len() - 1);
        let final_row = rows.last().expect("editable region contains a row");
        let cursor_suffix = final_row.cursor_suffix;
        let painted_suffix = final_row.painted_suffix;
        let uncertain_suffix = rows.iter().any(|row| row.uncertain_suffix);
        let has_unproven_wrap = painted_width < width && rows.len() > 1;
        let visible = vec![Segment::Text(text_items(&joined, &breaks).collect())];
        let collapsed = self.segments(&joined, &breaks);
        let unreadable_placeholder = collapsed.is_none();
        let opaque_offset = self.opaque_offset(&joined, collapsed.as_deref());
        Some(ComposerText {
            #[cfg(test)]
            region: editable,
            #[cfg(test)]
            rows: rows.len(),
            #[cfg(test)]
            rule_id: format.rule_id.to_owned(),
            #[cfg(test)]
            segments: collapsed.clone().unwrap_or_else(|| visible.clone()),
            mode_prefix: self.mode_prefix.clone(),
            clipped: evidence.clipped,
            scrolled: evidence.scrolled,
            #[cfg(test)]
            explicit_scroll: evidence.scrolled,
            measured: Some(MeasuredEditor {
                mode: evidence.mode,
                visible,
                rows,
                wrap: format.wrap,
                collapsed,
                opaque_offset,
                trailing_blank_rows,
                cursor_suffix,
                painted_suffix,
                uncertain_suffix,
                unreadable_placeholder,
                has_unproven_wrap,
            }),
        })
    }

    fn opaque_offset(&self, joined: &str, segments: Option<&[Segment]>) -> Option<usize> {
        if self.placeholders.is_empty() {
            return None;
        }
        let marker = joined.find("[Pasted ");
        let segment = match segments {
            Some([Segment::Text(items), _, ..]) => Some(
                items
                    .iter()
                    .filter_map(|item| match item {
                        TextItem::Char(ch) => Some(ch.len_utf8()),
                        _ => None,
                    })
                    .sum(),
            ),
            Some([Segment::Scalars(_), ..]) => Some(0),
            #[cfg(test)]
            Some([Segment::Lines(_), ..]) => Some(0),
            Some(_) => None,
            None => Some(marker.unwrap_or(0)),
        };
        marker.into_iter().chain(segment).min()
    }

    fn codex_inset_padding(screen: &ScreenSnapshot, editable: ScreenRegion) -> Option<Cell<'_>> {
        let top = editable.top.checked_sub(1)?;
        let bottom = editable.bottom;
        if !screen.covered_rows.contains(&top) || !screen.covered_rows.contains(&bottom) {
            return None;
        }
        let sample = screen.view().cell(top, 0)?;
        let style = paint_style(sample);
        let uniform = [top, bottom].into_iter().all(|row| {
            (0..screen.painted_cols).all(|col| {
                let cell = screen.view().cell(row, col).expect("covered inset cell");
                cell.contents() == " " && paint_style(cell) == style
            })
        });
        (uniform && !sample.inverse()).then_some(sample)
    }

    fn read_editor_row(
        scroll_marker: Option<&Regex>,
        screen: &ScreenSnapshot,
        row: u16,
        (prefix, alternate_prefix): (&Regex, Option<&Regex>),
        (width, painted_width): (usize, usize),
        inset_padding: Option<Cell<'_>>,
        block_cursor: Option<usize>,
    ) -> Option<EditorRow> {
        let last_col = screen.painted_cols.checked_sub(1)?;
        let cell = |col| {
            screen
                .view()
                .cell(row, col)
                .expect("editor row inside screen")
        };
        let mut painted = String::new();
        let mut boundaries = vec![(0, 0)];
        for col in 0..screen.painted_cols {
            let cell = cell(col);
            if !cell.is_wide_continuation() {
                painted.push_str(if cell.has_contents() {
                    cell.contents()
                } else {
                    " "
                });
                let columns = if cell.is_wide() { 2 } else { 1 };
                boundaries.push((painted.len(), usize::from(col) + columns));
            }
        }
        let scroll_gutter = cell(last_col).dim() && matches!(cell(last_col).contents(), "↑" | "↓");
        if scroll_gutter
            && let Some(marker) = scroll_marker
            && let Some(found) = marker.find_iter(&painted).last()
            && found.end() == painted.len()
        {
            painted.truncate(found.start());
        }
        let offset = anchored_end(prefix, &painted)
            .or_else(|| alternate_prefix.and_then(|prefix| anchored_end(prefix, &painted)))?;
        let content = painted[offset..].trim_end_matches(' ');
        let boundary = |byte| boundaries.partition_point(|&(end, _)| end < byte);
        let start_boundary = boundary(offset);
        let column = |byte| boundaries[boundary(byte)].1;
        let payload_start = column(offset);
        let rendered_end = column(offset + content.len());
        let first_word = content.trim_start_matches(' ');
        let word_start = offset + content.len() - first_word.len();
        let word_end = word_start + first_word.find(' ').unwrap_or(first_word.len());
        let first_word_width = column(word_end) - column(word_start);
        let first_cell_width = if content.is_empty() {
            1
        } else if boundaries[start_boundary].0 > offset {
            0
        } else {
            boundaries[start_boundary + 1].1 - payload_start
        };
        let text_end = payload_start + width;
        let painted_end = usize::from(screen.painted_cols) - usize::from(scroll_gutter);
        let editable_end = text_end.min(painted_end);
        let suffix_cell = |col| cell(u16::try_from(col).expect("column within painted width"));
        let padding_style = (rendered_end..painted_end)
            .rev()
            .find(|&col| {
                let padding = suffix_cell(col);
                !padding.is_wide_continuation()
                    && (!padding.has_contents()
                        || (col >= editable_end && padding.contents() == " " && !padding.inverse()))
            })
            .map(suffix_cell)
            .or(inset_padding)
            .map(paint_style);
        let styled_end = (rendered_end..editable_end)
            .rev()
            .find(|&col| {
                let space = suffix_cell(col);
                space.contents() == " "
                    && Some(col) != block_cursor
                    && (space.inverse()
                        || padding_style.is_some_and(|padding| paint_style(space) != padding))
            })
            .map_or(rendered_end, |col| col + 1);
        let cursor_end = screen
            .cursor
            .filter(|&(cursor_row, _)| cursor_row == row)
            .map(|(_, col)| usize::from(col))
            .filter(|col| (rendered_end..=editable_end).contains(col))
            .unwrap_or(rendered_end);
        let proven_end = styled_end.max(cursor_end);
        let default_style = (
            Color::Default,
            Color::Default,
            false,
            false,
            false,
            false,
            false,
        );
        let uncertain_suffix = padding_style.is_none()
            && (proven_end..editable_end).any(|col| {
                let space = suffix_cell(col);
                Some(col) != block_cursor
                    && space.contents() == " "
                    && paint_style(space) != default_style
            });
        let mut payload = content.to_owned();
        payload.extend(std::iter::repeat_n(' ', proven_end - rendered_end));
        let caret = screen.cursor.and_then(|(cursor_row, col)| {
            let col = usize::from(col);
            if cursor_row != row || !(payload_start..=proven_end).contains(&col) {
                return None;
            }
            if col > rendered_end {
                return Some(content.len() + col - rendered_end);
            }
            boundaries[start_boundary..]
                .iter()
                .find(|&&(_, end)| end == col)
                .map(|&(byte, _)| byte - offset)
        });
        Some(EditorRow {
            payload,
            payload_offset: 0,
            remaining: text_end.saturating_sub(proven_end),
            painted_remaining: (payload_start + painted_width).saturating_sub(proven_end),
            first_cell_width,
            first_word_width,
            terminal_wrap: screen.view().row_wrapped(row),
            caret,
            cursor_suffix: cursor_end.saturating_sub(styled_end),
            painted_suffix: styled_end > rendered_end,
            uncertain_suffix,
        })
    }

    /// The composer text of the trimmed `rows` of `region` that `rule` bounds, or `None` when
    /// the first row opens with neither prefix it may take. `clipped` records that the screen's
    /// bottom edge closed the region, and `window` is the native window `V₀` at the screen's
    /// size, which classifies a rule without a scroll marker as scrolled.
    #[cfg(test)]
    pub(super) fn read_rows(
        &self,
        format: EditorFormat<'_>,
        region: crate::coding_agent::detector::ScreenRegion,
        rows: &[String],
        clipped: bool,
        window: Option<usize>,
        can_mark_scroll: impl Fn(usize) -> bool,
    ) -> Option<ComposerText> {
        let prefixes = format.prefixes;
        let wrap = format.wrap;
        let framed = format.framed;
        let stripped = rows
            .iter()
            .enumerate()
            .map(|(index, row)| match format.scroll_marker {
                Some(marker) if can_mark_scroll(index) => (
                    marker.replace_all(row, "").into_owned(),
                    marker.is_match(row),
                ),
                _ => (row.clone(), false),
            })
            .collect::<Vec<_>>();
        let marked = stripped.iter().any(|(_, marked)| *marked);
        let unframed = if framed {
            stripped.get(1..)?
        } else {
            &stripped
        };
        let rows = unframed
            .iter()
            .filter(|(row, emptied)| !(*emptied && row.is_empty()))
            .map(|(row, _)| row.as_str())
            .collect::<Vec<_>>();
        let (first, rest) = rows.split_first()?;
        let opening = anchored_end(&prefixes.first_prefix, first).or_else(|| {
            marked
                .then(|| anchored_end(&prefixes.continuation_prefix, first))
                .flatten()
        })?;
        let mut joined = first[opening..].to_owned();
        let mut breaks = BTreeMap::new();
        let mut count = 1;
        for row in rest {
            let Some(end) = anchored_end(&prefixes.continuation_prefix, row) else {
                break;
            };
            let content = &row[end..];
            if wrap == TextWrap::Word {
                breaks.insert(joined.len(), TextItem::Break);
            }
            joined.push_str(content);
            count += 1;
        }
        let scrolled = match format.scroll_marker {
            Some(_) => marked,
            None => window.is_some_and(|window| count >= window),
        };
        Some(ComposerText {
            #[cfg(test)]
            region,
            #[cfg(test)]
            rows: count,
            #[cfg(test)]
            rule_id: format.rule_id.to_owned(),
            segments: self.segments(&joined, &breaks)?,
            mode_prefix: self.mode_prefix.clone(),
            clipped,
            scrolled,
            explicit_scroll: marked,
            measured: None,
        })
    }

    fn segments(&self, joined: &str, breaks: &BTreeMap<usize, TextItem>) -> Option<Vec<Segment>> {
        let mut segments = Vec::new();
        let mut text = Vec::new();
        let mut offset = 0;
        let push_text = |text: &mut Vec<TextItem>, from: usize, to: usize| {
            if !self.placeholders.is_empty() && joined[from..to].contains("[Pasted ") {
                return None;
            }
            for (index, character) in joined[from..to].char_indices() {
                if let Some(&item) = breaks.get(&(from + index)) {
                    text.push(item);
                }
                text.push(TextItem::Char(character));
            }
            Some(())
        };
        loop {
            let next = self
                .placeholders
                .iter()
                .filter_map(|placeholder| {
                    placeholder
                        .regex
                        .captures_at(joined, offset)
                        .map(|captures| (placeholder.unit, captures))
                })
                .min_by_key(|(_, captures)| captures.get(0).expect("group 0").start());
            let Some((unit, captures)) = next else {
                push_text(&mut text, offset, joined.len())?;
                break;
            };
            let whole = captures.get(0).expect("group 0");
            if whole.is_empty() {
                return None;
            }
            let joins = breaks.range((whole.start() + 1)..whole.end());
            if joins.clone().next().is_some() {
                let token = whole.as_str().chars().collect::<Vec<_>>();
                for (&byte, &join) in joins {
                    let at = joined[whole.start()..byte].chars().count();
                    if !match_text_item(&token, BTreeSet::from([at]), join, false).contains(&at) {
                        return None;
                    }
                }
            }
            push_text(&mut text, offset, whole.start())?;
            if let Some(&item) = breaks.get(&whole.start()) {
                text.push(item);
            }
            if !text.is_empty() {
                segments.push(Segment::Text(std::mem::take(&mut text)));
            }
            let count = captures["count"]
                .parse::<std::num::NonZeroUsize>()
                .ok()?
                .get();
            segments.push(match unit {
                PlaceholderUnit::Scalars => Segment::Scalars(count),
                #[cfg(test)]
                PlaceholderUnit::Lines => Segment::Lines(count),
            });
            offset = whole.end();
        }
        if !text.is_empty() {
            segments.push(Segment::Text(text));
        }
        Some(segments)
    }
}

#[cfg(test)]
impl ComposerText {
    /// The offset in the written literal of the first scalar a text segment covers, or `None`
    /// when the text holds no character outside placeholders before a lines placeholder.
    pub(crate) fn first_text_offset(&self) -> Option<usize> {
        let mut offset = 0;
        for segment in &self.segments {
            match segment {
                Segment::Text(items)
                    if items.iter().any(|item| matches!(item, TextItem::Char(_))) =>
                {
                    return Some(offset);
                }
                Segment::Text(_) => {}
                Segment::Scalars(count) => offset += count,
                Segment::Lines(_) => return None,
            }
        }
        None
    }

    /// Whether the region is clipped or scrolled, so a contiguous run of a literal compares
    /// `Partial`.
    pub(crate) fn clipped_or_scrolled(&self) -> bool {
        self.clipped || self.scrolled
    }
}

impl ComposerText {
    pub(super) fn into_notification_draft(self) -> Option<NotificationDraft> {
        let measured = self.measured?;
        if measured.mode != ComposerMode::Chat {
            return None;
        }

        let mut text = String::new();
        let mut caret = None;
        let mut complete = !self.clipped && !self.scrolled && !measured.has_unproven_wrap;
        let mut previous: Option<&EditorRow> = None;
        for row in &measured.rows {
            if let Some(previous) = previous {
                let Some(join) = previous
                    .notification_join(row, measured.wrap)
                    .filter(|_| !measured.has_unproven_wrap)
                else {
                    complete = false;
                    break;
                };
                text.push_str(join);
            }
            if let Some(offset) = row.caret {
                caret = Some(text.len() + offset);
            }
            if let Some(offset) = measured.opaque_offset
                && offset <= row.payload_offset + row.payload.len()
            {
                text.push_str(&row.payload[..offset.saturating_sub(row.payload_offset)]);
                complete = false;
                break;
            }
            text.push_str(&row.payload);
            if row.uncertain_suffix {
                complete = false;
                break;
            }
            previous = Some(row);
        }
        complete &= measured
            .rows
            .last()
            .is_some_and(|row| row.painted_remaining > 0 && !row.terminal_wrap);
        Some(NotificationDraft {
            text,
            complete,
            caret: caret.filter(|_| complete),
            rows: NotificationRows(measured.rows),
        })
    }

    #[cfg(test)]
    pub(crate) fn region(&self) -> crate::coding_agent::detector::ScreenRegion {
        self.region
    }

    /// The `composer.text` rule whose region the text was read from.
    #[cfg(test)]
    pub(crate) fn rule_id(&self) -> &str {
        &self.rule_id
    }

    #[cfg(test)]
    pub(crate) fn row_count(&self) -> usize {
        self.rows
    }

    /// How the segments compare with the literal written as `chunks`, in order: text consumes
    /// its own characters, a scalars placeholder its count of scalars and a lines placeholder
    /// one whole chunk of its line count. A literal beginning with the mode prefix compares
    /// with or without it, because the native CLI may draw or consume the prefix.
    #[cfg(test)]
    pub(crate) fn compare(&self, chunks: &[&str]) -> CompareOutcome {
        if self.measured.is_some() {
            return self.compare_operation(chunks, ComposerOperation::Prompt, false);
        }
        self.compare_legacy(chunks)
    }

    pub(crate) fn compare_operation(
        &self,
        chunks: &[&str],
        operation: ComposerOperation,
        require_visible_literal: bool,
    ) -> CompareOutcome {
        let editor = self
            .measured
            .as_ref()
            .expect("verified comparisons use the measured editor");
        if editor.mode == ComposerMode::Shell && operation != ComposerOperation::Exec {
            return CompareOutcome::Unreadable;
        }
        let characters = chunks
            .iter()
            .flat_map(|chunk| chunk.chars())
            .collect::<Vec<_>>();
        let skipped = match editor.mode {
            ComposerMode::Chat => 0,
            ComposerMode::Shell => {
                let Some(consumed) = self.consumed_prefix(&characters) else {
                    return CompareOutcome::Contradicts;
                };
                consumed
            }
        };
        let complete_at =
            |segments: &[Segment], trailing, literal: &[char], allow_unproven_wrap| {
                literal.len().checked_sub(skipped).is_some_and(|length| {
                    Self::ends_after(
                        segments,
                        chunks,
                        literal,
                        skipped,
                        false,
                        trailing,
                        allow_unproven_wrap,
                    )
                    .contains(&length)
                })
            };
        let complete = |segments: &[Segment], trailing, literal: &[char]| {
            complete_at(segments, trailing, literal, false)
        };
        if self.clipped || self.scrolled {
            let partial_at = |segments: &[Segment], allow_unproven_wrap| {
                !segments.is_empty()
                    && !matches!(segments, [Segment::Text(items)] if items.is_empty())
                    && !Self::ends_after(
                        segments,
                        chunks,
                        &characters,
                        skipped,
                        self.scrolled,
                        0,
                        allow_unproven_wrap,
                    )
                    .is_empty()
            };
            let visible = partial_at(&editor.visible, false);
            let hidden = editor
                .collapsed
                .as_deref()
                .is_some_and(|segments| partial_at(segments, false));
            let unproven = editor.has_unproven_wrap
                && (partial_at(&editor.visible, true)
                    || editor
                        .collapsed
                        .as_deref()
                        .is_some_and(|segments| partial_at(segments, true)));
            return if visible || (hidden && !require_visible_literal) {
                CompareOutcome::Partial
            } else if hidden || unproven || editor.unreadable_placeholder {
                CompareOutcome::Unreadable
            } else {
                CompareOutcome::Contradicts
            };
        }
        if complete(&editor.visible, 0, &characters) {
            return if editor.uncertain_suffix {
                CompareOutcome::Unreadable
            } else {
                CompareOutcome::Complete
            };
        }
        let trailing = editor.trailing_blank_rows;
        if trailing > 0 && complete(&editor.visible, trailing, &characters) {
            return CompareOutcome::TrailingNewline;
        }
        if let Some(collapsed) = &editor.collapsed {
            if complete(collapsed, 0, &characters) {
                return if require_visible_literal || editor.uncertain_suffix {
                    CompareOutcome::Unreadable
                } else {
                    CompareOutcome::Complete
                };
            }
            if trailing > 0 && complete(collapsed, trailing, &characters) {
                return CompareOutcome::TrailingNewline;
            }
        }
        let plain_len = characters
            .iter()
            .rposition(|&character| character != ' ')
            .map_or(0, |index| index + 1);
        let unproven = editor.has_unproven_wrap
            && std::iter::once(editor.visible.as_slice())
                .chain(editor.collapsed.as_deref())
                .any(|segments| {
                    complete_at(segments, 0, &characters, true)
                        || (trailing > 0 && complete_at(segments, trailing, &characters, true))
                });
        if editor.unreadable_placeholder
            || unproven
            || (!editor.painted_suffix
                && plain_len < characters.len()
                && complete(
                    &editor.visible,
                    editor.cursor_suffix,
                    &characters[..plain_len],
                ))
        {
            CompareOutcome::Unreadable
        } else {
            CompareOutcome::Contradicts
        }
    }

    fn consumed_prefix(&self, characters: &[char]) -> Option<usize> {
        let prefix = self.mode_prefix.as_ref()?.chars().collect::<Vec<_>>();
        characters.starts_with(&prefix).then_some(prefix.len())
    }

    #[cfg(test)]
    fn compare_legacy(&self, chunks: &[&str]) -> CompareOutcome {
        let characters = chunks
            .iter()
            .flat_map(|chunk| chunk.chars())
            .collect::<Vec<_>>();
        let consumed = self.consumed_prefix(&characters);
        let skips = std::iter::once(0).chain(consumed).collect::<Vec<_>>();
        let ends = |skipped: usize, any_offset: bool| {
            Self::ends_after(
                &self.segments,
                chunks,
                &characters,
                skipped,
                any_offset,
                0,
                false,
            )
        };
        if !self.explicit_scroll
            && skips
                .iter()
                .any(|&skipped| ends(skipped, false).contains(&(characters.len() - skipped)))
        {
            return CompareOutcome::Complete;
        }
        let partial = (self.clipped || self.scrolled)
            && skips
                .iter()
                .any(|&skipped| !ends(skipped, self.scrolled).is_empty());
        if partial {
            CompareOutcome::Partial
        } else {
            CompareOutcome::Contradicts
        }
    }

    /// The literal offsets, past the `skipped` prefix, at which the segments can finish when
    /// they start at its first scalar, or at any offset when `any_offset`.
    fn ends_after(
        segments: &[Segment],
        _chunks: &[&str],
        characters: &[char],
        skipped: usize,
        any_offset: bool,
        trailing_newlines: usize,
        allow_unproven_wrap: bool,
    ) -> BTreeSet<usize> {
        let literal = &characters[skipped..];
        #[cfg(test)]
        let whole_chunks = {
            let mut whole_chunks = std::collections::BTreeMap::new();
            let mut start = 0;
            for chunk in _chunks {
                let end = start + chunk.chars().count();
                if start >= skipped {
                    whole_chunks
                        .insert(start - skipped, (end - skipped, chunk.split('\n').count()));
                }
                start = end;
            }
            whole_chunks
        };
        let mut positions = if any_offset {
            (0..=literal.len()).collect()
        } else {
            BTreeSet::from([0])
        };
        for (index, segment) in segments.iter().enumerate() {
            positions = match segment {
                Segment::Text(items) => {
                    let count = if index + 1 == segments.len() {
                        items.len() - trailing_newlines
                    } else {
                        items.len()
                    };
                    items[..count].iter().fold(positions, |positions, &item| {
                        match_text_item(literal, positions, item, allow_unproven_wrap)
                    })
                }
                Segment::Scalars(count) => positions
                    .iter()
                    .filter_map(|at| at.checked_add(*count))
                    .filter(|at| *at <= literal.len())
                    .collect(),
                #[cfg(test)]
                Segment::Lines(count) => positions
                    .iter()
                    .filter_map(|at| whole_chunks.get(at))
                    .filter(|(_, lines)| lines == count)
                    .map(|(end, _)| *end)
                    .collect(),
            };
            if positions.is_empty() {
                break;
            }
        }
        positions
    }
}

#[derive(Clone)]
pub(crate) struct DirectorPty {
    composer_locator: DirectorComposerLocator,
    native_versions: &'static [&'static str],
    #[cfg(test)]
    rule_ids: Vec<String>,
    literal_framing: LiteralFraming,
    plain_limit: Option<PlainLiteralLimit>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DirectorComposerLocator {
    ClaudeFrame,
    CodexEditor,
    OpencodeMini,
}

impl DirectorPty {
    pub(super) fn native(
        composer_locator: DirectorComposerLocator,
        versions: &'static [&'static str],
        _idle_rule: &str,
        _suggestion_rule: &str,
        _text_rule: &str,
        literal_framing: LiteralFraming,
        plain_limit: Option<PlainLiteralLimit>,
    ) -> Self {
        assert!(
            !versions.is_empty()
                && versions
                    .iter()
                    .all(|version| crate::coding_agent::NativeVersion::parse(version).is_some()),
            "Director delivery requires canonical native versions"
        );
        Self {
            composer_locator,
            native_versions: versions,
            #[cfg(test)]
            rule_ids: [_idle_rule, _suggestion_rule, _text_rule]
                .map(str::to_owned)
                .into(),
            literal_framing,
            plain_limit,
        }
    }

    pub(super) fn native_versions(&self) -> &'static [&'static str] {
        self.native_versions
    }

    pub(crate) fn composer_locator(&self) -> DirectorComposerLocator {
        self.composer_locator
    }

    #[cfg(test)]
    pub(crate) fn rule_ids(&self) -> &[String] {
        &self.rule_ids
    }

    pub(crate) fn literal_framing(&self) -> LiteralFraming {
        self.literal_framing
    }

    /// Whether `literal` fits the Director screen's measured plain limit; a null limit leaves
    /// every inline preview plain.
    pub(crate) fn plain_literal_allowed(&self, literal: &str) -> bool {
        self.plain_limit.is_none_or(|limit| {
            let size = match limit.unit {
                LiteralUnit::Bytes => literal.len(),
                LiteralUnit::Scalars => literal.chars().count(),
            };
            u64::try_from(size).is_ok_and(|size| size <= limit.max.get())
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ComposerOperation {
    Prompt,
    Exec,
}

impl ComposerOperation {
    /// The bytes that precede an operation's literal in the native composer.
    pub(crate) fn prefix(self) -> &'static [u8] {
        match self {
            Self::Prompt => b"",
            Self::Exec => b"! ",
        }
    }
}

pub(crate) struct ComposerPlan {
    pub(super) operation: ComposerOperation,
    pub(super) submit: Vec<u8>,
    pub(super) literal_framing: LiteralFraming,
    pub(super) plain_literal_limit: Option<PlainLiteralLimit>,
}

impl ComposerPlan {
    pub(crate) const MAX_PAYLOAD_BYTES: usize = 65536;

    pub(crate) fn max_literal_bytes(&self, framing: LiteralFraming) -> usize {
        let (open, close) = framing.markers();
        let overhead = self.operation.prefix().len() + open.len() + close.len() + self.submit.len();
        Self::MAX_PAYLOAD_BYTES - overhead
    }

    pub(crate) fn submit(&self) -> &[u8] {
        &self.submit
    }

    pub(crate) fn literal_framing(&self) -> LiteralFraming {
        self.literal_framing
    }

    pub(crate) fn plain_literal_allowed(&self, literal: &str) -> bool {
        self.plain_literal_limit.is_none_or(|limit| {
            let size = match limit.unit {
                LiteralUnit::Bytes => self.operation.prefix().len().checked_add(literal.len()),
                LiteralUnit::Scalars => self
                    .operation
                    .prefix()
                    .len()
                    .checked_add(literal.chars().count()),
            };
            size.is_some_and(|size| u64::try_from(size).is_ok_and(|size| size <= limit.max.get()))
        })
    }

    pub(crate) fn plain_limit_refusal(&self, literal: &str, backend: &str) -> String {
        let limit = self
            .plain_literal_limit
            .expect("a refused plain literal has its limit");
        let (size, unit) = match limit.unit {
            LiteralUnit::Bytes => (literal.len(), "bytes"),
            LiteralUnit::Scalars => (literal.chars().count(), "characters"),
        };
        let size = size
            .checked_add(self.operation.prefix().len())
            .expect("a bounded input size fits");
        let reason = match self.literal_framing {
            LiteralFraming::Plain => {
                format!("the {backend} profile has no bracketed-paste delivery")
            }
            LiteralFraming::BracketedPaste => {
                "the native CLI has not enabled bracketed paste".into()
            }
        };
        format!(
            "the input is {size} {unit}, above the {backend} plain-input limit of {} {unit}, and {reason}",
            limit.max
        )
    }

    pub(crate) fn literal_stage(
        &self,
        literal: &str,
        framing: LiteralFraming,
    ) -> std::result::Result<Vec<u8>, CafleetError> {
        let too_large = || CafleetError::App("native composer payload exceeds 65536 bytes".into());
        if literal.len() > self.max_literal_bytes(LiteralFraming::Plain) {
            return Err(too_large());
        }
        if framing == LiteralFraming::BracketedPaste {
            if self.literal_framing() != LiteralFraming::BracketedPaste {
                return Err(CafleetError::App(
                    "native composer plan requires plain literal framing".into(),
                ));
            }
            if literal.len() > self.max_literal_bytes(framing) {
                return Err(too_large());
            }
        }
        let prefix = self.operation.prefix();
        let (open, close) = framing.markers();
        let mut bytes = Vec::with_capacity(prefix.len() + open.len() + literal.len() + close.len());
        bytes.extend_from_slice(prefix);
        bytes.extend_from_slice(open);
        bytes.extend_from_slice(literal.as_bytes());
        bytes.extend_from_slice(close);
        Ok(bytes)
    }

    pub(crate) fn stages(
        &self,
        literal: &str,
        framing: LiteralFraming,
    ) -> std::result::Result<[Vec<u8>; 2], CafleetError> {
        Ok([self.literal_stage(literal, framing)?, self.submit.clone()])
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::LazyLock;

    use serde::{Deserialize, Deserializer};
    use serde_json::{Map, Value, json};

    use crate::coding_agent::detector::test_support::replay_captured_value;
    use crate::coding_agent::detector::{
        ComposerContext, ComposerGuard, ComposerOccupancy, ComposerPhase, ComposerSource,
        ExpectedComposer, MatchEvidence, ObservationKind, ScreenObservation,
    };
    use crate::coding_agent::geometry::Headroom;
    use crate::coding_agent::{Detector, NativeVersion};

    type Field<T, E> = std::result::Result<T, E>;

    fn invalid(message: impl Into<String>) -> CafleetError {
        CafleetError::Usage(format!("invalid native recording: {}", message.into()))
    }

    fn require(valid: bool, reason: &str) -> Result<()> {
        if valid { Ok(()) } else { Err(invalid(reason)) }
    }

    fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Field<Option<T>, D::Error> {
        T::deserialize(d).map(Some)
    }

    #[derive(Deserialize)]
    #[serde(try_from = "String")]
    struct NonBlank(String);

    impl TryFrom<String> for NonBlank {
        type Error = &'static str;

        fn try_from(value: String) -> Field<Self, Self::Error> {
            if value.trim().is_empty() {
                Err("nonblank text required")
            } else {
                Ok(Self(value))
            }
        }
    }

    const SCREEN_FILES: [(CodingAgent, &str); 3] = [
        (
            CodingAgent::Claude,
            include_str!("../../assets/conformance/screens/claude.json"),
        ),
        (
            CodingAgent::Codex,
            include_str!("../../assets/conformance/screens/codex.json"),
        ),
        (
            CodingAgent::Opencode,
            include_str!("../../assets/conformance/screens/opencode.json"),
        ),
    ];
    static CORPUS: LazyLock<Vec<(CodingAgent, Value)>> = LazyLock::new(|| {
        assert_eq!(
            SCREEN_FILES
                .iter()
                .map(|(backend, _)| *backend)
                .collect::<Vec<_>>(),
            CodingAgent::all(),
        );
        SCREEN_FILES
            .into_iter()
            .map(|(backend, source)| {
                let file = parse_bundled_text(source)
                    .unwrap_or_else(|error| panic!("{}: {error}", backend.name()));
                (backend, file)
            })
            .collect()
    });

    pub(crate) fn bundled_corpus() -> &'static [(CodingAgent, Value)] {
        &CORPUS
    }

    fn object<'a>(value: &'a Value, keys: &[&str]) -> Result<&'a Map<String, Value>> {
        let map = value
            .as_object()
            .ok_or_else(|| invalid("object required"))?;
        require(
            map.len() == keys.len() && keys.iter().all(|key| map.contains_key(*key)),
            "exact required object fields expected",
        )?;
        Ok(map)
    }
    fn array(value: &Value) -> Result<&Vec<Value>> {
        value.as_array().ok_or_else(|| invalid("array required"))
    }
    fn boolean(value: &Value) -> Result<bool> {
        value.as_bool().ok_or_else(|| invalid("boolean required"))
    }
    fn positive(value: &Value) -> Result<u16> {
        value
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| *n > 0)
            .ok_or_else(|| invalid("positive viewport bound required"))
    }

    /// A JSON value and the first object key it repeats at any level.
    struct Strict {
        value: Value,
        duplicate: Option<String>,
    }

    impl<'de> Deserialize<'de> for Strict {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Field<Self, D::Error> {
            d.deserialize_any(StrictVisitor)
        }
    }

    struct StrictVisitor;

    fn scalar<E>(value: Value) -> Field<Strict, E> {
        Ok(Strict {
            value,
            duplicate: None,
        })
    }

    impl<'de> serde::de::Visitor<'de> for StrictVisitor {
        type Value = Strict;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a JSON value")
        }
        fn visit_bool<E: serde::de::Error>(self, v: bool) -> Field<Strict, E> {
            scalar(Value::Bool(v))
        }
        fn visit_i64<E: serde::de::Error>(self, v: i64) -> Field<Strict, E> {
            scalar(Value::from(v))
        }
        fn visit_u64<E: serde::de::Error>(self, v: u64) -> Field<Strict, E> {
            scalar(Value::from(v))
        }
        fn visit_f64<E: serde::de::Error>(self, v: f64) -> Field<Strict, E> {
            scalar(Value::from(v))
        }
        fn visit_str<E: serde::de::Error>(self, v: &str) -> Field<Strict, E> {
            scalar(Value::from(v))
        }
        fn visit_unit<E: serde::de::Error>(self) -> Field<Strict, E> {
            scalar(Value::Null)
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Field<Strict, A::Error> {
            let mut items = Vec::new();
            let mut duplicate = None;
            while let Some(item) = seq.next_element::<Strict>()? {
                duplicate = duplicate.or(item.duplicate);
                items.push(item.value);
            }
            Ok(Strict {
                value: Value::Array(items),
                duplicate,
            })
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Field<Strict, A::Error> {
            let mut object = Map::new();
            let mut duplicate = None;
            while let Some(key) = map.next_key::<String>()? {
                let item = map.next_value::<Strict>()?;
                duplicate = duplicate.or(item.duplicate);
                if object.contains_key(&key) {
                    duplicate = duplicate.or(Some(key.clone()));
                }
                object.insert(key, item.value);
            }
            Ok(Strict {
                value: Value::Object(object),
                duplicate,
            })
        }
    }

    /// Decode the native recording corpus while preserving duplicate-key errors.
    pub(crate) fn parse_bundled_text(text: &str) -> Result<Value> {
        let parsed: Strict =
            serde_json::from_str(text).map_err(|cause| invalid(cause.to_string()))?;
        match parsed.duplicate {
            Some(key) => Err(invalid(format!("duplicate object key {key}"))),
            None => Ok(parsed.value),
        }
    }

    fn verify_cursor_free_screen(screen: &Map<String, Value>) -> Result<()> {
        require(
            ["alternate_screen", "cursor_row", "cursor_col"]
                .iter()
                .all(|field| screen[*field].is_null()),
            "a cursor-free fixture records null cursor and screen mode together",
        )?;
        require(
            screen
                .get("multiplexer")
                .is_some_and(|value| value == "herdr"),
            "a cursor-free fixture is a herdr capture",
        )
    }

    pub(in crate::coding_agent) fn verify_bundled_screen(screen: &Value) -> Result<()> {
        let optional = [
            "composer_evidence",
            "notification_evidence",
            "cell_backgrounds",
            "cell_styles",
            "multiplexer",
            "painted_cols",
        ];
        let fields = ["native_version"]
            .into_iter()
            .chain(SCREEN_FIELDS)
            .chain(
                optional
                    .into_iter()
                    .filter(|field| screen.get(*field).is_some()),
            )
            .collect::<Vec<_>>();
        let m = object(screen, &fields)?;
        let backgrounds = m.contains_key("cell_backgrounds");
        let styles = m.contains_key("cell_styles");
        let rows = positive(&m["rows"])?;
        let cols = positive(&m["cols"])?;
        let painted_cols = m
            .get("painted_cols")
            .map(positive)
            .transpose()?
            .unwrap_or(cols);
        require(
            painted_cols <= cols,
            "fixture painted width exceeds its geometry",
        )?;
        m["screen_seq"]
            .as_u64()
            .ok_or_else(|| invalid("fixture screen sequence required"))?;
        if ["alternate_screen", "cursor_row", "cursor_col"]
            .iter()
            .any(|field| m[*field].is_null())
        {
            verify_cursor_free_screen(m)?;
        } else {
            require(
                !m.contains_key("multiplexer"),
                "only a cursor-free fixture names its multiplexer",
            )?;
            boolean(&m["alternate_screen"])?;
            require(
                m["cursor_row"]
                    .as_u64()
                    .is_some_and(|row| row < u64::from(rows))
                    && m["cursor_col"]
                        .as_u64()
                        .is_some_and(|col| col <= u64::from(cols)),
                "fixture cursor outside its geometry",
            )?;
        }
        let lines = array(&m["lines"])?;
        require(
            lines.len() == usize::from(rows) && lines.iter().all(Value::is_string),
            "fixture lines must cover every row",
        )?;
        let mut masked = BTreeSet::new();
        for mask in array(&m["masked_rows"])? {
            let mask = object(mask, &["row", "reason"])?;
            let row = mask["row"]
                .as_u64()
                .and_then(|row| usize::try_from(row).ok())
                .filter(|row| *row < lines.len())
                .ok_or_else(|| invalid("masked row outside fixture geometry"))?;
            require(masked.insert(row), "duplicate masked row")?;
            require(
                mask["reason"] == "reviewed_privacy",
                "masked rows require reviewed privacy",
            )?;
            require(
                lines[row].as_str().is_some_and(str::is_empty),
                "masked row must be empty",
            )?;
        }
        if backgrounds {
            verify_cell_backgrounds(&m["cell_backgrounds"], rows, painted_cols, &masked)?;
        }
        if styles {
            verify_cell_styles(&m["cell_styles"], rows, painted_cols, &masked)?;
        }
        verify_expected_observation(&m["expected_observation"])
    }

    fn verify_colour(value: &Value) -> Result<()> {
        let channel = |value: &Value| {
            value
                .as_u64()
                .filter(|n| *n <= 255)
                .ok_or_else(|| invalid("fixture colour channel outside 0..=255"))
        };
        match value.get("kind").and_then(Value::as_str) {
            Some("indexed") => {
                channel(&object(value, &["kind", "index"])?["index"])?;
            }
            Some("rgb") => {
                let m = object(value, &["kind", "r", "g", "b"])?;
                for name in ["r", "g", "b"] {
                    channel(&m[name])?;
                }
            }
            _ => return Err(invalid("fixture colour must be indexed or rgb")),
        }
        Ok(())
    }

    fn verify_cell_styles(
        value: &Value,
        rows: u16,
        cols: u16,
        masked: &BTreeSet<usize>,
    ) -> Result<()> {
        let index = |value: &Value, bound: u64| {
            value
                .as_u64()
                .filter(|n| *n <= bound)
                .ok_or_else(|| invalid("style run coordinate outside its geometry"))
        };
        let mut spans = BTreeMap::<u64, Vec<(u64, u64)>>::new();
        for run in array(value)? {
            let fields = ["row", "start_col", "end_col", "faint", "foreground"]
                .into_iter()
                .chain(
                    ["bold", "inverse"]
                        .into_iter()
                        .filter(|key| run.get(*key).is_some()),
                )
                .collect::<Vec<_>>();
            let run = object(run, &fields)?;
            let row = index(&run["row"], u64::from(rows) - 1)?;
            let start = index(&run["start_col"], u64::from(cols))?;
            let end = index(&run["end_col"], u64::from(cols))?;
            require(start < end, "style run requires start below end")?;
            require(
                !masked.contains(&usize::try_from(row).expect("bounded row")),
                "style run inside a masked row",
            )?;
            let faint = boolean(&run["faint"])?;
            let bold = run.get("bold").map(boolean).transpose()?.unwrap_or(false);
            let inverse = run
                .get("inverse")
                .map(boolean)
                .transpose()?
                .unwrap_or(false);
            let foreground = &run["foreground"];
            if !foreground.is_null() {
                verify_colour(foreground)?;
            }
            require(
                bold || faint || inverse || !foreground.is_null(),
                "style run requires a non-default attribute",
            )?;
            spans.entry(row).or_default().push((start, end));
        }
        for runs in spans.values_mut() {
            runs.sort_unstable();
            require(
                runs.windows(2).all(|pair| pair[0].1 <= pair[1].0),
                "style runs overlap",
            )?;
        }
        Ok(())
    }
    const SCREEN_FIELDS: [&str; 9] = [
        "rows",
        "cols",
        "alternate_screen",
        "screen_seq",
        "cursor_row",
        "cursor_col",
        "lines",
        "masked_rows",
        "expected_observation",
    ];

    const EXPECTED_OBSERVATION_KEYS: [&str; 4] =
        ["observe", "director", "composer_text", "answers"];

    /// The keys of an observation object, in the order the guard compares them.
    const OBSERVATION_KEYS: [&str; 7] = [
        "kind",
        "rule_id",
        "match_evidence",
        "operation",
        "choices",
        "verified_noninteraction",
        "continues_rule_id",
    ];

    fn verify_expected_observation(value: &Value) -> Result<()> {
        let entries = object(value, &EXPECTED_OBSERVATION_KEYS)?;
        object(&entries["observe"], &OBSERVATION_KEYS)?;
        if !entries["director"].is_null() {
            object(&entries["director"], &OBSERVATION_KEYS)?;
        }
        if !entries["composer_text"].is_null() {
            object(&entries["composer_text"], &["mode_prefix", "segments"])?;
        }
        for answer in entries["answers"]
            .as_object()
            .ok_or_else(|| invalid("object required"))?
            .values()
        {
            object(answer, &["focused_choice_id"])?;
        }
        Ok(())
    }

    pub(super) fn observation_kind_name(kind: ObservationKind) -> &'static str {
        match kind {
            ObservationKind::Interaction(class) => class.as_str(),
            ObservationKind::PermissionContinuation => "permission_continuation",
            ObservationKind::ComposerEmpty => "composer_empty",
            ObservationKind::ComposerText => "composer_text",
            ObservationKind::Unknown => "unknown",
        }
    }

    fn observation_value(observation: &ScreenObservation) -> Value {
        json!({
            "kind": observation_kind_name(observation.kind),
            "rule_id": observation.rule_id,
            "match_evidence": match observation.match_evidence {
                MatchEvidence::Complete => "complete",
                MatchEvidence::Conflicting => "conflicting",
                MatchEvidence::Absent => "absent",
            },
            "operation": observation.raw_evidence["operation"],
            "choices": observation.raw_evidence["choices"],
            "verified_noninteraction": observation.verified_noninteraction,
            "continues_rule_id": observation.continues_rule_id,
        })
    }

    /// Consecutive characters of a text segment form one string item.
    pub(in crate::coding_agent) fn composer_text_value(text: &ComposerText) -> Value {
        let segments = text
            .segments
            .iter()
            .map(|segment| match segment {
                Segment::Text(items) => {
                    let mut values = Vec::new();
                    let mut run = String::new();
                    for item in items {
                        match item {
                            TextItem::Char(c) => run.push(*c),
                            TextItem::Break | TextItem::RowJoin { .. } => {
                                if !run.is_empty() {
                                    values.push(json!(std::mem::take(&mut run)));
                                }
                                values.push(json!({"break": true}));
                            }
                        }
                    }
                    if !run.is_empty() {
                        values.push(json!(run));
                    }
                    json!({"kind": "text", "items": values})
                }
                Segment::Scalars(count) => json!({"kind": "scalars", "count": count}),
                Segment::Lines(count) => json!({"kind": "lines", "count": count}),
            })
            .collect::<Vec<_>>();
        json!({"mode_prefix": text.mode_prefix, "segments": segments})
    }

    /// Project all detection entry points in the shape recorded in `expected_observation`.
    pub(crate) fn expected_observation(backend: CodingAgent, screen: &Value) -> Result<Value> {
        let snapshot = replay_captured_value(screen);
        let detector = Detector::new(backend, None);
        let observed = detector.observe(&snapshot)?;
        let director = observation_value(
            &detector
                .inspect_composer(
                    &snapshot,
                    ComposerContext {
                        source: ComposerSource::Director(backend.native_director_pty()),
                        phase: ComposerPhase::Admission,
                        operation: ComposerOperation::Prompt,
                        fit_cols: snapshot.cols,
                        expected: None,
                    },
                )?
                .observation,
        );
        let composer_text = detector
            .composer_text(&snapshot)?
            .map_or(Value::Null, |text| composer_text_value(&text));
        let mut answers = Map::new();
        let plans = detector.answer_plans(&observed.rule_id);
        for matched in detector.match_answers(&snapshot, &observed, &plans)? {
            answers.insert(
                matched.plan().capability().answer_rule_id().to_owned(),
                json!({"focused_choice_id": matched.focused_choice_id()}),
            );
        }
        Ok(json!({
            "observe": observation_value(&observed),
            "director": director,
            "composer_text": composer_text,
            "answers": answers,
        }))
    }

    /// The first key path, in comparison order, where `recorded` differs from `computed`.
    pub(crate) fn expected_observation_difference(
        recorded: &Value,
        computed: &Value,
    ) -> Option<String> {
        for entry in EXPECTED_OBSERVATION_KEYS {
            let (recorded, computed) = (&recorded[entry], &computed[entry]);
            if recorded == computed {
                continue;
            }
            if recorded.is_object()
                && computed.is_object()
                && matches!(entry, "observe" | "director")
                && let Some(key) = OBSERVATION_KEYS
                    .iter()
                    .find(|key| recorded[**key] != computed[**key])
            {
                return Some(format!("{entry}.{key}"));
            }
            return Some(entry.to_owned());
        }
        None
    }

    fn verify_cell_backgrounds(
        value: &Value,
        rows: u16,
        cols: u16,
        masked: &BTreeSet<usize>,
    ) -> Result<()> {
        let index = |value: &Value, bound: u64| {
            value
                .as_u64()
                .filter(|n| *n <= bound)
                .ok_or_else(|| invalid("background run coordinate outside its geometry"))
        };
        let mut spans = BTreeMap::<u64, Vec<(u64, u64)>>::new();
        for run in array(value)? {
            let run = object(run, &["row", "start_col", "end_col", "bg"])?;
            let row = index(&run["row"], u64::from(rows) - 1)?;
            let start = index(&run["start_col"], u64::from(cols))?;
            let end = index(&run["end_col"], u64::from(cols))?;
            require(start < end, "background run requires start below end")?;
            require(
                !masked.contains(&usize::try_from(row).expect("bounded row")),
                "background run inside a masked row",
            )?;
            let bg = &run["bg"];
            match bg.get("kind").and_then(Value::as_str) {
                Some("indexed") => {
                    let m = object(bg, &["kind", "index"])?;
                    index(&m["index"], 255)?;
                }
                Some("rgb") => {
                    let m = object(bg, &["kind", "r", "g", "b"])?;
                    for channel in ["r", "g", "b"] {
                        index(&m[channel], 255)?;
                    }
                }
                _ => return Err(invalid("background run requires a non-default colour")),
            }
            spans.entry(row).or_default().push((start, end));
        }
        for runs in spans.values_mut() {
            runs.sort_unstable();
            require(
                runs.windows(2).all(|pair| pair[0].1 <= pair[1].0),
                "background runs overlap",
            )?;
        }
        Ok(())
    }

    #[derive(Deserialize)]
    struct ProvenanceScreen {
        #[serde(rename = "native_version")]
        _native_version: NativeVersion,
        #[serde(default, deserialize_with = "present")]
        composer_evidence: Option<Vec<ComposerEvidence>>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum EvidenceMultiplexer {
        Tmux,
        Herdr,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum NotificationRole {
        Member,
        Director,
    }

    impl NotificationRole {
        fn subject(self) -> &'static str {
            match self {
                Self::Member => "notification/member",
                Self::Director => "notification/director",
            }
        }
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum NotificationKind {
        Single,
        Part,
        Hold,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct NotificationEvidence {
        role: NotificationRole,
        multiplexer: EvidenceMultiplexer,
        kind: NotificationKind,
        literal: String,
    }

    static NOTIFICATION_ENVELOPE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(\[cafleet #[1-9][0-9]* from #[1-9][0-9]*\] resume your work if something was running) \| (body|part): (.+)\z")
            .expect("notification envelope pattern")
    });
    static NOTIFICATION_PART: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(.+) \[([1-9][0-9]*)/([1-9][0-9]*)\]\z").expect("notification part pattern")
    });
    const NOTIFICATION_SCALARS: usize = 512;

    struct NotificationPart<'a> {
        envelope: &'a str,
        payload: &'a str,
        index: usize,
        total: usize,
    }

    #[derive(Default)]
    struct NotificationBoundary<'a> {
        geometry: Option<(u16, u16)>,
        singles: usize,
        holds: usize,
        parts: Vec<NotificationPart<'a>>,
    }

    impl<'a> NotificationBoundary<'a> {
        fn record(
            &mut self,
            record: &'a NotificationEvidence,
            boundary: usize,
            allowed: bool,
            label: &str,
        ) -> Result<String> {
            let parsed = NOTIFICATION_ENVELOPE
                .captures(&record.literal)
                .ok_or_else(|| invalid(format!("{label}: invalid notification envelope")))?;
            let envelope = parsed
                .get(1)
                .expect("notification envelope capture")
                .as_str();
            let body = parsed.get(3).expect("notification body capture").as_str();
            let scalar_count = record.literal.chars().count();
            match record.kind {
                NotificationKind::Single => {
                    require(
                        &parsed[2] == "body" && scalar_count == boundary && allowed,
                        &format!("{label}: expected a fitting {boundary}-scalar single"),
                    )?;
                    self.singles += 1;
                }
                NotificationKind::Part => {
                    require(
                        &parsed[2] == "part" && scalar_count <= boundary && allowed,
                        &format!("{label}: part exceeds its limit or has the wrong tag"),
                    )?;
                    let suffix = NOTIFICATION_PART
                        .captures(body)
                        .ok_or_else(|| invalid(format!("{label}: invalid part suffix")))?;
                    let number = |field: usize| {
                        suffix[field]
                            .parse::<usize>()
                            .map_err(|cause| invalid(format!("{label}: {cause}")))
                    };
                    let (index, total) = (number(2)?, number(3)?);
                    require(
                        total >= 2 && index <= total,
                        &format!("{label}: part index outside the series"),
                    )?;
                    self.parts.push(NotificationPart {
                        envelope,
                        payload: suffix
                            .get(1)
                            .expect("notification payload capture")
                            .as_str(),
                        index,
                        total,
                    });
                }
                NotificationKind::Hold => {
                    require(
                        &parsed[2] == "body" && scalar_count == boundary + 1,
                        &format!("{label}: hold requires a single one scalar above the boundary"),
                    )?;
                    self.holds += 1;
                }
            }
            let first = body.chars().next().expect("nonempty notification body");
            Ok(format!("{envelope} | part: {first} [1/2]"))
        }

        fn validate(&mut self, boundary: usize, label: &str) -> Result<()> {
            require(
                self.singles == 1,
                &format!("{label}: one boundary single required"),
            )?;
            if self.holds == 1 && self.parts.is_empty() {
                return Ok(());
            }
            require(
                self.holds == 0,
                &format!("{label}: conflicting overflow evidence"),
            )?;
            self.parts.sort_unstable_by_key(|part| part.index);
            let first = self
                .parts
                .first()
                .ok_or_else(|| invalid(format!("{label}: missing overflow evidence")))?;
            require(
                first.total == self.parts.len()
                    && self.parts.iter().zip(1..).all(|(part, index)| {
                        part.index == index
                            && part.total == first.total
                            && part.envelope == first.envelope
                    }),
                &format!("{label}: expected one complete multipart series"),
            )?;
            let single_prefix = format!("{} | body: ", first.envelope);
            let single_scalars = single_prefix.chars().count()
                + self
                    .parts
                    .iter()
                    .map(|part| part.payload.chars().count())
                    .sum::<usize>();
            require(
                single_scalars == boundary + 1,
                &format!(
                    "{label}: reassembled single has {single_scalars} scalars, expected {}",
                    boundary + 1
                ),
            )
        }
    }

    fn replay_notification(
        backend: CodingAgent,
        screen: &Value,
        source: ComposerSource<'_>,
        evidence: &NotificationEvidence,
        frame: LiteralFraming,
        minimum_part: &str,
        label: &str,
    ) -> Result<(u16, u16)> {
        let snapshot = replay_captured_value(screen);
        let detector = Detector::new(backend, None);
        let chunks = [evidence.literal.as_str()];
        let hold = matches!(evidence.kind, NotificationKind::Hold);
        let inspected = detector.inspect_composer(
            &snapshot,
            ComposerContext {
                source,
                phase: if hold {
                    ComposerPhase::Admission
                } else {
                    ComposerPhase::PreSubmit
                },
                operation: ComposerOperation::Prompt,
                fit_cols: snapshot.cols,
                expected: (!hold).then_some(ExpectedComposer {
                    chunks: &chunks,
                    require_visible_literal: true,
                }),
            },
        )?;
        let editor = inspected
            .editor
            .as_ref()
            .ok_or_else(|| invalid(format!("{label}: expected a native editor")))?;
        verify_unmasked_composer(label, screen, editor.editable)?;
        let matching = match evidence.kind {
            NotificationKind::Single | NotificationKind::Part => {
                if inspected.comparison == CompareOutcome::Complete {
                    true
                } else if let Some(text) = detector.composer_text(&snapshot)? {
                    let draft = backend
                        .native_draft_match(&snapshot)?
                        .expect("extracted text has native draft bounds");
                    editor.mode == ComposerMode::Chat
                        && draft.region.top == editor.editable.top
                        && draft.composer_bottom == Some(editor.editable.bottom)
                        && !text.clipped
                        && !text.explicit_scroll
                        && text
                            .segments
                            .iter()
                            .all(|segment| matches!(segment, Segment::Text(_)))
                        && text.compare_legacy(&chunks) == CompareOutcome::Complete
                } else {
                    false
                }
            }
            NotificationKind::Hold => {
                inspected.observation.kind == ObservationKind::ComposerEmpty
                    && inspected
                        .notification()
                        .is_some_and(|draft| draft.admission && draft.text.is_empty())
                    && inspected.insertion(&evidence.literal, frame).is_none()
                    && inspected.insertion(minimum_part, frame).is_none()
            }
        };
        require(
            inspected.guard == ComposerGuard::Clear && matching,
            &format!(
                "{label}: editor could not verify the notification ({} / {})",
                inspected.layout_name(),
                inspected.after_name()
            ),
        )?;
        Ok((snapshot.rows, snapshot.cols))
    }

    pub(crate) fn validate_notification_fixtures(files: &[(CodingAgent, Value)]) -> Result<()> {
        let mut replay_errors = Vec::new();
        for &(backend, ref file) in files {
            let prompt = backend
                .composer_plan(ComposerOperation::Prompt)
                .expect("notification recipient has a prompt plan");
            let director = backend.native_director_pty();
            let screens = file["screens"]
                .as_object()
                .ok_or_else(|| invalid("object required"))?;
            let evidence = screens
                .iter()
                .filter_map(|(id, screen)| {
                    screen.get("notification_evidence").map(|value| {
                        NotificationEvidence::deserialize(value)
                            .map(|evidence| (id.as_str(), evidence))
                            .map_err(|cause| invalid(format!("{id}: {cause}")))
                    })
                })
                .collect::<Result<BTreeMap<_, _>>>()?;
            let mut cited = BTreeSet::new();
            for (role, source, frame, plain_limit) in [
                (
                    NotificationRole::Member,
                    ComposerSource::Member,
                    prompt.literal_framing,
                    prompt.plain_literal_limit,
                ),
                (
                    NotificationRole::Director,
                    ComposerSource::Director(director),
                    director.literal_framing,
                    director.plain_limit,
                ),
            ] {
                let subject = role.subject();
                let boundary = match (frame, plain_limit) {
                    (LiteralFraming::Plain, Some(limit)) => {
                        usize::try_from(limit.max.get().min(NOTIFICATION_SCALARS as u64))
                            .expect("notification limit fits in usize")
                    }
                    _ => NOTIFICATION_SCALARS,
                };
                let mut groups = BTreeMap::<_, NotificationBoundary<'_>>::new();
                let ids = file["citations"][subject].as_array().ok_or_else(|| {
                    invalid(format!(
                        "{} / {subject}: notification citations required",
                        backend.name()
                    ))
                })?;
                for id in ids {
                    let id = id
                        .as_str()
                        .ok_or_else(|| invalid(format!("{subject}: expected screen ID")))?;
                    let label = format!("{} / {subject} / {id}", backend.name());
                    let record = evidence.get(id).ok_or_else(|| {
                        invalid(format!("{label}: notification evidence required"))
                    })?;
                    require(
                        record.role == role && cited.insert(id),
                        &format!("{label}: notification role or citation differs"),
                    )?;
                    let screen = &screens[id];
                    require(
                        screen.get("multiplexer").is_none_or(|mux| {
                            mux == "herdr" && record.multiplexer == EvidenceMultiplexer::Herdr
                        }),
                        &format!("{label}: notification multiplexer differs from capture"),
                    )?;
                    let allowed = frame != LiteralFraming::Plain
                        || match role {
                            NotificationRole::Member => {
                                prompt.plain_literal_allowed(&record.literal)
                            }
                            NotificationRole::Director => {
                                director.plain_literal_allowed(&record.literal)
                            }
                        };
                    let group = groups.entry(record.multiplexer).or_default();
                    let minimum_part = group.record(record, boundary, allowed, &label)?;
                    let replay = replay_notification(
                        backend,
                        screen,
                        source,
                        record,
                        frame,
                        &minimum_part,
                        &label,
                    );
                    match replay {
                        Ok(geometry) => require(
                            *group.geometry.get_or_insert(geometry) == geometry,
                            &format!("{label}: geometry changed during boundary measurement"),
                        )?,
                        Err(cause) => replay_errors.push(cause.message().into_owned()),
                    }
                }
                for mux in [EvidenceMultiplexer::Tmux, EvidenceMultiplexer::Herdr] {
                    let label = format!("{} / {subject} / {mux:?}", backend.name());
                    groups
                        .get_mut(&mux)
                        .ok_or_else(|| {
                            invalid(format!("{label}: missing native notification fixtures"))
                        })?
                        .validate(boundary, &label)?;
                }
            }
            require(
                cited.len() == evidence.len(),
                &format!("{}: uncited notification evidence", backend.name()),
            )?;
        }
        require(replay_errors.is_empty(), &replay_errors.join("\n"))
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum ComposerEvidenceKind {
        Framing,
        PlainLimit,
        PostSubmit,
        UnsubmittedLiteral,
        Geometry,
        GeometryHold,
    }

    /// The observation eligibility a `geometry_hold` screen classifies with.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
    enum HoldEligibility {
        #[serde(rename = "hold:geometry")]
        HoldGeometry,
        #[serde(rename = "composer_empty")]
        ComposerEmpty,
    }

    /// The literal written before a pre-submit screen was captured: the text itself, or
    /// `prefix` followed by `repeat` written `count` times.
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum ExpectedLiteral {
        Text(String),
        Repeated(RepeatedLiteral),
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RepeatedLiteral {
        repeat: NonBlank,
        count: std::num::NonZeroU64,
        prefix: String,
    }

    impl ExpectedLiteral {
        fn text(&self) -> String {
            match self {
                Self::Text(text) => text.clone(),
                Self::Repeated(repeated) => {
                    let count = usize::try_from(repeated.count.get())
                        .expect("a repeat count fits in memory");
                    format!("{}{}", repeated.prefix, repeated.repeat.0.repeat(count))
                }
            }
        }
    }

    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
    enum ComposerEvidence {
        Framing {
            operation: ComposerOperation,
            multiplexer: EvidenceMultiplexer,
            literal_framing: LiteralFraming,
        },
        PlainLimit {
            operation: ComposerOperation,
            multiplexer: EvidenceMultiplexer,
            #[serde(deserialize_with = "Option::deserialize")]
            plain_literal_limit: Option<PlainLiteralLimit>,
        },
        PostSubmit {
            operation: ComposerOperation,
            multiplexer: EvidenceMultiplexer,
        },
        UnsubmittedLiteral {
            operation: ComposerOperation,
            multiplexer: EvidenceMultiplexer,
            expected_literal: ExpectedLiteral,
        },
        Geometry {
            operation: ComposerOperation,
            multiplexer: EvidenceMultiplexer,
            text_columns: i64,
            visible_text_rows: u64,
            text_rows: u64,
            /// The literal typed into an unreadable `Partial` screen, which shows no text.
            #[serde(default, deserialize_with = "present")]
            typed_literal: Option<ExpectedLiteral>,
            /// The `composer.text` rule an unreadable screen fits, since none is selected there.
            #[serde(default, deserialize_with = "present")]
            rule_id: Option<NonBlank>,
        },
        GeometryHold {
            operation: ComposerOperation,
            multiplexer: EvidenceMultiplexer,
            expected_eligibility: HoldEligibility,
        },
    }

    impl ComposerEvidence {
        /// The literal of a pre-submit record; the screen shows it typed and unsubmitted.
        fn expected_literal(&self) -> Option<&ExpectedLiteral> {
            match self {
                Self::UnsubmittedLiteral {
                    expected_literal, ..
                } => Some(expected_literal),
                Self::Framing { .. }
                | Self::PlainLimit { .. }
                | Self::PostSubmit { .. }
                | Self::Geometry { .. }
                | Self::GeometryHold { .. } => None,
            }
        }

        fn identity(&self) -> (ComposerOperation, EvidenceMultiplexer, ComposerEvidenceKind) {
            match self {
                Self::Framing {
                    operation,
                    multiplexer,
                    ..
                } => (*operation, *multiplexer, ComposerEvidenceKind::Framing),
                Self::PlainLimit {
                    operation,
                    multiplexer,
                    ..
                } => (*operation, *multiplexer, ComposerEvidenceKind::PlainLimit),
                Self::PostSubmit {
                    operation,
                    multiplexer,
                } => (*operation, *multiplexer, ComposerEvidenceKind::PostSubmit),
                Self::UnsubmittedLiteral {
                    operation,
                    multiplexer,
                    ..
                } => (
                    *operation,
                    *multiplexer,
                    ComposerEvidenceKind::UnsubmittedLiteral,
                ),
                Self::Geometry {
                    operation,
                    multiplexer,
                    ..
                } => (*operation, *multiplexer, ComposerEvidenceKind::Geometry),
                Self::GeometryHold {
                    operation,
                    multiplexer,
                    ..
                } => (*operation, *multiplexer, ComposerEvidenceKind::GeometryHold),
            }
        }

        fn matches_plan(&self, plan: &ProvenanceSubmission) -> bool {
            match self {
                Self::Framing {
                    literal_framing, ..
                } => *literal_framing == plan.literal_framing,
                Self::PlainLimit {
                    plain_literal_limit,
                    ..
                } => *plain_literal_limit == plan.plain_literal_limit,
                Self::PostSubmit { .. }
                | Self::UnsubmittedLiteral { .. }
                | Self::Geometry { .. }
                | Self::GeometryHold { .. } => true,
            }
        }
    }

    struct ProvenanceDirectorPty {
        fixture_ids: Vec<String>,
        literal_framing: LiteralFraming,
        plain_limit: Option<PlainLiteralLimit>,
    }

    /// The 4000-scalar inline preview limit, which a null Director `plain_limit` names.
    const INLINE_PREVIEW_SCALARS: u64 = 4000;

    impl ProvenanceDirectorPty {
        fn limit_length(&self, literal: &str) -> u64 {
            let length = match self.plain_limit.map(|limit| limit.unit) {
                Some(LiteralUnit::Bytes) => literal.len(),
                Some(LiteralUnit::Scalars) | None => literal.chars().count(),
            };
            u64::try_from(length).expect("a literal length fits in u64")
        }

        fn limit_max(&self) -> u64 {
            self.plain_limit
                .map_or(INLINE_PREVIEW_SCALARS, |limit| limit.max.get())
        }

        /// Each listed multiplexer has a cited prompt pre-submit fixture whose literal is
        /// exactly `plain_limit` long.
        fn validate_limit_fixtures(
            &self,
            backend: &str,
            screens: &BTreeMap<String, ProvenanceScreen>,
        ) -> Result<()> {
            for multiplexer in &[EvidenceMultiplexer::Tmux, EvidenceMultiplexer::Herdr] {
                let measured = self.fixture_ids.iter().any(|id| {
                    screens[id]
                        .composer_evidence
                        .iter()
                        .flatten()
                        .any(|record| {
                            let (operation, recorded, _) = record.identity();
                            operation == ComposerOperation::Prompt
                                && recorded == *multiplexer
                                && record.expected_literal().is_some_and(|literal| {
                                    self.limit_length(&literal.text()) == self.limit_max()
                                })
                        })
                });
                require(
                    measured,
                    &format!("director delivery for {backend} requires a measured plain_limit"),
                )?;
            }
            Ok(())
        }

        /// Every cited prompt framing record names the declared framing, and a bracketed
        /// delivery cites bracketed framing and post-submit evidence on each multiplexer.
        fn validate_framing_fixtures(
            &self,
            backend: &str,
            screens: &BTreeMap<String, ProvenanceScreen>,
        ) -> Result<()> {
            let message =
                format!("director delivery for {backend} requires a measured literal_framing");
            let mut framed = BTreeSet::new();
            let mut submitted = BTreeSet::new();
            for id in &self.fixture_ids {
                for record in screens[id].composer_evidence.iter().flatten() {
                    match record {
                        ComposerEvidence::Framing {
                            operation: ComposerOperation::Prompt,
                            multiplexer,
                            literal_framing,
                        } => {
                            require(*literal_framing == self.literal_framing, &message)?;
                            framed.insert(*multiplexer);
                        }
                        ComposerEvidence::PostSubmit {
                            operation: ComposerOperation::Prompt,
                            multiplexer,
                        } => {
                            submitted.insert(*multiplexer);
                        }
                        _ => {}
                    }
                }
            }
            if self.literal_framing == LiteralFraming::BracketedPaste {
                for multiplexer in &[EvidenceMultiplexer::Tmux, EvidenceMultiplexer::Herdr] {
                    require(
                        framed.contains(multiplexer) && submitted.contains(multiplexer),
                        &message,
                    )?;
                }
            }
            Ok(())
        }
    }

    struct ProvenanceSubmission {
        fixture_ids: Vec<String>,
        literal_framing: LiteralFraming,
        plain_literal_limit: Option<PlainLiteralLimit>,
    }

    impl ProvenanceSubmission {
        fn validate_evidence(
            &self,
            operation: ComposerOperation,
            screens: &BTreeMap<String, ProvenanceScreen>,
        ) -> Result<()> {
            let mut coverage = BTreeSet::new();
            for id in &self.fixture_ids {
                let screen = &screens[id];
                let mut records = screen
                    .composer_evidence
                    .iter()
                    .flatten()
                    .filter(|record| record.identity().0 == operation)
                    .peekable();
                require(
                    records.peek().is_some(),
                    &format!(
                        "{id}: missing {} measurement evidence",
                        operation_name(operation)
                    ),
                )?;
                for record in records {
                    let (_, multiplexer, kind) = record.identity();
                    require(
                        record.matches_plan(self),
                        &format!(
                            "composer evidence {id} for {operation:?}/{multiplexer:?}/{kind:?} must match its selected plan"
                        ),
                    )?;
                    coverage.insert((multiplexer, kind));
                }
            }
            for multiplexer in [EvidenceMultiplexer::Tmux, EvidenceMultiplexer::Herdr] {
                for kind in [
                    ComposerEvidenceKind::Framing,
                    ComposerEvidenceKind::PlainLimit,
                    ComposerEvidenceKind::PostSubmit,
                    ComposerEvidenceKind::UnsubmittedLiteral,
                ] {
                    require(
                        coverage.contains(&(multiplexer, kind)),
                        &format!(
                            "composer {operation:?}/{multiplexer:?}/{kind:?} evidence required"
                        ),
                    )?;
                }
            }
            Ok(())
        }
    }

    fn legacy_codex_post_submit(
        screen: &Value,
        snapshot: &ScreenSnapshot,
    ) -> Option<[ScreenRegion; 2]> {
        let (row, 2) = snapshot.cursor? else {
            return None;
        };
        let footer = row.checked_add(3)?;
        if screen["native_version"] != "0.167.0"
            || snapshot.alternate_screen != Some(true)
            || row == 0
            || footer != snapshot.rows - 1
        {
            return None;
        }
        let lines = screen["lines"].as_array()?;
        let line = |row| lines[usize::from(row)].as_str().unwrap().trim_end();
        let status = row + 2;
        let warnings = line(footer)
            .strip_prefix("  ← for agents · ? for shortcuts")?
            .trim_start()
            .strip_prefix("⚠ ")?
            .strip_suffix(" warnings · f2 to view")?;
        (line(row) == "› Ask Codex to do anything"
            && line(row - 1).is_empty()
            && line(row + 1).is_empty()
            && line(status).is_empty()
            && screen["masked_rows"]
                .as_array()?
                .iter()
                .any(|mask| mask["row"] == status)
            && screen["cell_styles"]
                .as_array()
                .into_iter()
                .flatten()
                .all(|style| style["row"] != row)
            && !warnings.is_empty()
            && warnings.bytes().all(|byte| byte.is_ascii_digit()))
        .then_some([
            ScreenRegion {
                top: row - 1,
                bottom: status,
            },
            ScreenRegion {
                top: footer,
                bottom: footer + 1,
            },
        ])
    }

    fn validate_post_submit(
        backend: CodingAgent,
        detector: &Detector,
        id: &str,
        screen: &Value,
        operation: ComposerOperation,
        cited_by_director: bool,
    ) -> Result<()> {
        let snapshot = replay_captured_value(screen);
        let member = snapshot.cursor.is_some().then_some(ComposerSource::Member);
        let director = (member.is_none()
            || (cited_by_director && operation == ComposerOperation::Prompt))
            .then(|| ComposerSource::Director(backend.native_director_pty()));
        let label = format!(
            "post-submit fixture {} / {id} / {}",
            backend.name(),
            operation_name(operation)
        );
        for source in member.into_iter().chain(director) {
            let inspected = detector.inspect_composer(
                &snapshot,
                ComposerContext {
                    source,
                    phase: ComposerPhase::Verify,
                    operation,
                    fit_cols: snapshot.cols,
                    expected: None,
                },
            )?;
            let observed = inspected.observation;
            let held = observed.kind == ObservationKind::Unknown
                && inspected.guard == ComposerGuard::Clear
                && inspected.occupancy != ComposerOccupancy::Draft;
            let region = if observed.kind == ObservationKind::ComposerEmpty
                && observed.verified_noninteraction
            {
                observed.matched_region
            } else if held {
                backend
                    .native_empty_matches(&snapshot)?
                    .into_iter()
                    .filter(|matched| {
                        inspected.editor.as_ref().is_none_or(|editor| {
                            (matched.region.top..matched.region.bottom)
                                .contains(&editor.editable.top)
                        })
                    })
                    .map(|matched| matched.region)
                    .max_by_key(|region| region.top)
            } else {
                None
            };
            if let Some(region) = region {
                verify_unmasked_composer(&label, screen, region)?;
            } else if held
                && backend == CodingAgent::Codex
                && let Some(regions) = legacy_codex_post_submit(screen, &snapshot)
            {
                for region in regions {
                    verify_unmasked_composer(&label, screen, region)?;
                }
            } else {
                return Err(invalid(format!("{label} requires empty editor evidence")));
            }
        }
        Ok(())
    }

    pub(crate) fn validate_provenance(files: &[(CodingAgent, Value)]) -> Result<()> {
        for (backend, file) in files {
            let name = backend.name();
            let detector = Detector::new(*backend, None);
            let director_citations = array(&file["citations"]["director_pty"])?;
            let screens = BTreeMap::<String, ProvenanceScreen>::deserialize(&file["screens"])
                .map_err(|cause| invalid(format!("{name}: {cause}")))?;
            for (id, screen) in &screens {
                if let Some(evidence) = &screen.composer_evidence {
                    require(
                        !evidence.is_empty(),
                        &format!("{name} / {id}: present composer evidence must be nonempty"),
                    )?;
                    let mut claims = BTreeSet::new();
                    for record in evidence {
                        require(
                            claims.insert(record.identity()),
                            &format!(
                                "{name} / {id}: duplicate operation/multiplexer/evidence kind"
                            ),
                        )?;
                        if let ComposerEvidence::PostSubmit { operation, .. } = record {
                            validate_post_submit(
                                *backend,
                                &detector,
                                id,
                                &file["screens"][id],
                                *operation,
                                director_citations.iter().any(|cited| cited == id),
                            )?;
                        }
                    }
                    let kinds = claims
                        .iter()
                        .map(|(_, _, kind)| *kind)
                        .collect::<BTreeSet<_>>();
                    require(
                        !kinds.contains(&ComposerEvidenceKind::GeometryHold)
                            || !(kinds.contains(&ComposerEvidenceKind::Geometry)
                                || kinds.contains(&ComposerEvidenceKind::UnsubmittedLiteral)),
                        &format!("{name} / {id}: conflicting geometry_hold evidence"),
                    )?;
                }
            }
            let citations = |subject: &str| -> Result<Vec<String>> {
                Vec::<String>::deserialize(&file["citations"][subject])
                    .map_err(|cause| invalid(format!("{name} / {subject}: {cause}")))
            };
            for operation in [ComposerOperation::Prompt, ComposerOperation::Exec] {
                if let Some(plan) = backend.composer_plan(operation) {
                    let subject = format!("submission/{}", operation_name(operation));
                    ProvenanceSubmission {
                        fixture_ids: citations(&subject)?,
                        literal_framing: plan.literal_framing,
                        plain_literal_limit: plan.plain_literal_limit,
                    }
                    .validate_evidence(operation, &screens)
                    .map_err(|cause| invalid(format!("{name} / {subject}: {}", cause.message())))?;
                }
            }
            let pty = backend.native_director_pty();
            let director = ProvenanceDirectorPty {
                fixture_ids: citations("director_pty")?,
                literal_framing: pty.literal_framing,
                plain_limit: pty.plain_limit,
            };
            director.validate_limit_fixtures(name, &screens)?;
            director.validate_framing_fixtures(name, &screens)?;
        }
        Ok(())
    }

    /// Whether `record`'s rendered literal fits the visible text rows `V₀` of the screen's live
    /// composer; a screen without one is fitted whole.
    fn literal_fits(
        backend: CodingAgent,
        live: Option<&crate::coding_agent::geometry::LiveComposer>,
        record: &PreSubmitRecord,
    ) -> Result<bool> {
        let Some(live) = live else {
            return Ok(true);
        };
        let framing = literal_framing(backend, record.operation)?;
        Ok(live.fits(&record.literal, framing, Headroom::Zero))
    }

    fn staged_chunks(record: &PreSubmitRecord) -> Result<[&str; 2]> {
        let prefix =
            std::str::from_utf8(record.operation.prefix()).expect("UTF-8 operation prefix");
        let body = record
            .literal
            .strip_prefix(prefix)
            .ok_or_else(|| invalid("pre-submit literal lacks its operation prefix"))?;
        Ok([prefix, body])
    }

    fn pre_submit_inspection(
        detector: &Detector,
        snapshot: &ScreenSnapshot,
        source: ComposerSource<'_>,
        record: &PreSubmitRecord,
    ) -> Result<crate::coding_agent::detector::ComposerInspection> {
        let chunks = staged_chunks(record)?;
        detector.inspect_composer(
            snapshot,
            ComposerContext {
                source,
                phase: ComposerPhase::PreSubmit,
                operation: record.operation,
                fit_cols: snapshot.cols,
                expected: Some(ExpectedComposer {
                    chunks: &chunks,
                    require_visible_literal: false,
                }),
            },
        )
    }

    fn verify_unmasked_composer(label: &str, screen: &Value, region: ScreenRegion) -> Result<()> {
        for mask in array(&screen["masked_rows"])? {
            let row = mask["row"]
                .as_u64()
                .ok_or_else(|| invalid("masked row index required"))?;
            require(
                !(u64::from(region.top)..u64::from(region.bottom)).contains(&row),
                &format!("{label} masks a composer row"),
            )?;
        }
        Ok(())
    }

    pub(crate) fn validate_pre_submit_fixtures(files: &[(CodingAgent, Value)]) -> Result<()> {
        for &(backend, ref file) in files {
            let detector = Detector::new(backend, None);
            let delivery = backend.native_director_pty();
            let director_citations = file["citations"]["director_pty"].as_array();
            for (id, screen) in file["screens"]
                .as_object()
                .ok_or_else(|| invalid("object required"))?
            {
                for record in pre_submit_records(screen)? {
                    if screen.get("lines").is_none() {
                        continue;
                    }
                    let snapshot = replay_captured_value(screen);
                    let member = snapshot.cursor.is_some().then_some(ComposerSource::Member);
                    let director = (member.is_none()
                        || (record.operation == ComposerOperation::Prompt
                            && director_citations
                                .is_some_and(|ids| ids.iter().any(|value| value == id))))
                    .then_some(ComposerSource::Director(delivery));
                    for source in member.into_iter().chain(director) {
                        let inspected =
                            pre_submit_inspection(&detector, &snapshot, source, &record)?;
                        if let Some(editor) = &inspected.editor {
                            verify_unmasked_composer(
                                &format!("pre-submit fixture {id}"),
                                screen,
                                editor.editable,
                            )?;
                        }
                        let fits = literal_fits(backend, inspected.live_composer(), &record)?;
                        let clipped = inspected
                            .editor
                            .as_ref()
                            .is_some_and(|editor| editor.clipped || editor.scrolled);
                        let projection = match source {
                            ComposerSource::Member => "observe",
                            ComposerSource::Director(_) => "director",
                        };
                        let recorded_hold = screen.get("painted_cols").is_none()
                            && screen["expected_observation"][projection]["kind"] == "unknown"
                            && inspected.observation.kind == ObservationKind::Unknown
                            && inspected.comparison == CompareOutcome::Unreadable;
                        let raw_matches = if recorded_hold
                            && let Some(text) = detector.composer_text(&snapshot)?
                        {
                            let draft = backend
                                .native_draft_match(&snapshot)?
                                .expect("extracted text has a native draft match");
                            verify_unmasked_composer(
                                &format!("pre-submit fixture {id}"),
                                screen,
                                ScreenRegion {
                                    top: draft.region.top,
                                    bottom: draft
                                        .composer_bottom
                                        .expect("a draft has an editable boundary"),
                                },
                            )?;
                            matches!(
                                text.compare(&staged_chunks(&record)?),
                                CompareOutcome::Complete | CompareOutcome::Partial
                            )
                        } else {
                            false
                        };
                        require(
                            (inspected.guard == ComposerGuard::Clear
                                && (inspected.comparison == CompareOutcome::Complete
                                    || ((!fits || clipped)
                                        && inspected.comparison == CompareOutcome::Partial)))
                                || raw_matches,
                            &format!(
                                "pre-submit fixture {id} does not render its expected_literal"
                            ),
                        )?;
                    }
                }
            }
        }
        Ok(())
    }

    /// The wrap of the rule `rule_id` (its `text_wrap`, else the `composer.text` wrap) and the
    /// literal framing of `operation`'s plan, which fit a pre-submit literal.
    fn literal_framing(
        backend: CodingAgent,
        operation: ComposerOperation,
    ) -> Result<LiteralFraming> {
        backend
            .composer_plan(operation)
            .map(|plan| plan.literal_framing())
            .ok_or_else(|| {
                invalid(format!(
                    "{} has no {operation:?} submission plan",
                    backend.name()
                ))
            })
    }

    fn geometry_for_rule(backend: CodingAgent, rule: &str) -> Option<ComposerGeometry> {
        let editor = backend.native_editor();
        (editor.text_rule == rule).then(|| editor.geometry.clone())
    }

    const SHORTEST_MESSAGE_FORM: &str =
        "[cafleet #1 from #1] resume your work if something was running | body: x";

    fn validate_composer_empty_hold(
        id: &str,
        backend: CodingAgent,
        observed: ObservationKind,
        live: Option<&crate::coding_agent::geometry::LiveComposer>,
    ) -> Result<()> {
        require(
            observed == ObservationKind::ComposerEmpty,
            &format!(
                "geometry_hold fixture {id} classifies as {}, not composer_empty",
                observation_kind_name(observed)
            ),
        )?;
        let framing = literal_framing(backend, ComposerOperation::Prompt)?;
        require(
            !live.is_some_and(|live| {
                live.fits_visible(SHORTEST_MESSAGE_FORM, framing, Headroom::Zero)
            }),
            &format!("geometry_hold fixture {id} fits a message literal"),
        )
    }

    /// One `geometry` record of a screen.
    struct GeometryRecord {
        operation: ComposerOperation,
        multiplexer: EvidenceMultiplexer,
        text_columns: i64,
        visible_text_rows: u64,
        text_rows: u64,
        typed_literal: Option<String>,
        rule_id: Option<String>,
    }

    fn geometry_records(records: &[ComposerEvidence]) -> Vec<GeometryRecord> {
        records
            .iter()
            .filter_map(|record| match record {
                ComposerEvidence::Geometry {
                    operation,
                    multiplexer,
                    text_columns,
                    visible_text_rows,
                    text_rows,
                    typed_literal,
                    rule_id,
                } => Some(GeometryRecord {
                    operation: *operation,
                    multiplexer: *multiplexer,
                    text_columns: *text_columns,
                    visible_text_rows: *visible_text_rows,
                    text_rows: *text_rows,
                    typed_literal: typed_literal.as_ref().map(ExpectedLiteral::text),
                    rule_id: rule_id.as_ref().map(|rule| rule.0.clone()),
                }),
                _ => None,
            })
            .collect()
    }

    /// Each `geometry` record of an unreadable `Partial` screen names its `rule_id` and
    /// `typed_literal`: its `text_columns` and `visible_text_rows` are `T` and `V₀` of that rule
    /// at the screen's size, the typed literal does not fit `V₀`, and `text_rows` equals `V₀`.
    fn validate_unreadable_partial(
        id: &str,
        screen: &Value,
        geometry: &[GeometryRecord],
        backend: CodingAgent,
    ) -> Result<()> {
        let dimension = |key: &str| {
            screen[key]
                .as_u64()
                .and_then(|value| u16::try_from(value).ok())
                .ok_or_else(|| invalid(format!("screen {key} required")))
        };
        let (rows, cols) = (dimension("rows")?, dimension("cols")?);
        for record in geometry {
            let (Some(typed), Some(rule)) = (&record.typed_literal, &record.rule_id) else {
                return Err(invalid(format!(
                    "unreadable partial fixture {id} records no typed_literal and rule_id"
                )));
            };
            let rule_geometry = geometry_for_rule(backend, rule).ok_or_else(|| {
                invalid(format!(
                    "unreadable partial fixture {id} names no composer.text rule {rule}"
                ))
            })?;
            let columns = rule_geometry
                .text_columns(cols)
                .map(|columns| i64::try_from(columns).expect("text columns fit in i64"));
            let text_columns = record.text_columns;
            require(
                columns == Some(text_columns),
                &format!(
                    "geometry fixture {id} records text_columns {text_columns}, not {}",
                    columns.map_or_else(|| "none".to_owned(), |columns| columns.to_string())
                ),
            )?;
            let visible = u64::try_from(rule_geometry.visible_text_rows(rows, Headroom::Zero))
                .expect("visible rows fit in u64");
            let recorded = record.visible_text_rows;
            require(
                recorded == visible,
                &format!(
                    "geometry fixture {id} records visible_text_rows {recorded}, not {visible}"
                ),
            )?;
            let framing = literal_framing(backend, record.operation)?;
            let rendered = format!(
                "{}{}",
                String::from_utf8(record.operation.prefix().to_vec())
                    .expect("an operation prefix is UTF-8"),
                typed
            );
            let fitted = rule_geometry
                .fit_rows(&rendered, cols, framing)
                .map(|rows| u64::try_from(rows).expect("fitted rows fit in u64"));
            require(
                fitted.is_none_or(|fitted| fitted > visible),
                &format!("unreadable partial fixture {id} fits its window"),
            )?;
            let text_rows = record.text_rows;
            require(
                text_rows == visible,
                &format!(
                    "geometry fixture {id} records text_rows {text_rows}, not the window {visible}"
                ),
            )?;
        }
        Ok(())
    }

    /// Checks each recorded screen for a backend that reads composer text.
    ///
    /// - A screen observed as `composer_empty` selects exactly one `composer.text` rule.
    /// - Each `geometry` record's `text_columns` and `visible_text_rows` equal `T` and `V₀`
    ///   recomputed from the selected rule's effective geometry at the screen's size.
    /// - On a pre-submit screen, the text is read through the fitted rule, each record's
    ///   `text_rows` equals the extracted text rows and, when the record's literal fits in
    ///   `V₀`, its fitted rows `R`.
    pub(crate) fn validate_geometry_fixtures(files: &[(CodingAgent, Value)]) -> Result<()> {
        for &(backend, ref file) in files {
            let detector = Detector::new(backend, None);
            let delivery = backend.native_director_pty();
            for (id, screen) in file["screens"]
                .as_object()
                .ok_or_else(|| invalid("object required"))?
            {
                if screen.get("lines").is_none() {
                    continue;
                }
                let records = match screen.get("composer_evidence") {
                    Some(records) => Vec::<ComposerEvidence>::deserialize(records)
                        .map_err(|cause| invalid(cause.to_string()))?,
                    None => Vec::new(),
                };
                let snapshot = replay_captured_value(screen);
                if records.iter().any(|record| {
                    matches!(
                        record,
                        ComposerEvidence::GeometryHold {
                            expected_eligibility: HoldEligibility::HoldGeometry,
                            ..
                        }
                    )
                }) {
                    let (rows, cols) = backend.composer_minimum().ok_or_else(|| {
                        invalid(format!("geometry_hold fixture {id} has no minimum"))
                    })?;
                    require(
                        snapshot.rows < rows || snapshot.cols < cols,
                        &format!("geometry_hold fixture {id} reaches both geometry minima"),
                    )?;
                    continue;
                }
                let source = if snapshot.cursor.is_none() {
                    ComposerSource::Director(delivery)
                } else {
                    ComposerSource::Member
                };
                let inspected = detector.inspect_composer(
                    &snapshot,
                    ComposerContext {
                        source,
                        phase: ComposerPhase::Admission,
                        operation: ComposerOperation::Prompt,
                        fit_cols: snapshot.cols,
                        expected: None,
                    },
                )?;
                let observed = inspected.observation.kind;
                require(
                    observed != ObservationKind::ComposerEmpty
                        || inspected.live_composer().is_some(),
                    &format!("verified-empty fixture {id} selects no single composer.text rule"),
                )?;
                if records.iter().any(|record| {
                    matches!(
                        record,
                        ComposerEvidence::GeometryHold {
                            expected_eligibility: HoldEligibility::ComposerEmpty,
                            ..
                        }
                    )
                }) {
                    validate_composer_empty_hold(id, backend, observed, inspected.live_composer())?;
                }
                let geometry = geometry_records(&records);
                if geometry.is_empty() {
                    continue;
                }
                let live = detector.composer_geometry(&snapshot)?;
                if geometry.iter().any(|record| record.typed_literal.is_some()) {
                    require(
                        records
                            .iter()
                            .all(|record| record.expected_literal().is_none()),
                        &format!(
                            "unreadable partial fixture {id} carries an unsubmitted_literal record"
                        ),
                    )?;
                    require(
                        detector.composer_text(&snapshot)?.is_none(),
                        &format!("unreadable partial fixture {id} has extractable composer text"),
                    )?;
                    validate_unreadable_partial(id, screen, &geometry, backend)?;
                    continue;
                }
                let live = live.ok_or_else(|| {
                    invalid(format!(
                        "geometry fixture {id} selects no single composer.text rule"
                    ))
                })?;
                let columns = live
                    .geometry
                    .text_columns(live.cols)
                    .map(|columns| i64::try_from(columns).expect("text columns fit in i64"));
                let visible =
                    u64::try_from(live.geometry.visible_text_rows(live.rows, Headroom::Zero))
                        .expect("visible rows fit in u64");
                let literals = pre_submit_records(screen)?;
                let composer = if literals.is_empty() {
                    None
                } else {
                    let composer = detector.composer_text(&snapshot)?.ok_or_else(|| {
                        invalid(format!(
                            "geometry fixture {id} has no extractable composer text"
                        ))
                    })?;
                    require(
                        geometry_for_rule(backend, composer.rule_id()).as_ref()
                            == Some(&live.geometry),
                        &format!(
                            "geometry fixture {id} reads its text through a rule other than its fitted rule"
                        ),
                    )?;
                    Some(composer)
                };
                for record in geometry {
                    let text_columns = record.text_columns;
                    require(
                        columns == Some(text_columns),
                        &format!(
                            "geometry fixture {id} records text_columns {text_columns}, not {}",
                            columns
                                .map_or_else(|| "none".to_owned(), |columns| columns.to_string())
                        ),
                    )?;
                    let recorded = record.visible_text_rows;
                    require(
                        recorded == visible,
                        &format!(
                            "geometry fixture {id} records visible_text_rows {recorded}, not {visible}"
                        ),
                    )?;
                    let Some(composer) = &composer else {
                        continue;
                    };
                    let text_rows = record.text_rows;
                    let extracted =
                        u64::try_from(composer.row_count()).expect("a row count fits in u64");
                    require(
                        text_rows == extracted,
                        &format!(
                            "geometry fixture {id} records text_rows {text_rows}, not the extracted {extracted}"
                        ),
                    )?;
                    let multiplexer = match record.multiplexer {
                        EvidenceMultiplexer::Tmux => crate::multiplexer::MuxBackend::Tmux,
                        EvidenceMultiplexer::Herdr => crate::multiplexer::MuxBackend::Herdr,
                    };
                    let Some(pre_submit) = literals.iter().find(|literal| {
                        literal.operation == record.operation && literal.multiplexer == multiplexer
                    }) else {
                        continue;
                    };
                    let framing = literal_framing(backend, record.operation)?;
                    let fitted = live
                        .geometry
                        .fit_rows(&pre_submit.literal, live.cols, framing)
                        .map(|rows| u64::try_from(rows).expect("fitted rows fit in u64"))
                        .ok_or_else(|| {
                            invalid(format!("geometry fixture {id} has no text columns"))
                        })?;
                    let slack = if live.geometry.fit_wrap == TextWrap::Word {
                        u64::from(live.geometry.wrap_slack_rows)
                    } else {
                        0
                    };
                    let lowest = fitted.saturating_sub(slack);
                    require(
                        fitted > visible || (lowest..=fitted).contains(&text_rows),
                        &format!(
                            "geometry fixture {id} records text_rows {text_rows}, not the fitted {lowest}..={fitted}"
                        ),
                    )?;
                    let clipped =
                        screen["rows"].as_u64() == Some(u64::from(composer.region().bottom));
                    require(
                        fitted <= visible || clipped || text_rows >= visible,
                        &format!(
                            "geometry fixture {id} records text_rows {text_rows}, not the window {visible}"
                        ),
                    )?;
                }
            }
        }
        Ok(())
    }

    /// The parts of a geometry fixture id,
    /// `<backend>-<version>-composer-geometry-<case>-<mux>-<rows>x<cols>-<n>`, whose `<case>` is
    /// `[<composer>-]<state>-<kind>`: `composer` names a second composer of the backend (empty
    /// for its member composer), `state` is `idle` or `working`, and `kind` is the evidence the
    /// screen carries (`empty`, `one`, `v0`, `partial`, `hold` or an extra such as `scrolled`).
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct MatrixCell {
        pub(crate) composer: String,
        pub(crate) state: String,
        pub(crate) kind: String,
        pub(crate) multiplexer: String,
        pub(crate) rows: u16,
        pub(crate) cols: u16,
    }

    impl MatrixCell {
        /// Whether this capture fills the `rows` x `cols` cell of its multiplexer's axis. A herdr
        /// pane on the primary screen gets a PTY one column narrower than its split, so a herdr
        /// capture also fills the cell one column wider than itself.
        fn fills(&self, rows: u16, cols: u16) -> bool {
            self.rows == rows
                && (self.cols == cols || (self.multiplexer == "herdr" && self.cols + 1 == cols))
        }
    }

    /// The matrix cell a geometry fixture id names, or `None` for any other fixture.
    pub(crate) fn matrix_cell(id: &str) -> Option<MatrixCell> {
        let (_, rest) = id.split_once("-composer-geometry-")?;
        let mut parts = rest.rsplitn(4, '-');
        let (_ordinal, size, multiplexer, case) =
            (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        let (rows, cols) = size.split_once('x')?;
        let mut tokens = case.rsplitn(3, '-');
        let (kind, state) = (tokens.next()?, tokens.next()?);
        Some(MatrixCell {
            composer: tokens.next().unwrap_or("").to_owned(),
            state: state.to_owned(),
            kind: kind.to_owned(),
            multiplexer: multiplexer.to_owned(),
            rows: rows.parse().ok()?,
            cols: cols.parse().ok()?,
        })
    }

    fn validate_matrix_measurement(
        id: &str,
        cell: &MatrixCell,
        screen: &Value,
        backend: CodingAgent,
        detector: &Detector,
    ) -> Result<()> {
        let failure = |reason| invalid(format!("geometry matrix fixture {id}: {reason}"));
        if !matches!(cell.state.as_str(), "idle" | "working") {
            return Err(failure("expected an idle or working scenario"));
        }
        if screen["rows"] != cell.rows || screen["cols"] != cell.cols {
            return Err(failure("capture dimensions must match the fixture ID"));
        }
        let multiplexer = match cell.multiplexer.as_str() {
            "tmux" => EvidenceMultiplexer::Tmux,
            "herdr" => EvidenceMultiplexer::Herdr,
            _ => return Err(failure("expected a tmux or herdr fixture ID")),
        };
        if screen
            .get("multiplexer")
            .is_some_and(|captured| captured != cell.multiplexer.as_str())
        {
            return Err(failure("capture multiplexer must match the fixture ID"));
        }
        let records = Vec::<ComposerEvidence>::deserialize(&screen["composer_evidence"])
            .map_err(|cause| invalid(format!("geometry matrix fixture {id}: {cause}")))?;
        let matching = |kind| {
            records
                .iter()
                .find(|record| record.identity() == (ComposerOperation::Prompt, multiplexer, kind))
        };
        let literal = matching(ComposerEvidenceKind::UnsubmittedLiteral);
        if cell.kind == "hold" {
            if matching(ComposerEvidenceKind::GeometryHold).is_none()
                || literal.is_some()
                || matching(ComposerEvidenceKind::Geometry).is_some()
            {
                return Err(failure(
                    "hold requires a matching prompt geometry_hold record as its only geometry evidence",
                ));
            }
            return Ok(());
        }
        let Some(ComposerEvidence::Geometry {
            text_rows,
            visible_text_rows,
            typed_literal,
            rule_id,
            ..
        }) = matching(ComposerEvidenceKind::Geometry)
        else {
            return Err(failure("requires a matching prompt geometry record"));
        };
        let scenario = match cell.kind.as_str() {
            "empty" => {
                let snapshot = replay_captured_value(screen);
                let raw_empty = backend.native_empty_matches(&snapshot)?;
                literal.is_none()
                    && typed_literal.is_none()
                    && *text_rows == 1
                    && (!raw_empty.is_empty()
                        || detector
                            .composer_text(&snapshot)?
                            .is_none_or(|text| text.compare(&[""]) == CompareOutcome::Complete))
            }
            "one" => *text_rows == 1 && literal.is_some(),
            "v0" => *text_rows >= *visible_text_rows && *text_rows > 1 && literal.is_some(),
            "partial" => {
                *text_rows >= *visible_text_rows && (literal.is_some() || typed_literal.is_some())
            }
            _ => literal.is_some(),
        };
        if !scenario {
            return Err(failure(
                "recorded geometry and literal must support the named scenario",
            ));
        }
        if matches!(cell.kind.as_str(), "one" | "v0" | "partial") {
            let geometry = match rule_id {
                Some(rule) => geometry_for_rule(backend, &rule.0),
                None => detector
                    .composer_geometry(&replay_captured_value(screen))?
                    .map(|live| live.geometry),
            }
            .ok_or_else(|| failure("requires a measured composer rule for literal fit"))?;
            let literal = literal
                .and_then(ComposerEvidence::expected_literal)
                .or(typed_literal.as_ref())
                .ok_or_else(|| failure("requires a recorded literal"))?;
            let framing = literal_framing(backend, ComposerOperation::Prompt)?;
            let fitted = geometry
                .fit_rows(&literal.text(), cell.cols, framing)
                .ok_or_else(|| failure("requires usable text columns"))?;
            let visible = geometry.visible_text_rows(cell.rows, Headroom::Zero);
            let legacy_narrow_window = backend == CodingAgent::Opencode
                && screen["native_version"] == "2.3.2"
                && matches!(
                    (multiplexer, cell.rows, cell.cols),
                    (EvidenceMultiplexer::Tmux, 4 | 5, 40)
                        | (EvidenceMultiplexer::Herdr, 3 | 4, 39)
                );
            let boundary = visible + usize::from(legacy_narrow_window);
            let fit_matches = match cell.kind.as_str() {
                "one" => fitted == 1,
                "v0" => fitted == boundary,
                "partial" => fitted > boundary,
                _ => unreachable!("only literal matrix scenarios reach the fit check"),
            };
            let shown = usize::try_from(*text_rows).expect("recorded rows fit in usize");
            if !fit_matches || (legacy_narrow_window && cell.kind != "one" && shown != boundary) {
                return Err(invalid(format!(
                    "geometry matrix fixture {id}: {} scenario disagrees with literal fit R={fitted}, V0={visible}, boundary={boundary}, text_rows={shown}",
                    cell.kind
                )));
            }
        }
        Ok(())
    }

    /// Each backend with a prompt plan cites the geometry matrix on each multiplexer.
    /// For each composer, at every size on the multiplexer's axis and
    /// in each state, expect a `hold` screen or, at a typeable size, the `empty`, `one`, `v0`
    /// and `partial` screens, with `v0` waived when the window holds one row.
    pub(crate) fn validate_geometry_matrix(files: &[(CodingAgent, Value)]) -> Result<()> {
        for &(backend, ref file) in files {
            if backend.composer_plan(ComposerOperation::Prompt).is_none() {
                continue;
            }
            let name = backend.name();
            let detector = Detector::new(backend, None);
            let cited = Vec::<String>::deserialize(&file["citations"]["submission/prompt"])
                .map_err(|cause| invalid(cause.to_string()))?;
            let mut cells = Vec::new();
            for id in cited {
                if let Some(cell) = matrix_cell(&id) {
                    validate_matrix_measurement(
                        &id,
                        &cell,
                        &file["screens"][id.as_str()],
                        backend,
                        &detector,
                    )?;
                    cells.push((id, cell));
                }
            }
            let mut composers = cells
                .iter()
                .map(|(_, cell)| cell.composer.clone())
                .collect::<BTreeSet<_>>();
            composers.insert(String::new());
            let missing = |multiplexer: &str, what: String| {
                invalid(format!(
                    "composer geometry for {name} requires measured fixtures on {multiplexer}: {what}"
                ))
            };
            let minimum = backend
                .composer_minimum()
                .expect("a submission plan has composer geometry");
            for composer_name in &composers {
                for multiplexer in ["tmux", "herdr"] {
                    let mut sizes = vec![(9, 80), (9, 120), (12, 80), (12, 120)];
                    if multiplexer == "tmux" {
                        sizes.extend([minimum, (5, 40), (2, 10)]);
                    } else {
                        let smallest = cells
                            .iter()
                            .filter(|(_, cell)| {
                                &cell.composer == composer_name
                                    && cell.multiplexer == multiplexer
                                    && cell.rows < 9
                            })
                            .map(|(_, cell)| (cell.rows, cell.cols))
                            .min_by_key(|(rows, cols)| u32::from(*rows) * u32::from(*cols))
                            .ok_or_else(|| {
                                missing(
                                    multiplexer,
                                    format!("{composer_name} the smallest rendered split"),
                                )
                            })?;
                        sizes.push(smallest);
                    }
                    sizes.sort_unstable();
                    sizes.dedup();
                    for (rows, cols) in sizes {
                        for state in ["idle", "working"] {
                            let here = cells
                                .iter()
                                .filter(|(_, cell)| {
                                    &cell.composer == composer_name
                                        && cell.multiplexer == multiplexer
                                        && cell.state == state
                                        && cell.fills(rows, cols)
                                })
                                .collect::<Vec<_>>();
                            let kinds = here
                                .iter()
                                .map(|(_, cell)| cell.kind.as_str())
                                .collect::<BTreeSet<_>>();
                            if kinds.contains("hold") {
                                continue;
                            }
                            let at = format!("{composer_name} {state} at {rows}x{cols}");
                            let (empty_id, _) = here
                                .iter()
                                .find(|(_, cell)| cell.kind == "empty")
                                .ok_or_else(|| {
                                    missing(multiplexer, format!("{at}: empty or hold"))
                                })?;
                            let screen = &file["screens"][empty_id.as_str()];
                            let snapshot = replay_captured_value(screen);
                            let live = detector.composer_geometry(&snapshot)?.ok_or_else(|| {
                                invalid(format!(
                                    "geometry fixture {empty_id} selects no single composer.text rule"
                                ))
                            })?;
                            let visible =
                                live.geometry.visible_text_rows(live.rows, Headroom::Zero);
                            let mut required = vec!["one", "partial"];
                            if visible > 1 {
                                required.push("v0");
                            }
                            for kind in required {
                                require(
                                    kinds.contains(kind),
                                    &format!(
                                        "composer geometry for {name} requires measured fixtures on {multiplexer}: {at}: {kind}"
                                    ),
                                )?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// One pre-submit record of a screen: its operation, multiplexer and written literal.
    pub(crate) struct PreSubmitRecord {
        pub(crate) operation: ComposerOperation,
        pub(crate) multiplexer: crate::multiplexer::MuxBackend,
        pub(crate) literal: String,
    }

    pub(crate) fn pre_submit_records(screen: &Value) -> Result<Vec<PreSubmitRecord>> {
        let Some(records) = screen.get("composer_evidence") else {
            return Ok(Vec::new());
        };
        let records = Vec::<ComposerEvidence>::deserialize(records)
            .map_err(|cause| invalid(cause.to_string()))?;
        Ok(records
            .iter()
            .filter_map(|record| {
                let (operation, multiplexer, _) = record.identity();
                record.expected_literal().map(|literal| PreSubmitRecord {
                    operation,
                    multiplexer: match multiplexer {
                        EvidenceMultiplexer::Tmux => crate::multiplexer::MuxBackend::Tmux,
                        EvidenceMultiplexer::Herdr => crate::multiplexer::MuxBackend::Herdr,
                    },
                    literal: literal.text(),
                })
            })
            .collect())
    }

    pub(crate) fn operation_name(operation: ComposerOperation) -> &'static str {
        match operation {
            ComposerOperation::Prompt => "prompt",
            ComposerOperation::Exec => "exec",
        }
    }

    /// Paints into the composer row of the bundled `backend` screen `screen`: the row holding
    /// its cursor, rewritten as its `composer.text` prompt marker followed by the typed text.
    /// A literal beginning with the editor's `mode_prefix` switches the marker to that prefix
    /// where `first_prefix` accepts it, as the native shell mode does, and the rest follows.
    pub(crate) fn native_composer_painter(
        backend: CodingAgent,
        size: crate::runtime::TerminalSize,
        screen: &[u8],
    ) -> Option<crate::coding_agent::test_support::ComposerPainter> {
        let spec = &backend.native_editor().spec;
        let first_prefix = &spec.prefixes.first_prefix;
        let continuation = spec
            .prefixes
            .continuation_prefix
            .as_str()
            .trim_start_matches('^')
            .to_owned();
        let mode_prefix = spec.mode_prefix.as_deref();
        let cols = size.cols;
        let mut terminal = crate::runtime::TerminalState::new(size).unwrap();
        terminal.feed(screen).unwrap();
        let snapshot = terminal.snapshot();
        let (row, _) = snapshot
            .cursor
            .expect("a replayed runner screen has a cursor");
        let lines: Vec<String> = snapshot.view().rows(0, snapshot.cols).collect();
        let line = lines
            .get(usize::from(row))
            .expect("the cursor row is on the screen")
            .clone();
        let marker = first_prefix
            .find(&line)
            .map_or_else(String::new, |found| found.as_str().to_owned());
        Some(Box::new(move |typed| {
            let (marker, rest) = match mode_prefix.and_then(|mode| {
                let switched = marker
                    .chars()
                    .next()
                    .map(|first| format!("{mode}{}", &marker[first.len_utf8()..]))?;
                let rest = typed.strip_prefix(mode)?;
                first_prefix
                    .find(&switched)
                    .filter(|found| found.start() == 0 && found.end() == switched.len())
                    .map(|_| (switched.clone(), rest))
            }) {
                Some((switched, rest)) => (switched, rest),
                None => match mode_prefix.and_then(|mode| typed.strip_prefix(mode)) {
                    Some(rest) => (marker.clone(), rest),
                    None => (marker.clone(), typed),
                },
            };
            let width = usize::from(cols);
            let first_width = width.saturating_sub(marker.chars().count()).max(1);
            let continued_width = width.saturating_sub(continuation.chars().count()).max(1);
            let chars: Vec<char> = rest.chars().collect();
            let (first, mut remaining) = chars.split_at(first_width.min(chars.len()));
            let mut composer = vec![format!("{marker}{}", first.iter().collect::<String>())];
            while !remaining.is_empty() {
                let (line, rest) = remaining.split_at(continued_width.min(remaining.len()));
                composer.push(format!("{continuation}{}", line.iter().collect::<String>()));
                remaining = rest;
            }
            let row = usize::from(row);
            if composer.len() == 1 {
                return format!("\x1b[{};1H\x1b[2K{}", row + 1, composer[0]).into_bytes();
            }
            let mut screen: Vec<String> = lines[..row].to_vec();
            screen.extend(composer.iter().cloned());
            screen.extend(lines[row + 1..].iter().cloned());
            let scrolled = screen.len().saturating_sub(lines.len());
            let shown = &screen[scrolled..];
            let mut painted = String::from("\x1b[0m\x1b[2J");
            for (index, text) in shown.iter().enumerate() {
                painted.push_str(&format!("\x1b[{};1H{text}", index + 1));
            }
            let last = row + composer.len() - scrolled;
            painted.push_str(&format!(
                "\x1b[{last};{}H",
                composer.last().expect("a composer row").chars().count() + 1
            ));
            painted.into_bytes()
        }))
    }

    /// The backend and parsed native conformance file whose `screens` holds `id`.
    pub(crate) fn bundled_file(id: &str) -> (CodingAgent, &'static Value) {
        bundled_corpus()
            .iter()
            .find(|(_, file)| file["screens"].get(id).is_some())
            .map(|(backend, file)| (*backend, file))
            .unwrap_or_else(|| panic!("the native conformance corpus contains {id}"))
    }

    pub(crate) fn bundled_fixture_value(id: &str) -> &'static Value {
        let (_, file) = bundled_file(id);
        &file["screens"][id]
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use crate::broker::runtime::InteractionClass;
    use crate::coding_agent::detector::test_support::*;
    use crate::coding_agent::detector::{MatchEvidence, ScreenObservation};
    use crate::runtime::*;
    use serde_json::{Value, json};

    fn answer_plan(backend: CodingAgent, request: &str, key: &AnswerKey) -> Option<AnswerPlan> {
        Detector::new(backend, None)
            .answer_plans(request)
            .into_iter()
            .find(|plan| plan.capability().key() == key)
    }

    mod claude_bash_user_ask_rule {
        use super::*;

        const FIXTURE: &str = "claude-2.1.337-bash-user-ask-rule-tmux-130";
        const RULE: &str = "claude-auto-ask-permission";

        #[test]
        fn the_native_user_ask_rule_binds_only_single_request_digits() {
            for (fixture, region) in [
                (FIXTURE, (30, 45)),
                ("claude-2.1.337-bash-auto-ask-pattern-tmux-130", (30, 45)),
                ("claude-2.1.325-bash-auto-ask-pattern-tmux-130", (18, 31)),
            ] {
                assert_single_request_digits(
                    replay_captured_value(bundled_fixture_value(fixture)),
                    region,
                );
            }
        }

        #[test]
        fn bash_ask_explanations_bind_only_single_request_digits() {
            for (rule, hint) in [
                (
                    " Rule Bash from user settings overrides auto mode.",
                    " /permissions to let auto mode decide",
                ),
                (
                    " Rule Bash(/usr/bin/touch CF275_*) from user settings says to ask.",
                    " /permissions to update rules",
                ),
            ] {
                let screen = replay_fixture_value(
                    bundled_fixture_value(FIXTURE),
                    |lines| {
                        lines[37] = rule.to_owned();
                        lines[38] = hint.to_owned();
                    },
                    true,
                    None,
                );
                assert_single_request_digits(screen, (30, 45));
            }
        }

        fn assert_single_request_digits(screen: ScreenSnapshot, expected_region: (u16, u16)) {
            let detector = Detector::new(CodingAgent::Claude, Some("2.1.337"));
            let observed = detector.observe(&screen).unwrap();
            assert_eq!(observed.rule_id, RULE);
            assert_eq!(observed.match_evidence, MatchEvidence::Complete);
            assert_eq!(
                observed.kind,
                ObservationKind::Interaction(InteractionClass::PermissionRequest)
            );
            assert_eq!(
                observed.raw_evidence["operation"],
                "/usr/bin/touch CF275_ALLOW.executed"
            );
            assert_eq!(observed.raw_evidence["choices"], json!(["Yes", "No"]));
            let region = observed
                .matched_region
                .expect("the bounded native Bash form");
            assert_eq!((region.top, region.bottom), expected_region);

            let plans = detector.answer_plans(RULE);
            assert_eq!(plans.len(), 2);
            for (decision, rule, digit, label) in [
                (
                    PermissionDecision::Allow,
                    "claude-auto-ask-allow-digit",
                    b"1",
                    "Yes",
                ),
                (
                    PermissionDecision::Deny,
                    "claude-auto-ask-deny-digit",
                    b"2",
                    "No",
                ),
            ] {
                let plan = plans
                    .iter()
                    .find(|plan| plan.capability().key() == &AnswerKey::Decision(decision))
                    .expect("a single-request decision has a plan");
                assert_eq!(plan.capability().answer_rule_id(), rule, "{decision:?}");
                assert_eq!(
                    plan.choice_scope(),
                    ChoiceScope::SingleRequest,
                    "{decision:?}"
                );
                assert_eq!(plan.stages().len(), 1, "{decision:?}");
                assert_eq!(plan.stages()[0].bytes(), digit, "{decision:?}");
                assert!(plan.stages()[0].gate().is_none(), "{decision:?}");
                let answer = detector
                    .match_answer(&screen, plan)
                    .unwrap()
                    .expect("the decision binds to the native form");
                assert_eq!(answer.choice_label(), label, "{decision:?}");
                assert_eq!(answer.focused_choice_id(), None, "{decision:?}");
            }
        }

        #[test]
        fn altered_or_mixed_user_ask_rules_admit_no_bash_answer() {
            let detector = Detector::new(CodingAgent::Claude, Some("2.1.337"));
            let fixture = bundled_fixture_value(FIXTURE);
            for (name, changes) in [
                (
                    "wrong rule tool",
                    &[(37, " Rule Read from user settings says to ask.")][..],
                ),
                (
                    "wrong rule source",
                    &[(37, " Rule Bash from project settings says to ask.")][..],
                ),
                (
                    "empty Bash pattern",
                    &[(37, " Rule Bash() from user settings says to ask.")][..],
                ),
                (
                    "unclosed Bash pattern",
                    &[(37, " Rule Bash(touch * from user settings says to ask.")][..],
                ),
                (
                    "incomplete override explanation",
                    &[
                        (37, " Ask rule Bash(touch *) overrides auto mode for this"),
                        (38, " /permissions to let auto mode decide"),
                    ][..],
                ),
                (
                    "wrong rule action",
                    &[(37, " Rule Bash from user settings says to deny.")][..],
                ),
                (
                    "mixed auto mode hint",
                    &[(38, " /permissions to let auto mode decide")][..],
                ),
                (
                    "auto mode override with default hint",
                    &[(37, " Rule Bash from user settings overrides auto mode.")][..],
                ),
                (
                    "other tool overriding auto mode",
                    &[
                        (37, " Rule Read from user settings overrides auto mode."),
                        (38, " /permissions to let auto mode decide"),
                    ][..],
                ),
                (
                    "mixed auto mode rule",
                    &[(
                        37,
                        " │ Ask rule Bash(touch *) overrides auto mode for this command.",
                    )][..],
                ),
                (
                    "mixed generic approval",
                    &[(36, " This command requires approval")][..],
                ),
                (
                    "extra persistent choice",
                    &[(43, "   3. Yes, and don’t ask again for: /usr/bin/touch *")][..],
                ),
                ("wrong deny label", &[(42, "   2. Cancel")][..]),
                ("two focused choices", &[(42, " ❯ 2. No")][..]),
                (
                    "reordered choices",
                    &[(41, " ❯ 2. No"), (42, "   1. Yes")][..],
                ),
            ] {
                let screen = replay_fixture_value(
                    fixture,
                    |lines| {
                        for &(row, text) in changes {
                            lines[row] = text.to_owned();
                        }
                    },
                    true,
                    None,
                );
                let observed = detector.observe(&screen).unwrap();
                assert!(
                    observed.kind
                        != ObservationKind::Interaction(InteractionClass::PermissionRequest)
                        || observed.match_evidence != MatchEvidence::Complete,
                    "{name}"
                );
                for rule in [
                    RULE,
                    "claude-bash-permission",
                    "claude-bash-permission-no-tip",
                    "claude-bash-permission-auto-tip",
                ] {
                    for plan in detector.answer_plans(rule) {
                        assert!(
                            detector.match_answer(&screen, &plan).unwrap().is_none(),
                            "{name}: {rule}"
                        );
                    }
                }
            }
        }
    }

    mod claude_bash_auto_tip {
        use super::*;

        const RULE: &str = "claude-bash-permission-auto-tip";
        const OPERATION: &str = "/usr/bin/touch CF275_ALLOW.executed";
        const EXACT_CHOICE: &str =
            "   2. Yes, and don’t ask again for: /usr/bin/touch CF275_ALLOW.executed";
        const WRAPPED_EXACT_CHOICE: [&str; 2] = [
            "   2. Yes, and don’t ask again for: /usr/bin/touch",
            "      CF275_ALLOW.executed",
        ];

        fn command_rows(wrapped: bool) -> Vec<String> {
            let mut rows = vec![
                " Bash command".to_owned(),
                "╌".repeat(50),
                format!(" {OPERATION}"),
                "╌".repeat(50),
                String::new(),
                " Do you want to proceed?".to_owned(),
                " ❯ 1. Yes".to_owned(),
                "   2. Yes, and don’t ask again for: /usr/bin/touch *".to_owned(),
            ];
            let tip = "   3. Yes, and switch to auto mode · auto mode handles";
            if wrapped {
                rows.extend([tip.to_owned(), "      these prompts for you".to_owned()]);
            } else {
                rows.push(format!("{tip} these prompts for you"));
            }
            rows.extend([
                "   4. No".to_owned(),
                String::new(),
                " Esc to cancel · Tab to amend".to_owned(),
            ]);
            rows
        }

        fn frame(rows: &[String]) -> Vec<u8> {
            format!("\x1b[2J\x1b[5;1H{}\x1b[11;2H", rows.join("\r\n")).into_bytes()
        }

        #[test]
        fn command_pattern_form_admits_only_the_two_single_request_digits() {
            let detector = Detector::new(CodingAgent::Claude, Some("2.1.337"));
            for (name, cols, wrapped, persistent_choice) in [
                ("wide command pattern", 120, false, &[][..]),
                ("wide exact command", 120, false, &[EXACT_CHOICE][..]),
                ("wrapped tip", 57, true, &[][..]),
                (
                    "wrapped exact command and tip",
                    57,
                    true,
                    &WRAPPED_EXACT_CHOICE[..],
                ),
            ] {
                let mut rows = command_rows(wrapped);
                if !persistent_choice.is_empty() {
                    rows.splice(7..=7, persistent_choice.iter().map(|row| (*row).to_owned()));
                }
                let bottom = 4 + u16::try_from(rows.len()).unwrap();
                let mut terminal = TerminalState::new(TerminalSize { rows: 24, cols }).unwrap();
                terminal.feed(&frame(&rows)).unwrap();
                let screen = terminal.snapshot();
                let observed = detector.observe(&screen).unwrap();
                assert_eq!(observed.rule_id, RULE, "{name}");
                assert_eq!(observed.match_evidence, MatchEvidence::Complete, "{name}");
                assert_eq!(
                    observed.kind,
                    ObservationKind::Interaction(InteractionClass::PermissionRequest),
                    "{name}"
                );
                assert_eq!(observed.raw_evidence["operation"], OPERATION, "{name}");
                assert_eq!(
                    observed.raw_evidence["choices"],
                    json!(["Yes", "No"]),
                    "{name}"
                );
                let region = observed
                    .matched_region
                    .as_ref()
                    .expect("complete Bash region");
                assert_eq!((region.top, region.bottom), (4, bottom), "{name}");
                let plans = detector.answer_plans(&observed.rule_id);
                assert_eq!(plans.len(), 2, "{name}");
                for (decision, digit, label) in [
                    (PermissionDecision::Allow, b"1", "Yes"),
                    (PermissionDecision::Deny, b"4", "No"),
                ] {
                    let case = format!("{name} {decision:?}");
                    let plan = plans
                        .iter()
                        .find(|plan| plan.capability().key() == &AnswerKey::Decision(decision))
                        .unwrap_or_else(|| panic!("{case}: missing decision"));
                    assert_eq!(plan.choice_scope(), ChoiceScope::SingleRequest, "{case}");
                    assert_eq!(plan.stages().len(), 1, "{case}");
                    assert_eq!(plan.stages()[0].bytes(), digit, "{case}");
                    assert!(plan.stages()[0].gate().is_none(), "{case}");
                    let answer = detector
                        .match_answer(&screen, plan)
                        .unwrap()
                        .unwrap_or_else(|| panic!("{case}: expected a bound answer"));
                    assert_eq!(answer.choice_label(), label, "{case}");
                    assert_eq!(answer.focused_choice_id(), None, "{case}");
                }
            }
        }

        #[test]
        fn incomplete_and_quoted_command_forms_admit_no_answer() {
            let detector = Detector::new(CodingAgent::Claude, Some("2.1.337"));
            type ChangeRows = fn(&mut [String]);
            let cases: [(&str, ChangeRows); 11] = [
                ("missing operation", |rows| rows[2].clear()),
                ("missing question", |rows| rows[5].clear()),
                ("missing focus", |rows| rows[6] = "   1. Yes".to_owned()),
                ("competing focus markers", |rows| {
                    rows[10] = " ❯ 4. No".to_owned()
                }),
                ("missing persistent choice", |rows| rows[7].clear()),
                ("clipped wrapped tip", |rows| rows[9].clear()),
                ("reordered choices", |rows| rows.swap(6, 7)),
                ("missing single-request deny", |rows| rows[10].clear()),
                ("unexpected row in the menu", |rows| {
                    rows[7] = "   7. Unknown choice".to_owned()
                }),
                ("missing footer", |rows| rows[12].clear()),
                ("quoted form", |rows| {
                    rows.iter_mut().for_each(|row| row.insert_str(0, "> "))
                }),
            ];
            for (name, change) in cases {
                let mut rows = command_rows(true);
                change(&mut rows);
                let screen = screen_of(&frame(&rows));
                let observed = detector.observe(&screen).unwrap();
                assert!(
                    observed.kind
                        != ObservationKind::Interaction(InteractionClass::PermissionRequest)
                        || observed.match_evidence != MatchEvidence::Complete,
                    "{name}"
                );
                for plan in detector.answer_plans(RULE) {
                    assert!(
                        detector.match_answer(&screen, &plan).unwrap().is_none(),
                        "{name}"
                    );
                }
            }
        }

        #[test]
        fn exact_persistent_choice_must_reproduce_the_complete_operation() {
            let detector = Detector::new(CodingAgent::Claude, Some("2.1.337"));
            for (name, cols, wrapped, persistent_choice) in [
                (
                    "different command argument",
                    120,
                    false,
                    &["   2. Yes, and don’t ask again for: /usr/bin/touch unrelated"][..],
                ),
                (
                    "different executable",
                    120,
                    false,
                    &["   2. Yes, and don’t ask again for: /usr/bin/true CF275_ALLOW.executed"][..],
                ),
                (
                    "changed spacing",
                    120,
                    false,
                    &["   2. Yes, and don’t ask again for: /usr/bin/touch  CF275_ALLOW.executed"][..],
                ),
                (
                    "clipped exact choice",
                    57,
                    true,
                    &[WRAPPED_EXACT_CHOICE[0]][..],
                ),
                (
                    "clipped continuation",
                    57,
                    true,
                    &[WRAPPED_EXACT_CHOICE[0], "      CF275_ALLOW.exe"][..],
                ),
                (
                    "wrong continuation indentation",
                    57,
                    true,
                    &[WRAPPED_EXACT_CHOICE[0], "     CF275_ALLOW.executed"][..],
                ),
            ] {
                let mut rows = command_rows(wrapped);
                rows.splice(7..=7, persistent_choice.iter().map(|row| (*row).to_owned()));
                let mut terminal = TerminalState::new(TerminalSize { rows: 24, cols }).unwrap();
                terminal.feed(&frame(&rows)).unwrap();
                for plan in detector.answer_plans(RULE) {
                    assert!(
                        detector
                            .match_answer(&terminal.snapshot(), &plan)
                            .unwrap()
                            .is_none(),
                        "{name}"
                    );
                }
            }
        }

        #[test]
        fn herdr_exact_choice_captures_replay_the_same_single_request_plans() {
            let detector = Detector::new(CodingAgent::Claude, Some("2.1.337"));
            for fixture in [
                "claude-2.1.337-bash-exact-command-herdr-split-57",
                "claude-2.1.337-bash-exact-command-herdr-zoom-57",
            ] {
                let screen = replay_as_captured(fixture, |_| {}, None);
                let observed = detector.observe(&screen).unwrap();
                assert_eq!(observed.rule_id, RULE, "{fixture}");
                assert_eq!(observed.raw_evidence["operation"], OPERATION, "{fixture}");
                let plans = detector.answer_plans(RULE);
                let matches = detector.match_answers(&screen, &observed, &plans).unwrap();
                assert_eq!(matches.len(), 2, "{fixture}");
                for (decision, key) in [
                    (PermissionDecision::Allow, b"1"),
                    (PermissionDecision::Deny, b"4"),
                ] {
                    let answer = matches
                        .iter()
                        .find(|answer| {
                            answer.plan().capability().key() == &AnswerKey::Decision(decision)
                        })
                        .unwrap_or_else(|| panic!("{fixture}: missing {decision:?} answer"));
                    assert_eq!(
                        answer.plan().stages()[0].bytes(),
                        key,
                        "{fixture} {decision:?}"
                    );
                }
            }
        }

        #[test]
        fn command_pattern_form_with_cursor_outside_its_region_admits_no_answer() {
            let detector = Detector::new(CodingAgent::Claude, Some("2.1.337"));
            let screen = replay_as_captured(
                "claude-2.1.337-bash-command-pattern-tmux-130",
                |_| {},
                Some((0, 0)),
            );
            for plan in detector.answer_plans(RULE) {
                assert!(detector.match_answer(&screen, &plan).unwrap().is_none());
            }
        }
    }

    #[test]
    fn director_delivery_requires_an_exact_verified_native_version() {
        let cases = [
            (
                CodingAgent::Claude,
                &["2.1.337", "2.1.346"][..],
                DirectorComposerLocator::ClaudeFrame,
                LiteralFraming::Plain,
                Some(456),
            ),
            (
                CodingAgent::Codex,
                &["0.177.3"][..],
                DirectorComposerLocator::CodexEditor,
                LiteralFraming::BracketedPaste,
                None,
            ),
            (
                CodingAgent::Opencode,
                &["2.4.5", "2.5.1"][..],
                DirectorComposerLocator::OpencodeMini,
                LiteralFraming::Plain,
                Some(380),
            ),
        ];
        for (backend, versions, locator, framing, plain_limit) in cases {
            assert_eq!(backend.director_versions(), versions);
            for version in versions {
                let director = backend
                    .director_pty(version)
                    .expect("supported Director version");
                assert_eq!(director.composer_locator(), locator, "{backend:?}");
                assert_eq!(director.literal_framing(), framing, "{backend:?}");
                let max = plain_limit.unwrap_or(4000);
                assert!(
                    director.plain_literal_allowed(&"é".repeat(max)),
                    "{backend:?}"
                );
                if plain_limit.is_some() {
                    assert!(
                        !director.plain_literal_allowed(&"é".repeat(max + 1)),
                        "{backend:?}"
                    );
                }
                for candidate in [
                    "1.0.0".to_owned(),
                    "broken".to_owned(),
                    format!("{version}-beta.1"),
                    format!("{version}+build.1"),
                ] {
                    assert!(
                        backend.director_pty(&candidate).is_none(),
                        "{backend:?} / {candidate}"
                    );
                }
            }
        }
    }

    #[test]
    fn native_member_plans_apply_the_measured_limit_to_the_rendered_literal() {
        let cases = [
            (CodingAgent::Claude, "é", 456, 454),
            (CodingAgent::Codex, "é", 512, 499),
            (CodingAgent::Opencode, "é", 380, 378),
        ];
        for (backend, scalar, prompt, exec) in cases {
            for (operation, limit) in [
                (ComposerOperation::Prompt, prompt),
                (ComposerOperation::Exec, exec),
            ] {
                let plan = backend
                    .composer_plan(operation)
                    .expect("supported member plan");
                assert!(
                    plan.plain_literal_allowed(&scalar.repeat(limit)),
                    "{backend:?} {operation:?}"
                );
                assert!(
                    !plan.plain_literal_allowed(&scalar.repeat(limit + 1)),
                    "{backend:?} {operation:?}"
                );
            }
        }
    }

    mod bundled_claude_auto {
        use crate::coding_agent::terminal::tests::*;

        const CLAUDE_VERSION: &str = "2.1.302";
        const ASK_RULE: &str = "claude-auto-ask-permission";
        const PERMISSION_RULE: &str = "claude-bash-permission";
        const TIP_RULE: &str = "claude-bash-permission-auto-tip";
        const STARTUP_RULE: &str = "claude-auto-startup";
        const WIZARD_RULE: &str = "claude-auto-env-setup-wizard";
        const READ_RULE: &str = "claude-read-outside-permission";
        const ASK_ALLOW: &str = "touch /tmp/cafleet-197/ws-cl2/ask-allow.marker";
        const ASK_DENY: &str = "touch /tmp/cafleet-197/ws-cl2/ask-deny.marker";
        const ASK_DENY_TWO: &str = "touch /tmp/cafleet-197/ws-cl2/ask-deny-two.marker";
        const TIP_ALLOW: &str = "touch /tmp/cafleet-197/acc/ws-clx/tip-allow.marker";
        const TIP_DENY: &str = "touch /tmp/cafleet-197/acc/ws-clx/tip-deny.marker";

        const IDLE: &str = "claude-2.1.302-auto-idle-composer-1";
        const RUNNING: &str = "claude-2.1.302-auto-approved-running-1";
        const NOTICE_IDLE: &str = "claude-2.1.302-auto-refusal-notice-idle-1";
        const NOTICE_WORKING: &str = "claude-2.1.302-auto-refusal-notice-working-1";
        const NOTICE_EXPIRED: &str = "claude-2.1.302-auto-refusal-notice-expired-1";
        const ASK_FORM: &str = "claude-2.1.302-auto-ask-permission-1";
        const FORM_HIDING_NOTICE: &str = "claude-2.1.302-auto-ask-hiding-refusal-notice-1";
        const TWO_REFUSALS: &str = "claude-2.1.302-auto-verbose-two-refusals-1";
        const RESTORED: &str = "claude-2.1.302-auto-verbose-refusal-restored-idle-1";
        const REWRAPPED: &str = "claude-2.1.302-auto-verbose-refusal-rewrapped-idle-1";
        const REWRAPPED_FORM: &str = "claude-2.1.302-auto-verbose-refusal-rewrapped-form-1";
        const HIDDEN_BY_FORM: &str = "claude-2.1.302-auto-verbose-refusal-hidden-by-form-1";
        const VIEWER: &str = "claude-2.1.302-auto-transcript-viewer-1";
        const VERBOSE_VIEWER: &str = "claude-2.1.302-auto-verbose-transcript-viewer-1";
        const QUOTE: &str = "claude-2.1.302-auto-quote-false-positive-1";
        const VERBOSE_QUOTE: &str = "claude-2.1.302-auto-verbose-quote-false-positive-1";
        const UNAVAILABLE_NOTICE: &str = "claude-2.1.302-auto-unavailable-notice-1";
        const MANUAL_FOOTER: &str = "claude-2.1.302-auto-unavailable-manual-footer-1";
        const TIP_FORM: &str = "claude-2.1.302-access-permission-1";
        const TIP_ALLOW_PRE_STAGE: &str = "claude-2.1.302-access-allow-pre-stage-1";
        const TIP_ALLOW_RUNNING: &str = "claude-2.1.302-access-allow-running-1";
        const TIP_DENY_PRE_STAGE: &str = "claude-2.1.302-access-deny-pre-stage-1";
        const STARTUP_OFFER: &str = "claude-2.1.302-auto-env-setup-offer-1";
        const STARTUP_WIZARD: &str = "claude-2.1.302-auto-env-setup-wizard-1";
        const STARTUP_CANCELLED: &str = "claude-2.1.302-auto-env-setup-cancelled-idle-1";
        const READ_FORM: &str = "claude-2.1.309-read-outside-permission-1";
        const READ_LONG: &str = "claude-2.1.309-read-outside-long-path-1";
        const READ_ALLOW_PRE_STAGE: &str = "claude-2.1.309-read-outside-allow-pre-stage-1";
        const READ_DENY_PRE_STAGE: &str = "claude-2.1.309-read-outside-deny-pre-stage-1";
        const READ_ALLOW_CONTINUATION: &str = "claude-2.1.309-read-outside-allow-continuation-1";
        const READ_DENY_CONTINUATION: &str = "claude-2.1.309-read-outside-deny-continuation-1";
        const EDIT_READ_FORM: &str = "claude-2.1.309-edit-outside-permission-1";
        const READ_CHOICES: [&str; 2] = [
            "Yes, but ask again next time",
            "No, and ask again next time",
        ];

        const FORM: ObservationKind =
            ObservationKind::Interaction(InteractionClass::PermissionRequest);

        const REPLAY_CASES: &[&str] = &[
            READ_ALLOW_CONTINUATION,
            READ_DENY_CONTINUATION,
            READ_FORM,
            READ_LONG,
            READ_ALLOW_PRE_STAGE,
            READ_DENY_PRE_STAGE,
            EDIT_READ_FORM,
            "claude-2.1.302-access-allow-continuation-1",
            "claude-2.1.308-auto-tip-padded-question-1",
            TIP_ALLOW_PRE_STAGE,
            TIP_ALLOW_RUNNING,
            "claude-2.1.302-access-deny-continuation-1",
            TIP_DENY_PRE_STAGE,
            TIP_FORM,
            "claude-2.1.302-auto-approved-done-1",
            RUNNING,
            "claude-2.1.302-auto-ask-allow-continuation-1",
            "claude-2.1.302-auto-ask-deny-continuation-1",
            FORM_HIDING_NOTICE,
            "claude-2.1.302-auto-ask-hiding-refusal-notice-resized-1",
            ASK_FORM,
            STARTUP_CANCELLED,
            STARTUP_OFFER,
            STARTUP_WIZARD,
            "claude-2.1.302-auto-fresh-first-launch-notice-1",
            "claude-2.1.302-auto-fresh-onboarding-theme-1",
            IDLE,
            "claude-2.1.302-auto-model-switch-question-1",
            QUOTE,
            NOTICE_EXPIRED,
            NOTICE_IDLE,
            NOTICE_WORKING,
            VIEWER,
            "claude-2.1.302-auto-two-refusals-notice-1",
            MANUAL_FOOTER,
            UNAVAILABLE_NOTICE,
            VERBOSE_QUOTE,
            "claude-2.1.302-auto-verbose-refusal-above-form-1",
            HIDDEN_BY_FORM,
            RESTORED,
            REWRAPPED_FORM,
            REWRAPPED,
            VERBOSE_VIEWER,
            TWO_REFUSALS,
            "claude-2.1.302-default-manual-idle-1",
            "claude-2.1.302-trust-dialog-1",
        ];

        fn screen(id: &str) -> ScreenSnapshot {
            replay_as_captured(id, |_| {}, None)
        }

        fn detector() -> Detector {
            Detector::new(CodingAgent::Claude, Some(CLAUDE_VERSION))
        }

        fn observe(id: &str) -> ScreenObservation {
            detector().observe(&screen(id)).unwrap()
        }

        fn shown(operation: &Value) -> Option<String> {
            operation.as_str().map(|text| {
                text.split('\n')
                    .map(str::trim)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
        }

        #[test]
        fn bundled_claude_auto_fixtures_produce_their_primary_observation() {
            for &id in REPLAY_CASES {
                let expected = &bundled_fixture_value(id)["expected_observation"]["observe"];
                let observed = observe(id);
                assert_eq!(
                    observation_kind_name(observed.kind),
                    expected["kind"],
                    "{id}"
                );
                assert_eq!(observed.rule_id, expected["rule_id"], "{id}");
                assert_eq!(
                    observed.raw_evidence["native_version"], CLAUDE_VERSION,
                    "{id}"
                );
            }
        }

        #[test]
        fn bundled_claude_auto_ask_form_answers_allow_with_1_and_deny_with_2_ungated() {
            let form = observe(ASK_FORM);
            assert_eq!(form.match_evidence, MatchEvidence::Complete);
            assert!(!form.verified_noninteraction);
            assert_eq!(form.raw_evidence["operation"], ASK_ALLOW);
            assert_eq!(form.raw_evidence["choices"], json!(["Yes", "No"]));
            let default_form = screen("claude-2.1.302-default-permission-1");
            for decision in [PermissionDecision::Allow, PermissionDecision::Deny] {
                let plan = answer_plan(
                    CodingAgent::Claude,
                    ASK_RULE,
                    &AnswerKey::Decision(decision),
                )
                .expect("ask-rule answer plan");
                assert!(
                    plan.stages().iter().all(|stage| stage.gate().is_none()),
                    "{decision:?} is ungated"
                );
                let matched = detector()
                    .match_answer(&screen(ASK_FORM), &plan)
                    .unwrap()
                    .expect("the ask form matches its plan");
                assert_eq!(matched.choices(), &["Yes".to_owned(), "No".to_owned()]);
                assert!(Some(matched.semantic()) == form.fingerprint.as_ref());
                assert!(
                    detector()
                        .match_answer(&default_form, &plan)
                        .unwrap()
                        .is_none(),
                    "{decision:?} ask plan on the predecessor form"
                );
                let predecessor = answer_plan(
                    CodingAgent::Claude,
                    PERMISSION_RULE,
                    &AnswerKey::Decision(decision),
                )
                .unwrap();
                assert!(
                    detector()
                        .match_answer(&screen(ASK_FORM), &predecessor)
                        .unwrap()
                        .is_none(),
                    "{decision:?} predecessor plan on the ask form"
                );
            }
            for (id, operation) in [
                (FORM_HIDING_NOTICE, ASK_DENY),
                (
                    "claude-2.1.302-auto-ask-hiding-refusal-notice-resized-1",
                    ASK_DENY,
                ),
                (HIDDEN_BY_FORM, ASK_DENY_TWO),
                (REWRAPPED_FORM, ASK_DENY_TWO),
            ] {
                assert_eq!(
                    shown(&observe(id).raw_evidence["operation"]).as_deref(),
                    Some(operation),
                    "{id}"
                );
            }
        }

        #[test]
        fn bundled_claude_auto_tip_form_answers_allow_with_1_and_deny_with_4_ungated() {
            for (id, operation) in [
                (TIP_FORM, TIP_ALLOW),
                (TIP_ALLOW_PRE_STAGE, TIP_ALLOW),
                (TIP_DENY_PRE_STAGE, TIP_DENY),
            ] {
                let form = observe(id);
                assert_eq!(form.match_evidence, MatchEvidence::Complete, "{id}");
                assert!(!form.verified_noninteraction, "{id}");
                assert_eq!(form.raw_evidence["operation"], operation, "{id}");
                assert_eq!(form.raw_evidence["choices"], json!(["Yes", "No"]), "{id}");
            }
            let other_forms = [
                ("claude-2.1.302-default-permission-1", PERMISSION_RULE),
                (ASK_FORM, ASK_RULE),
            ];
            for (decision, pre_stage) in [
                (PermissionDecision::Allow, TIP_ALLOW_PRE_STAGE),
                (PermissionDecision::Deny, TIP_DENY_PRE_STAGE),
            ] {
                let plan = answer_plan(
                    CodingAgent::Claude,
                    TIP_RULE,
                    &AnswerKey::Decision(decision),
                )
                .expect("tip-rule answer plan");
                assert!(
                    plan.stages().iter().all(|stage| stage.gate().is_none()),
                    "{decision:?} is ungated"
                );
                let matched = detector()
                    .match_answer(&screen(pre_stage), &plan)
                    .unwrap()
                    .expect("the pre-stage form matches its plan");
                assert_eq!(matched.choices(), &["Yes".to_owned(), "No".to_owned()]);
                assert!(Some(matched.semantic()) == observe(pre_stage).fingerprint.as_ref());
                for (other, rule) in other_forms {
                    assert!(
                        detector()
                            .match_answer(&screen(other), &plan)
                            .unwrap()
                            .is_none(),
                        "{decision:?} tip plan on {other}"
                    );
                    let foreign =
                        answer_plan(CodingAgent::Claude, rule, &AnswerKey::Decision(decision))
                            .unwrap();
                    assert!(
                        detector()
                            .match_answer(&screen(pre_stage), &foreign)
                            .unwrap()
                            .is_none(),
                        "{decision:?} {rule} plan on the tip form"
                    );
                }
            }
            assert_eq!(
                observe("claude-2.1.302-default-permission-1").rule_id,
                PERMISSION_RULE
            );
        }

        #[test]
        fn bundled_claude_read_outside_dialogs_are_complete_permission_requests_with_their_operation()
         {
            let read = |path: &str| format!("Read(/tmp/cafleet-194/{path})");
            let long = "Read(/tmp/cafleet-194/claude-read-outside-long-001-outside/a-deeply-nested-directory-for-the-long-read-operation/secon\nd-level-directory-that-wraps-the-displayed-path/probe.txt)";
            let cases = [
                (
                    READ_FORM,
                    read("claude-read-outside-cells-001-outside/probe.txt"),
                    1,
                ),
                (READ_LONG, long.to_owned(), 2),
                (
                    READ_ALLOW_PRE_STAGE,
                    read("claude-read-outside-allow-001-outside/probe.txt"),
                    1,
                ),
                (
                    READ_DENY_PRE_STAGE,
                    read("claude-read-outside-deny-001-outside/probe.txt"),
                    1,
                ),
                (
                    EDIT_READ_FORM,
                    read("claude-edit-outside-cells-001-outside/edit-target.txt"),
                    1,
                ),
            ];

            for (id, operation, rows) in cases {
                let form = detector().observe(&screen(id)).unwrap();
                assert_eq!(form.kind, FORM, "{id}");
                assert_eq!(form.rule_id, READ_RULE, "{id}");
                assert_eq!(form.match_evidence, MatchEvidence::Complete, "{id}");
                assert!(!form.verified_noninteraction, "{id}");
                assert!(form.fingerprint.is_some(), "{id}");
                assert_eq!(form.raw_evidence["operation"], operation, "{id}");
                assert_eq!(form.raw_evidence["operation_rows"], rows, "{id}");
                assert_eq!(form.raw_evidence["choices"], json!(READ_CHOICES), "{id}");
            }
            for (id, top, bottom) in [(READ_FORM, 16, 34), (READ_LONG, 17, 36)] {
                let region = observe(id)
                    .matched_region
                    .expect("the dialog locates its live region");
                assert_eq!(
                    (region.top, region.bottom),
                    (top, bottom),
                    "{id}: the region runs from the heading to the closing line"
                );
            }
            assert!(
                observe(READ_FORM).fingerprint != observe(EDIT_READ_FORM).fingerprint,
                "a different displayed path is a different request"
            );
        }

        #[test]
        fn bundled_claude_read_outside_dialog_answers_allow_with_4_and_deny_with_3_ungated() {
            let other_forms = [
                ("claude-2.1.302-default-permission-1", PERMISSION_RULE),
                (ASK_FORM, ASK_RULE),
                (TIP_FORM, TIP_RULE),
            ];
            for (decision, pre_stage) in [
                (PermissionDecision::Allow, READ_ALLOW_PRE_STAGE),
                (PermissionDecision::Deny, READ_DENY_PRE_STAGE),
            ] {
                let plan = answer_plan(
                    CodingAgent::Claude,
                    READ_RULE,
                    &AnswerKey::Decision(decision),
                )
                .expect("read-outside answer plan");
                assert!(
                    plan.stages().iter().all(|stage| stage.gate().is_none()),
                    "{decision:?} is ungated"
                );
                let matched = detector()
                    .match_answer(&screen(pre_stage), &plan)
                    .unwrap()
                    .expect("the pre-stage dialog matches its plan");
                assert_eq!(matched.choices(), READ_CHOICES.map(String::from).as_slice());
                assert!(Some(matched.semantic()) == observe(pre_stage).fingerprint.as_ref());
                for (other, rule) in other_forms {
                    assert!(
                        detector()
                            .match_answer(&screen(other), &plan)
                            .unwrap()
                            .is_none(),
                        "{decision:?} read-outside plan on {other}"
                    );
                    let foreign =
                        answer_plan(CodingAgent::Claude, rule, &AnswerKey::Decision(decision))
                            .unwrap();
                    assert!(
                        detector()
                            .match_answer(&screen(pre_stage), &foreign)
                            .unwrap()
                            .is_none(),
                        "{decision:?} {rule} plan on the read-outside dialog"
                    );
                }
            }
        }

        #[test]
        fn bundled_claude_auto_startup_offer_and_wizard_are_separate_questions() {
            let offer = observe(STARTUP_OFFER);
            let wizard = observe(STARTUP_WIZARD);
            for (id, observed, choices) in [
                (
                    STARTUP_OFFER,
                    &offer,
                    json!(["Not now", "Don't show again"]),
                ),
                (STARTUP_WIZARD, &wizard, json!([])),
            ] {
                assert_eq!(observed.match_evidence, MatchEvidence::Complete, "{id}");
                assert!(!observed.verified_noninteraction, "{id}");
                assert_eq!(observed.raw_evidence["operation"], Value::Null, "{id}");
                assert_eq!(observed.raw_evidence["choices"], choices, "{id}");
                assert!(observed.fingerprint.is_some(), "{id}");
            }
            assert!(
                offer.fingerprint != wizard.fingerprint,
                "the offer and its wizard are separate dialogs"
            );
            for rule in [STARTUP_RULE, WIZARD_RULE] {
                for decision in [PermissionDecision::Allow, PermissionDecision::Deny] {
                    assert!(
                        answer_plan(CodingAgent::Claude, rule, &AnswerKey::Decision(decision))
                            .is_none(),
                        "{rule} {decision:?}"
                    );
                }
            }
            for choice in ["not-now", "dont-show-again"] {
                assert!(
                    answer_plan(
                        CodingAgent::Claude,
                        STARTUP_RULE,
                        &AnswerKey::Choice(choice.into())
                    )
                    .is_some(),
                    "{choice}"
                );
            }
            assert!(
                detector().answer_plans(WIZARD_RULE).is_empty(),
                "the wizard has no answer plan"
            );
        }
    }
    mod codex_wrapped_approval {
        use super::*;

        const FIXTURE: &str = "codex-0.177.3-exec-approval-wrapped-resized-tmux-90";
        const RULE: &str = "codex-exec-approval";
        const OPERATION: &str = concat!(
            "/usr/bin/touch\n",
            "CF275_ALLOW_long_relative_target_long_relative_target_long_relative_target_long_relati\n",
            "ve_target.executed",
        );

        fn detector() -> Detector {
            Detector::new(CodingAgent::Codex, Some("0.177.3"))
        }

        #[test]
        fn resized_native_request_preserves_every_displayed_operation_row() {
            let detector = detector();
            let screen = replay_as_captured(FIXTURE, |_| {}, None);
            let observed = detector.observe(&screen).unwrap();
            assert_eq!(observed.rule_id, RULE);
            assert_eq!(observed.match_evidence, MatchEvidence::Complete);
            assert_eq!(
                observed.matched_region,
                Some(ScreenRegion {
                    top: 28,
                    bottom: 46
                })
            );
            assert_eq!(observed.raw_evidence["operation"], OPERATION);
            assert_eq!(observed.raw_evidence["operation_rows"], 3);
        }

        #[test]
        fn a_changed_final_operation_row_changes_the_bound_request() {
            let detector = detector();
            let original = replay_as_captured(FIXTURE, |_| {}, None);
            let changed = replay_as_captured(
                FIXTURE,
                |rows| {
                    for row in [36, 42] {
                        rows[row] = rows[row].replace(".executed", ".rejected");
                    }
                },
                None,
            );
            let before = detector.observe(&original).unwrap();
            let after = detector.observe(&changed).unwrap();
            assert_eq!(before.rule_id, RULE);
            assert_eq!(after.rule_id, RULE);
            let before_identity = before
                .fingerprint
                .as_ref()
                .expect("original request identity");
            let after_identity = after
                .fingerprint
                .as_ref()
                .expect("updated request identity");
            assert!(before_identity != after_identity);
            assert_eq!(
                after.raw_evidence["operation"],
                OPERATION.replace(".executed", ".rejected")
            );
            for plan in detector.answer_plans(RULE) {
                let before = detector
                    .match_answer(&original, &plan)
                    .unwrap()
                    .expect("original plan");
                let after = detector
                    .match_answer(&changed, &plan)
                    .unwrap()
                    .expect("updated plan");
                assert!(
                    !before.same_request(&after),
                    "{:?}",
                    plan.capability().key()
                );
            }
        }

        #[test]
        fn incomplete_or_ambiguous_operation_rows_admit_no_answer() {
            let detector = detector();
            type ChangeRows = fn(&mut [String]);
            let cases: [(&str, ChangeRows); 5] = [
                ("missing command opener", |rows| rows[34].clear()),
                ("missing interior continuation", |rows| rows[35].clear()),
                ("clipped final continuation", |rows| rows[36].clear()),
                ("second command opener", |rows| {
                    rows[36] = "  $ echo other".to_owned()
                }),
                ("unindented continuation", |rows| {
                    rows[36] = rows[36].trim_start().to_owned()
                }),
            ];
            for (name, change) in cases {
                let screen = replay_as_captured(FIXTURE, |rows| change(rows), None);
                for plan in detector.answer_plans(RULE) {
                    assert!(
                        detector.match_answer(&screen, &plan).unwrap().is_none(),
                        "{name} {:?}",
                        plan.capability().key()
                    );
                }
            }
        }
    }

    mod claude_read_accept_edits {
        use super::*;

        const RULE: &str = "claude-read-file-permission";
        const OPERATION: &str = "Read(/private/tmp/c275.xxxxxxxx/work/CF275_ALLOW.txt)";
        const FIXTURES: [(&str, u16, u16); 2] = [
            ("claude-2.1.337-read-accept-edits-tmux-130", 33, 45),
            ("claude-2.1.337-read-accept-edits-herdr-232", 30, 42),
        ];

        #[test]
        fn forced_ask_read_matches_the_complete_region_and_single_request_digits() {
            let detector = Detector::new(CodingAgent::Claude, Some("2.1.337"));
            for (id, top, bottom) in FIXTURES {
                let screen = replay_as_captured(id, |_| {}, None);
                let observed = detector.observe(&screen).unwrap();
                assert_eq!(observed.rule_id, RULE, "{id}");
                assert_eq!(observed.match_evidence, MatchEvidence::Complete, "{id}");
                assert_eq!(
                    observed.kind,
                    ObservationKind::Interaction(InteractionClass::PermissionRequest),
                    "{id}"
                );
                assert_eq!(
                    observed.matched_region,
                    Some(ScreenRegion { top, bottom }),
                    "{id}"
                );
                assert_eq!(observed.raw_evidence["operation"], OPERATION, "{id}");
                assert_eq!(
                    observed.raw_evidence["choices"],
                    json!(["Yes", "No"]),
                    "{id}"
                );

                let plans = detector.answer_plans(RULE);
                assert_eq!(plans.len(), 2, "{id}");
                for (decision, digit, label) in [
                    (PermissionDecision::Allow, b"1", "Yes"),
                    (PermissionDecision::Deny, b"3", "No"),
                ] {
                    let plan = plans
                        .iter()
                        .find(|plan| plan.capability().key() == &AnswerKey::Decision(decision))
                        .unwrap_or_else(|| panic!("{id}: missing {decision:?} plan"));
                    assert_eq!(
                        plan.choice_scope(),
                        ChoiceScope::SingleRequest,
                        "{id} {decision:?}"
                    );
                    assert_eq!(plan.stages().len(), 1, "{id} {decision:?}");
                    assert_eq!(plan.stages()[0].bytes(), digit, "{id} {decision:?}");
                    assert!(plan.stages()[0].gate().is_none(), "{id} {decision:?}");
                    let answer = detector
                        .match_answer(&screen, plan)
                        .unwrap()
                        .unwrap_or_else(|| panic!("{id}: missing bound {decision:?} answer"));
                    assert_eq!(answer.choice_label(), label, "{id} {decision:?}");
                }
            }
        }

        #[test]
        fn forced_ask_read_rejects_incomplete_or_inconsistent_regions() {
            let detector = Detector::new(CodingAgent::Claude, Some("2.1.337"));
            type ChangeRegion = fn(&mut [String]);
            let cases: [(&str, ChangeRegion); 10] = [
                ("clipped heading", |rows| rows[0].clear()),
                ("wrong command", |rows| {
                    rows[3] = rows[3].replacen("Read(", "Edit(", 1)
                }),
                ("empty read target", |rows| rows[3] = " Read()".to_owned()),
                ("clipped operation", |rows| {
                    rows[3].pop();
                }),
                ("clipped session choice", |rows| {
                    rows[8] = rows[8].trim_end_matches(" for this session").to_owned()
                }),
                ("missing deny choice", |rows| rows[9].clear()),
                ("clipped footer", |rows| rows[11].clear()),
                ("reordered choices", |rows| rows.swap(8, 9)),
                ("question below choices", |rows| rows.swap(6, 9)),
                ("competing focus", |rows| rows[9] = " ❯ 3. No".to_owned()),
            ];
            for (id, top, bottom) in FIXTURES {
                for (name, change) in cases {
                    let screen = replay_as_captured(
                        id,
                        |rows| {
                            change(&mut rows[usize::from(top)..usize::from(bottom)]);
                        },
                        None,
                    );
                    let observed = detector.observe(&screen).unwrap();
                    assert!(
                        observed.rule_id != RULE
                            || observed.match_evidence != MatchEvidence::Complete,
                        "{id} {name}"
                    );
                    for plan in detector.answer_plans(RULE) {
                        assert!(
                            detector.match_answer(&screen, &plan).unwrap().is_none(),
                            "{id} {name}"
                        );
                    }
                }
            }
        }
    }

    mod bundled_claude_2_1_312 {
        use crate::coding_agent::terminal::tests::*;

        const VERSION_312: &str = "2.1.312";
        const DIALOG_A: &str = "claude-auto-default-nudge";
        const NOTICE: &str = "claude-question-pending-notice";
        const OFFER: &str = "claude-auto-startup";
        const WIZARD: &str = "claude-auto-env-setup-wizard";
        const READ: &str = "claude-read-file-permission";
        const EDIT: &str = "claude-edit-file-permission";
        const CREATE: &str = "claude-create-file-permission";
        const NO_TIP: &str = "claude-bash-permission-no-tip";
        const BASH: &str = "claude-bash-permission";
        const TIP: &str = "claude-bash-permission-auto-tip";
        const ASK: &str = "claude-auto-ask-permission";

        const REPLAY_CASES: &[&str] = &[
            "claude-2.1.312-auto-default-nudge-1",
            "claude-2.1.312-auto-default-accept-edits-nudge-1",
            "claude-2.1.312-auto-default-decline-pre-stage-1",
            "claude-2.1.312-auto-default-decline-post-stage-1-1",
            "claude-2.1.312-auto-default-decline-continuation-1",
            "claude-2.1.312-question-pending-notice-1",
            "claude-2.1.312-question-pending-after-clear-1",
            "claude-2.1.312-question-pending-send-notice-1",
            "claude-2.1.312-question-pending-after-send-1",
            "claude-2.1.312-question-pending-after-send-idle-1",
            "claude-2.1.312-auto-env-setup-offer-1",
            "claude-2.1.312-auto-env-setup-not-now-pre-stage-1",
            "claude-2.1.312-auto-env-setup-not-now-continuation-1",
            "claude-2.1.312-auto-env-setup-dont-show-again-pre-stage-1",
            "claude-2.1.312-auto-env-setup-dont-show-again-continuation-1",
            "claude-2.1.312-primary-auto-default-nudge-1",
            "claude-2.1.312-primary-default-permission-1",
            "claude-2.1.312-primary-closed-form-1",
            "claude-2.1.312-primary-idle-composer-1",
            "claude-2.1.312-primary-resized-narrow-1",
            "claude-2.1.312-primary-resized-idle-composer-1",
            "claude-2.1.312-read-file-permission-1",
            "claude-2.1.312-read-file-allow-pre-stage-1",
            "claude-2.1.312-read-file-deny-pre-stage-1",
            "claude-2.1.312-edit-file-permission-1",
            "claude-2.1.312-edit-file-allow-pre-stage-1",
            "claude-2.1.312-edit-file-deny-pre-stage-1",
            "claude-2.1.312-create-file-permission-1",
            "claude-2.1.312-create-file-allow-pre-stage-1",
            "claude-2.1.312-create-file-deny-pre-stage-1",
            "claude-2.1.312-bash-no-tip-permission-1",
            "claude-2.1.312-bash-no-tip-allow-pre-stage-1",
            "claude-2.1.312-bash-no-tip-deny-pre-stage-1",
            "claude-2.1.312-bash-no-tip-access-permission-1",
            "claude-2.1.312-panel-default-permission-1",
            "claude-2.1.312-panel-default-permission-144-1",
            "claude-2.1.312-panel-default-allow-pre-stage-1",
            "claude-2.1.312-read-file-batched-permission-1",
            "claude-2.1.312-read-file-batched-allow-post-stage-1",
            "claude-2.1.312-read-file-batched-deny-pre-stage-1",
            "claude-2.1.312-bash-batched-permission-1",
            "claude-2.1.302-auto-env-setup-offer-1",
            "claude-2.1.302-auto-env-setup-wizard-1",
        ];

        const PRIMARY: [&str; 2] = [
            "claude-2.1.312-primary-auto-default-nudge-1",
            "claude-2.1.312-primary-default-permission-1",
        ];
        const PANEL: [(&str, usize); 3] = [
            ("claude-2.1.312-panel-default-permission-1", 92),
            ("claude-2.1.312-panel-default-permission-144-1", 80),
            ("claude-2.1.312-panel-default-allow-pre-stage-1", 92),
        ];

        fn replay_document(document: &Value, alternate: bool) -> ScreenSnapshot {
            replay_fixture_value(document, |_| {}, alternate, None)
        }
        fn screen(id: &str) -> ScreenSnapshot {
            replay_as_captured(id, |_| {}, None)
        }
        fn detector() -> Detector {
            Detector::new(CodingAgent::Claude, Some(VERSION_312))
        }
        fn observe(id: &str) -> ScreenObservation {
            detector().observe(&screen(id)).unwrap()
        }
        fn observe_screen(screen: &ScreenSnapshot) -> ScreenObservation {
            detector().observe(screen).unwrap()
        }
        #[test]
        fn each_2_1_312_fixture_classifies_with_its_rule_and_evidence() {
            for &id in REPLAY_CASES {
                let expected = &bundled_fixture_value(id)["expected_observation"]["observe"];
                let observed = observe(id);
                assert_eq!(
                    observation_kind_name(observed.kind),
                    expected["kind"],
                    "{id}"
                );
                assert_eq!(observed.rule_id, expected["rule_id"], "{id}");
                assert_eq!(observed.raw_evidence["native_version"], VERSION_312, "{id}");
                assert_eq!(
                    observed.raw_evidence["rule_id"], expected["rule_id"],
                    "{id}"
                );
                let evidence = match observed.match_evidence {
                    MatchEvidence::Complete => "complete",
                    MatchEvidence::Conflicting => "conflicting",
                    MatchEvidence::Absent => "absent",
                };
                assert_eq!(evidence, expected["match_evidence"], "{id}");
                if matches!(observed.kind, ObservationKind::Interaction(_)) {
                    assert_eq!(
                        observed.raw_evidence["operation"], expected["operation"],
                        "{id}"
                    );
                    assert_eq!(
                        observed.raw_evidence["operation_rows"],
                        json!(expected["operation"].as_str().map(|_| 1)),
                        "{id}"
                    );
                    assert_eq!(
                        observed.raw_evidence["choices"], expected["choices"],
                        "{id}"
                    );
                    assert!(observed.fingerprint.is_some(), "{id}");
                    assert!(!observed.verified_noninteraction, "{id}");
                }
                assert_eq!(
                    observed.verified_noninteraction,
                    expected["verified_noninteraction"].as_bool().unwrap(),
                    "{id}"
                );
            }
        }

        #[test]
        fn primary_screen_fixtures_match_their_alternate_screen_rendering() {
            for id in PRIMARY {
                let document = bundled_fixture_value(id);
                let primary = observe_screen(&replay_document(document, false));
                let alternate = observe_screen(&replay_document(document, true));
                assert_primary_matches_alternate(id, &primary, &alternate);
                assert!(
                    matches!(primary.kind, ObservationKind::Interaction(_)),
                    "{id}"
                );
            }
        }

        fn full_width(document: &Value, separator: usize) -> Value {
            let mut full = document.clone();
            full.as_object_mut().unwrap().remove("cell_backgrounds");
            for line in full["lines"].as_array_mut().unwrap() {
                let text = line.as_str().unwrap();
                let separated = text.chars().nth(separator) == Some('│');
                if separated {
                    *line = json!(text.chars().take(separator).collect::<String>());
                }
            }
            full
        }

        #[test]
        fn sidebar_fixtures_match_their_full_width_rendering() {
            for (id, separator) in PANEL {
                let document = bundled_fixture_value(id);
                let beside = observe_screen(&replay_document(document, true));
                let full = observe_screen(&replay_document(&full_width(document, separator), true));
                assert_primary_matches_alternate(id, &beside, &full);
                assert_eq!(beside.rule_id, BASH, "{id}");
            }
        }

        const HEADINGS: [&str; 4] = [" Read file", " Edit file", " Create file", " Bash command"];
        const BATCHED: [&str; 3] = [
            "claude-2.1.312-read-file-batched-permission-1",
            "claude-2.1.312-read-file-batched-allow-post-stage-1",
            "claude-2.1.312-read-file-batched-deny-pre-stage-1",
        ];
        const HEADED_FORMS: [(&str, &str); 7] = [
            ("claude-2.1.312-read-file-permission-1", READ),
            ("claude-2.1.312-edit-file-permission-1", EDIT),
            ("claude-2.1.312-create-file-permission-1", CREATE),
            ("claude-2.1.312-bash-no-tip-permission-1", NO_TIP),
            ("claude-2.1.312-primary-default-permission-1", BASH),
            ("claude-2.1.302-access-permission-1", TIP),
            ("claude-2.1.302-auto-ask-permission-1", ASK),
        ];

        fn fixture_version(id: &str) -> &str {
            id.split('-').nth(1).unwrap()
        }
        fn observe_changed(id: &str, change: impl FnOnce(&mut Vec<String>)) -> ScreenObservation {
            let screen = replay_as_captured(id, change, None);
            Detector::new(CodingAgent::Claude, Some(fixture_version(id)))
                .observe(&screen)
                .unwrap()
        }
        fn heading_row(lines: &[String], width: usize) -> usize {
            let rows: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter(|(_, line)| {
                    let left: String = line.chars().take(width).collect();
                    HEADINGS.contains(&left.trim_end())
                })
                .map(|(row, _)| row)
                .collect();
            assert_eq!(rows.len(), 1, "{rows:?}");
            rows[0]
        }
        fn with_counter(lines: &mut [String], width: usize, counter: &str) {
            let row = heading_row(lines, width);
            let left: String = lines[row].chars().take(width).collect();
            let rest: String = lines[row].chars().skip(width).collect();
            lines[row] = format!(
                "{:<pad$}{counter}{rest}",
                left.trim_end(),
                pad = width - counter.chars().count()
            );
        }
        fn without_counter(lines: &mut [String]) -> String {
            let counter =
                Regex::new(r"^( (?:Read file|Edit file|Create file|Bash command)) +(\d+ of \d+)$")
                    .unwrap();
            let rows: Vec<(usize, String, String)> = lines
                .iter()
                .enumerate()
                .filter_map(|(row, line)| {
                    counter
                        .captures(line.trim_end())
                        .map(|found| (row, found[1].to_owned(), found[2].to_owned()))
                })
                .collect();
            assert_eq!(rows.len(), 1, "{rows:?}");
            let (row, heading, shown) = rows.into_iter().next().unwrap();
            lines[row] = heading;
            shown
        }

        #[test]
        fn batched_read_fixtures_match_their_counter_free_single_form() {
            for (id, shown) in BATCHED.into_iter().zip(["1 of 2", "2 of 2", "1 of 2"]) {
                let batched = observe(id);
                let mut stripped = None;
                let single = observe_changed(id, |lines| stripped = Some(without_counter(lines)));
                assert_eq!(stripped.as_deref(), Some(shown), "{id}");
                assert_primary_matches_alternate(id, &batched, &single);
                assert_eq!(batched.rule_id, READ, "{id}");
            }
        }

        #[test]
        fn a_heading_counter_changes_no_identity_on_every_heading_anchored_form() {
            let mut rules = BTreeSet::new();
            for (id, rule) in HEADED_FORMS {
                let width = bundled_fixture_value(id)["cols"].as_u64().unwrap() as usize;
                let single = observe_changed(id, |_| {});
                assert_eq!(single.rule_id, rule, "{id}");
                let counted = observe_changed(id, |lines| with_counter(lines, width, "10 of 12"));
                assert_primary_matches_alternate(id, &counted, &single);
                rules.insert(rule);
            }
            assert_eq!(
                rules,
                BTreeSet::from([READ, EDIT, CREATE, NO_TIP, BASH, TIP, ASK])
            );
        }

        #[test]
        fn a_heading_counter_of_another_shape_leaves_the_form_unmatched() {
            let id = "claude-2.1.312-read-file-permission-1";
            for counter in ["1 of", "of 2", "1/2", "1 of 2 queued", "one of two"] {
                let observed = observe_changed(id, |lines| with_counter(lines, 120, counter));
                assert_ne!(observed.rule_id, READ, "{counter}");
                assert!(
                    !matches!(observed.kind, ObservationKind::Interaction(_)),
                    "{counter}: {:?}",
                    observed.kind
                );
            }
        }

        #[test]
        fn batched_read_forms_resolve_the_single_request_digits() {
            for (decision, fixtures) in [
                (PermissionDecision::Allow, &BATCHED[..2]),
                (PermissionDecision::Deny, &BATCHED[2..]),
            ] {
                let plan = plan(READ, AnswerKey::Decision(decision)).unwrap();
                for id in fixtures {
                    assert!(
                        detector()
                            .match_answer(&screen(id), &plan)
                            .unwrap()
                            .is_some(),
                        "{id} {decision:?}"
                    );
                }
            }
        }

        fn plan(rule: &str, key: AnswerKey) -> Option<AnswerPlan> {
            answer_plan(CodingAgent::Claude, rule, &key)
        }
        #[test]
        fn dialog_a_decline_resolves_to_two_marker_gated_stages() {
            let decline =
                plan(DIALOG_A, AnswerKey::Choice("decline".into())).expect("Dialog A decline plan");
            assert!(
                decline
                    .stages()
                    .iter()
                    .all(|stage| stage.required_focus_choice_id().is_some()),
                "every decline stage is marker-gated"
            );
            for (fixture, focus) in [
                ("claude-2.1.312-auto-default-decline-pre-stage-1", "accept"),
                (
                    "claude-2.1.312-auto-default-decline-post-stage-1-1",
                    "decline",
                ),
                ("claude-2.1.312-primary-auto-default-nudge-1", "accept"),
            ] {
                let matched = detector()
                    .match_answer(&screen(fixture), &decline)
                    .unwrap()
                    .expect("the decline plan matches its dialog");
                assert_eq!(matched.focused_choice_id(), Some(focus), "{fixture}");
            }
        }

        #[test]
        fn dialog_b_offer_choices_resolve_to_their_single_digits() {
            for choice in ["not-now", "dont-show-again"] {
                let plan = plan(OFFER, AnswerKey::Choice(choice.into())).expect("offer plan");
                for fixture in [
                    "claude-2.1.312-auto-env-setup-offer-1",
                    "claude-2.1.302-auto-env-setup-offer-1",
                ] {
                    assert!(
                        detector()
                            .match_answer(&screen(fixture), &plan)
                            .unwrap()
                            .is_some(),
                        "{choice} {fixture}"
                    );
                }
            }
        }

        #[test]
        fn no_plan_selects_a_yes_choice_of_either_nudge_dialog() {
            assert!(plan(DIALOG_A, AnswerKey::Choice("accept".into())).is_none());
            assert!(plan(OFFER, AnswerKey::Choice("yes".into())).is_none());
            for rule in [WIZARD, NOTICE] {
                assert!(detector().answer_plans(rule).is_empty(), "{rule}");
            }
            for rule in [DIALOG_A, OFFER, WIZARD, NOTICE] {
                for decision in [PermissionDecision::Allow, PermissionDecision::Deny] {
                    assert!(
                        plan(rule, AnswerKey::Decision(decision)).is_none(),
                        "{rule}"
                    );
                }
            }
        }

        #[test]
        fn file_and_no_tip_decisions_resolve_to_their_single_request_digits() {
            for (rule, pre_stages) in [
                (
                    READ,
                    [
                        "claude-2.1.312-read-file-allow-pre-stage-1",
                        "claude-2.1.312-read-file-deny-pre-stage-1",
                    ],
                ),
                (
                    EDIT,
                    [
                        "claude-2.1.312-edit-file-allow-pre-stage-1",
                        "claude-2.1.312-edit-file-deny-pre-stage-1",
                    ],
                ),
                (
                    CREATE,
                    [
                        "claude-2.1.312-create-file-allow-pre-stage-1",
                        "claude-2.1.312-create-file-deny-pre-stage-1",
                    ],
                ),
                (
                    NO_TIP,
                    [
                        "claude-2.1.312-bash-no-tip-allow-pre-stage-1",
                        "claude-2.1.312-bash-no-tip-deny-pre-stage-1",
                    ],
                ),
            ] {
                for (decision, pre_stage) in [PermissionDecision::Allow, PermissionDecision::Deny]
                    .into_iter()
                    .zip(pre_stages)
                {
                    let plan = plan(rule, AnswerKey::Decision(decision))
                        .unwrap_or_else(|| panic!("{rule} {decision:?} plan"));
                    assert!(
                        plan.stages().iter().all(|stage| stage.gate().is_none()),
                        "{rule} {decision:?}"
                    );
                    assert!(
                        detector()
                            .match_answer(&screen(pre_stage), &plan)
                            .unwrap()
                            .is_some(),
                        "{pre_stage}"
                    );
                }
                for key in ["allow-once", "deny-once"] {
                    assert!(
                        plan(rule, AnswerKey::Choice(key.into())).is_none(),
                        "{rule}"
                    );
                }
            }
        }
    }
    mod bundled_claude_ask_user_question {
        use crate::coding_agent::terminal::tests::*;

        const ASK_VERSION: &str = "2.1.322";
        const FORM_RULE: &str = "claude-ask-user-question";
        const REVIEW_RULE: &str = "claude-ask-user-question-review";

        pub(super) const FORMS: [&str; 19] = [
            "claude-2.1.322-ask-single-tmux-120-1",
            "claude-2.1.322-ask-tabs-tmux-120-1",
            "claude-2.1.322-ask-tabs-tmux-120-2",
            "claude-2.1.322-ask-multi-tmux-120-1",
            "claude-2.1.322-ask-multi-tmux-120-2",
            "claude-2.1.322-ask-multi-tmux-120-3",
            "claude-2.1.322-ask-review-tmux-120-1",
            "claude-2.1.322-ask-review-narrow-tmux-060-1",
            "claude-2.1.322-ask-typing-tmux-120-1",
            "claude-2.1.322-ask-typing-tmux-120-2",
            "claude-2.1.322-ask-narrow-tmux-060-1",
            "claude-2.1.322-ask-pending-tmux-120-1",
            "claude-2.1.322-ask-single-herdr-359-1",
            "claude-2.1.322-ask-tabs-herdr-359-1",
            "claude-2.1.322-ask-tabs-herdr-359-2",
            "claude-2.1.322-ask-multi-herdr-359-1",
            "claude-2.1.322-ask-multi-herdr-359-2",
            "claude-2.1.322-ask-multi-herdr-359-3",
            "claude-2.1.322-ask-review-herdr-359-1",
        ];
        pub(super) const REVIEWS: [&str; 4] = [
            "claude-2.1.322-ask-review-tmux-120-2",
            "claude-2.1.322-ask-review-narrow-tmux-060-2",
            "claude-2.1.322-ask-review-narrow-tmux-040-2",
            "claude-2.1.322-ask-review-herdr-359-2",
        ];
        pub(super) const BELOW_W_MIN: [&str; 2] = [
            "claude-2.1.322-ask-narrow-tmux-040-1",
            "claude-2.1.322-ask-review-narrow-tmux-040-1",
        ];
        pub(super) const QUOTED: &str = "claude-2.1.322-ask-quoted-tmux-120-1";
        pub(super) const CLOSED: [&str; 2] = [
            "claude-2.1.322-ask-single-closed-tmux-120-1",
            "claude-2.1.322-ask-single-closed-herdr-359-1",
        ];
        /// Native dialogs drawn with the AskUserQuestion component.
        const SAME_COMPONENT: [&str; 1] = ["claude-2.1.302-auto-model-switch-question-1"];
        const TRANSCRIPT_VIEWERS: [&str; 2] = [
            "claude-2.1.302-auto-transcript-viewer-1",
            "claude-2.1.302-auto-verbose-transcript-viewer-1",
        ];

        fn observe(id: &str) -> ScreenObservation {
            observe_bundled(
                CodingAgent::Claude,
                ASK_VERSION,
                &replay_as_captured(id, |_| {}, None),
            )
        }

        fn assert_choiceless_question(id: &str, rule: &str) {
            let observed = observe(id);
            assert_eq!(
                observed.kind,
                ObservationKind::Interaction(InteractionClass::Question),
                "{id}"
            );
            assert_eq!(observed.rule_id, rule, "{id}");
            assert_eq!(observed.match_evidence, MatchEvidence::Complete, "{id}");
            assert!(!observed.verified_noninteraction, "{id}");
            assert_eq!(observed.raw_evidence["operation"], Value::Null, "{id}");
            assert_eq!(observed.raw_evidence["choices"], json!([]), "{id}");
            assert!(observed.fingerprint.is_some(), "{id}");
        }

        fn assert_no_question(id: &str) {
            let observed = observe(id);
            assert_ne!(
                observed.kind,
                ObservationKind::Interaction(InteractionClass::Question),
                "{id} is decided by {}",
                observed.rule_id
            );
            assert!(
                observed.rule_id != FORM_RULE && observed.rule_id != REVIEW_RULE,
                "{id} is decided by {}",
                observed.rule_id
            );
        }

        #[test]
        fn every_ask_user_question_form_capture_opens_a_choiceless_question() {
            for id in FORMS {
                assert_choiceless_question(id, FORM_RULE);
            }
        }

        #[test]
        fn a_native_dialog_drawn_with_the_same_component_opens_the_same_choiceless_question() {
            for id in SAME_COMPONENT {
                assert_choiceless_question(id, FORM_RULE);
            }
        }

        #[test]
        fn every_review_your_answers_capture_opens_a_choiceless_question() {
            for id in REVIEWS {
                assert_choiceless_question(id, REVIEW_RULE);
            }
        }

        #[test]
        fn a_form_narrower_than_its_w_min_is_unmatched() {
            for id in BELOW_W_MIN {
                let observed = observe(id);
                assert_eq!(observed.kind, ObservationKind::Unknown, "{id}");
                assert_eq!(observed.rule_id, "unmatched-screen", "{id}");
            }
        }

        #[test]
        fn the_quoted_form_and_the_transcript_viewers_yield_no_question() {
            for id in std::iter::once(QUOTED).chain(TRANSCRIPT_VIEWERS) {
                assert_no_question(id);
            }
        }

        #[test]
        fn the_answered_form_returns_to_a_verified_idle_composer() {
            for id in CLOSED {
                let observed = observe(id);
                assert_eq!(observed.kind, ObservationKind::ComposerEmpty, "{id}");
                assert!(observed.verified_noninteraction, "{id}");
            }
        }
    }
    mod bundled_backends {
        use crate::coding_agent::terminal::tests::*;

        #[test]
        fn cited_submission_screens_show_composer_stages_without_interactions() {
            for (backend, run) in [
                (CodingAgent::Claude, "2.1.308"),
                (CodingAgent::Codex, "0.163.0"),
                (CodingAgent::Opencode, "2.1.4"),
            ] {
                let detector = Detector::new(backend, Some(run));
                let (_, file) = bundled_corpus()
                    .iter()
                    .find(|(agent, _)| *agent == backend)
                    .unwrap();
                for (operation, name) in [
                    (ComposerOperation::Prompt, "prompt"),
                    (ComposerOperation::Exec, "exec"),
                ] {
                    backend
                        .composer_plan(operation)
                        .unwrap_or_else(|| panic!("{backend:?} {name} plan"));
                    let cited = file["citations"][format!("submission/{name}")]
                        .as_array()
                        .unwrap();
                    for id in cited.iter().map(|id| id.as_str().unwrap()) {
                        let screen = replay_as_captured(id, |_| {}, None);
                        let observed = detector.observe(&screen).unwrap();
                        assert!(
                            !matches!(observed.kind, ObservationKind::Interaction(_)),
                            "{id}: a composer stage is never an interaction"
                        );
                    }
                }
            }
        }
    }
    mod bundled_opencode {
        use crate::coding_agent::terminal::tests::*;
        use std::collections::BTreeSet;

        const OPENCODE_VERSION: &str = "2.1.4";
        const PERMISSION_RULE: &str = "opencode-shell-permission";
        const REASON_RULE: &str = "opencode-reject-reason";
        const COMPACT_RULE: &str = "opencode-shell-permission-compact";
        const COMPACT_REASON_RULE: &str = "opencode-reject-reason-compact";
        const IDLE_RULE: &str = "opencode-idle-composer";
        const PERMISSION_FIXTURE: &str = "opencode-2.1.4-ask-permission-1";
        const ALLOW_FIXTURE: &str = "opencode-2.1.4-allow-pre-stage-1";
        const DENY_1_FIXTURE: &str = "opencode-2.1.4-deny-pre-stage-1";
        const DENY_2_FIXTURE: &str = "opencode-2.1.4-deny-pre-stage-2";
        const DENY_3_FIXTURE: &str = "opencode-2.1.4-deny-pre-stage-3";
        const ALWAYS_FIXTURE: &str = "opencode-2.1.4-focus-always-1";
        const IDLE_FIXTURE: &str = "opencode-2.1.4-idle-composer-1";
        const NARROW_FIXTURE: &str = "opencode-2.1.4-narrow-permission-057-1";
        const NARROW_DENY_2_FIXTURE: &str = "opencode-2.1.4-narrow-deny-pre-stage-2-057-1";
        const NARROW_DENY_3_FIXTURE: &str = "opencode-2.1.4-narrow-deny-pre-stage-3-057-1";
        const NARROW_LONG_FIXTURE: &str = "opencode-2.1.4-narrow-long-command-057-1";
        const NARROW_IDLE_FIXTURE: &str = "opencode-2.1.4-narrow-idle-composer-057-1";
        const COMPACT_FIXTURE: &str = "opencode-2.1.4-compact-permission-055-1";
        const COMPACT_DENY_2_FIXTURE: &str = "opencode-2.1.4-compact-deny-pre-stage-2-055-1";
        const COMPACT_DENY_3_FIXTURE: &str = "opencode-2.1.4-compact-deny-pre-stage-3-055-1";
        const MIN_FIXTURE: &str = "opencode-2.1.4-narrow-permission-min-1";
        const MIN_DENY_2_FIXTURE: &str = "opencode-2.1.4-narrow-deny-pre-stage-2-min-1";
        const MIN_DENY_3_FIXTURE: &str = "opencode-2.1.4-narrow-deny-pre-stage-3-min-1";
        /// Each narrow form fixture, the request rule it matches, its displayed command rows and
        /// the choice its captured backgrounds focus.
        const NARROW_FORMS: [(&str, &str, [&str; 2], &str); 6] = [
            (
                NARROW_FIXTURE,
                PERMISSION_RULE,
                [
                    "/tmp/cafleet-194/opencode-narrow-cells-057/",
                    "permission-probe allow",
                ],
                "allow-once",
            ),
            (
                NARROW_DENY_2_FIXTURE,
                PERMISSION_RULE,
                [
                    "/tmp/cafleet-194/opencode-narrow-deny-002-057/",
                    "permission-probe deny",
                ],
                "deny-once",
            ),
            (
                COMPACT_FIXTURE,
                COMPACT_RULE,
                [
                    "/tmp/cafleet-194/opencode-compact-cells-055/",
                    "permission-probe allow",
                ],
                "allow-once",
            ),
            (
                COMPACT_DENY_2_FIXTURE,
                COMPACT_RULE,
                [
                    "/tmp/cafleet-194/opencode-compact-deny-002-055/",
                    "permission-probe deny",
                ],
                "deny-once",
            ),
            (
                MIN_FIXTURE,
                COMPACT_RULE,
                [
                    "/tmp/cafleet-194/opencode-narrow-",
                    "cells-min/permission-probe allow",
                ],
                "allow-once",
            ),
            (
                MIN_DENY_2_FIXTURE,
                COMPACT_RULE,
                [
                    "/tmp/cafleet-194/opencode-narrow-",
                    "deny-002-min/permission-probe deny",
                ],
                "deny-once",
            ),
        ];
        const FORM_FIXTURES: [(&str, &str, &str); 5] = [
            (PERMISSION_FIXTURE, "opencode-cells-001", "allow"),
            (ALLOW_FIXTURE, "opencode-ans-allow-001", "allow"),
            (DENY_1_FIXTURE, "opencode-ans-deny-001", "deny"),
            (DENY_2_FIXTURE, "opencode-ans-deny-002", "deny"),
            (ALWAYS_FIXTURE, "opencode-focus-always-002", "deny"),
        ];
        const HEADING: &str = "  △ Permission required";
        const CHOICE_ROW: &str = "   Allow once   Always allow   Reject                                             ⇆ select  enter confirm  esc reject";

        type LineChange = Box<dyn Fn(&mut Vec<String>)>;

        fn replay(id: &str) -> ScreenSnapshot {
            replay_changed(id, |_| {}, None)
        }

        fn replay_changed(
            id: &str,
            change: impl FnOnce(&mut Vec<String>),
            cursor: Option<(u16, u16)>,
        ) -> ScreenSnapshot {
            replay_fixture_value(bundled_fixture_value(id), change, false, cursor)
        }

        fn detector() -> Detector {
            Detector::new(CodingAgent::Opencode, Some(OPENCODE_VERSION))
        }

        fn observe(screen: &ScreenSnapshot) -> ScreenObservation {
            detector().observe(screen).unwrap()
        }

        fn plan(decision: PermissionDecision) -> AnswerPlan {
            answer_plan(
                CodingAgent::Opencode,
                PERMISSION_RULE,
                &AnswerKey::Decision(decision),
            )
            .expect("measured bundled OpenCode answer plan")
        }

        fn focused(screen: &ScreenSnapshot) -> Option<String> {
            let detector = detector();
            let mut resolved = BTreeSet::new();
            for decision in [PermissionDecision::Allow, PermissionDecision::Deny] {
                let matched = detector
                    .match_answer(screen, &plan(decision))
                    .unwrap()
                    .expect("the form matches both plans whatever its focus");
                resolved.insert(matched.focused_choice_id().map(str::to_owned));
            }
            assert_eq!(resolved.len(), 1, "both plans share the focus matcher");
            resolved.pop_first().unwrap()
        }

        fn assert_form(observation: &ScreenObservation, case: &str, probe: &str) {
            assert_eq!(
                observation.kind,
                ObservationKind::Interaction(InteractionClass::PermissionRequest),
                "{case}"
            );
            assert_eq!(observation.rule_id, PERMISSION_RULE, "{case}");
            assert_eq!(
                observation.match_evidence,
                MatchEvidence::Complete,
                "{case}"
            );
            assert_eq!(observation.raw_evidence["native_version"], OPENCODE_VERSION);
            assert!(!observation.verified_noninteraction);
            assert_eq!(
                observation.raw_evidence["operation"],
                json!(format!("/tmp/cafleet-194/{case}/permission-probe {probe}")),
                "{case}"
            );
            assert_eq!(observation.raw_evidence["operation_rows"], json!(1));
            assert_eq!(
                observation.raw_evidence["choices"],
                json!(["Allow once", "Reject"])
            );
            let region = observation.matched_region.expect("live form region");
            assert_eq!((region.top, region.bottom), (10, 22), "{case}");
        }

        fn plan_for(request: &str, decision: PermissionDecision) -> AnswerPlan {
            answer_plan(
                CodingAgent::Opencode,
                request,
                &AnswerKey::Decision(decision),
            )
            .unwrap()
        }

        fn focused_on(request: &str, screen: &ScreenSnapshot) -> Option<String> {
            let detector = detector();
            let mut resolved = BTreeSet::new();
            for decision in [PermissionDecision::Allow, PermissionDecision::Deny] {
                let matched = detector
                    .match_answer(screen, &plan_for(request, decision))
                    .unwrap()
                    .unwrap_or_else(|| panic!("the {request} form matches the {decision:?} plan"));
                resolved.insert(matched.focused_choice_id().map(str::to_owned));
            }
            assert_eq!(resolved.len(), 1, "both plans share the focus matcher");
            resolved.pop_first().unwrap()
        }

        #[test]
        fn bundled_opencode_detects_every_narrow_and_compact_form_fixture() {
            for (id, request, rows, focus) in NARROW_FORMS {
                let observed = observe(&replay(id));
                assert_eq!(
                    observed.kind,
                    ObservationKind::Interaction(InteractionClass::PermissionRequest),
                    "{id}"
                );
                assert_eq!(observed.rule_id, request, "{id}");
                assert_eq!(observed.match_evidence, MatchEvidence::Complete, "{id}");
                assert!(!observed.verified_noninteraction, "{id}");
                assert_eq!(observed.raw_evidence["operation"], rows.join("\n"), "{id}");
                assert_eq!(observed.raw_evidence["operation_rows"], 2, "{id}");
                assert_eq!(
                    observed.raw_evidence["choices"],
                    json!(["Allow once", "Reject"]),
                    "{id}"
                );
                assert!(observed.fingerprint.is_some(), "{id}");
                assert_eq!(
                    focused_on(request, &replay(id)).as_deref(),
                    Some(focus),
                    "{id}"
                );
            }
        }

        #[test]
        fn bundled_opencode_narrow_stage_gates_hold_on_their_pre_stage_fixtures() {
            for (request, reason, cells, deny_2, deny_3) in [
                (
                    PERMISSION_RULE,
                    REASON_RULE,
                    NARROW_FIXTURE,
                    NARROW_DENY_2_FIXTURE,
                    NARROW_DENY_3_FIXTURE,
                ),
                (
                    COMPACT_RULE,
                    COMPACT_REASON_RULE,
                    COMPACT_FIXTURE,
                    COMPACT_DENY_2_FIXTURE,
                    COMPACT_DENY_3_FIXTURE,
                ),
                (
                    COMPACT_RULE,
                    COMPACT_REASON_RULE,
                    MIN_FIXTURE,
                    MIN_DENY_2_FIXTURE,
                    MIN_DENY_3_FIXTURE,
                ),
            ] {
                let allow = plan_for(request, PermissionDecision::Allow);
                let deny = plan_for(request, PermissionDecision::Deny);
                let cells_focus = focused_on(request, &replay(cells));
                assert_eq!(
                    cells_focus.as_deref(),
                    allow.stages()[0].required_focus_choice_id(),
                    "{cells} allow stage 1"
                );
                assert_eq!(
                    cells_focus.as_deref(),
                    deny.stages()[0].required_focus_choice_id(),
                    "{cells} deny stage 1"
                );
                assert_eq!(
                    focused_on(request, &replay(deny_2)).as_deref(),
                    deny.stages()[1].required_focus_choice_id(),
                    "{deny_2}"
                );
                let dialog = observe(&replay(deny_3));
                assert_eq!(
                    dialog.kind,
                    ObservationKind::PermissionContinuation,
                    "{deny_3}"
                );
                assert_eq!(dialog.match_evidence, MatchEvidence::Complete, "{deny_3}");
                assert_eq!(dialog.rule_id, reason, "{deny_3}");
                assert_eq!(
                    Some(dialog.rule_id.as_str()),
                    deny.stages()[2].required_screen_rule_id(),
                    "{deny_3}"
                );
                assert_eq!(
                    dialog.continues_rule_id.as_deref(),
                    Some(request),
                    "{deny_3}"
                );
                for plan in [&allow, &deny] {
                    assert!(
                        detector()
                            .match_answer(&replay(deny_3), plan)
                            .unwrap()
                            .is_none(),
                        "{deny_3}: the rejection-reason dialog is not an answerable form"
                    );
                }
            }
        }

        #[test]
        fn bundled_opencode_narrow_reject_dialogs_require_the_empty_placeholder() {
            for id in [
                NARROW_DENY_3_FIXTURE,
                COMPACT_DENY_3_FIXTURE,
                MIN_DENY_3_FIXTURE,
            ] {
                let placeholder = fixture_lines(id)
                    .iter()
                    .rposition(|line| line.contains("Tell OpenCode what to do differently"))
                    .expect("the dialog shows its placeholder");
                let typed = observe(&replay_changed(
                    id,
                    |lines| {
                        lines[placeholder] = lines[placeholder].replacen(
                            "Tell OpenCode what to do differently",
                            "run it in the sandbox instead       ",
                            1,
                        )
                    },
                    None,
                ));
                assert_ne!(typed.kind, ObservationKind::PermissionContinuation, "{id}");
                assert_ne!(typed.rule_id, REASON_RULE, "{id}");
                assert_ne!(typed.rule_id, COMPACT_REASON_RULE, "{id}");
            }
        }

        #[test]
        fn bundled_opencode_clipped_long_command_yields_no_request() {
            let observed = observe(&replay(NARROW_LONG_FIXTURE));
            assert_ne!(
                observed.kind,
                ObservationKind::Interaction(InteractionClass::PermissionRequest)
            );
            assert_ne!(observed.rule_id, PERMISSION_RULE);
            assert_ne!(observed.rule_id, COMPACT_RULE);
            assert!(observed.fingerprint.is_none());
            for request in [PERMISSION_RULE, COMPACT_RULE] {
                for decision in [PermissionDecision::Allow, PermissionDecision::Deny] {
                    assert!(
                        detector()
                            .match_answer(
                                &replay(NARROW_LONG_FIXTURE),
                                &plan_for(request, decision)
                            )
                            .unwrap()
                            .is_none(),
                        "{request} {decision:?}"
                    );
                }
            }
        }

        #[test]
        fn bundled_opencode_legacy_narrow_capture_without_styles_holds_admission() {
            let observed = observe(&replay(NARROW_IDLE_FIXTURE));
            assert_eq!(observed.kind, ObservationKind::Unknown);
            assert!(!observed.verified_noninteraction);
        }

        #[test]
        fn bundled_opencode_detects_each_native_form_from_its_live_region() {
            for (form, case, probe) in FORM_FIXTURES {
                let observation = observe(&replay(form));
                assert_form(&observation, case, probe);
                assert!(observation.fingerprint.is_some());
            }
            let detector = detector();
            let a = detector.observe(&replay(DENY_1_FIXTURE)).unwrap();
            let b = detector.observe(&replay(DENY_2_FIXTURE)).unwrap();
            assert!(
                a.fingerprint != b.fingerprint,
                "different cases carry different operations"
            );
            let cursor_elsewhere = observe(&replay_changed(DENY_1_FIXTURE, |_| {}, Some((5, 0))));
            assert_form(&cursor_elsewhere, "opencode-ans-deny-001", "deny");
        }

        #[test]
        fn bundled_opencode_focus_resolves_from_the_captured_cell_backgrounds() {
            for (id, expected) in [
                (PERMISSION_FIXTURE, Some("allow-once")),
                (ALLOW_FIXTURE, Some("allow-once")),
                (DENY_1_FIXTURE, Some("allow-once")),
                (DENY_2_FIXTURE, Some("deny-once")),
                (ALWAYS_FIXTURE, None),
            ] {
                assert_eq!(focused(&replay(id)).as_deref(), expected, "{id}");
            }
            let mut text_only = bundled_fixture_value(PERMISSION_FIXTURE).clone();
            text_only
                .as_object_mut()
                .unwrap()
                .remove("cell_backgrounds");
            let screen = replay_fixture_value(&text_only, |_| {}, false, None);
            assert_form(&observe(&screen), "opencode-cells-001", "allow");
            assert_eq!(
                focused(&screen),
                None,
                "the form marks focus by cell background only"
            );
        }

        #[test]
        fn bundled_opencode_focus_resolution_is_independent_of_the_theme_colours() {
            for (id, expected) in [
                (PERMISSION_FIXTURE, Some("allow-once")),
                (DENY_2_FIXTURE, Some("deny-once")),
                (ALWAYS_FIXTURE, None),
            ] {
                let mut screen = bundled_fixture_value(id).clone();
                for run in screen["cell_backgrounds"].as_array_mut().unwrap() {
                    let rgb = (
                        run["bg"]["r"].clone(),
                        run["bg"]["g"].clone(),
                        run["bg"]["b"].clone(),
                    );
                    run["bg"] = if rgb == (json!(250), json!(178), json!(131)) {
                        json!({"kind":"indexed","index":214})
                    } else if rgb == (json!(30), json!(30), json!(30)) {
                        json!({"kind":"rgb","r":238,"g":238,"b":238})
                    } else {
                        json!({"kind":"indexed","index":250})
                    };
                }
                let rethemed = replay_fixture_value(&screen, |_| {}, false, None);
                assert_eq!(focused(&rethemed).as_deref(), expected, "{id}");
            }
        }

        #[test]
        fn bundled_opencode_stage_gates_hold_on_their_pre_stage_fixtures() {
            let allow = plan(PermissionDecision::Allow);
            assert_eq!(
                focused(&replay(ALLOW_FIXTURE)).as_deref(),
                allow.stages()[0].required_focus_choice_id()
            );
            let deny = plan(PermissionDecision::Deny);
            assert_eq!(
                focused(&replay(DENY_1_FIXTURE)).as_deref(),
                deny.stages()[0].required_focus_choice_id()
            );
            assert_eq!(
                focused(&replay(DENY_2_FIXTURE)).as_deref(),
                deny.stages()[1].required_focus_choice_id()
            );
            let dialog = observe(&replay(DENY_3_FIXTURE));
            assert_eq!(dialog.kind, ObservationKind::PermissionContinuation);
            assert_eq!(dialog.match_evidence, MatchEvidence::Complete);
            assert_eq!(
                Some(dialog.rule_id.as_str()),
                deny.stages()[2].required_screen_rule_id()
            );
            assert!(!dialog.verified_noninteraction);
            for decision in [PermissionDecision::Allow, PermissionDecision::Deny] {
                assert!(
                    detector()
                        .match_answer(&replay(DENY_3_FIXTURE), &plan(decision))
                        .unwrap()
                        .is_none(),
                    "the rejection-reason dialog is not an answerable form"
                );
            }
            let always = focused(&replay(ALWAYS_FIXTURE));
            for stage in allow.stages().iter().chain(deny.stages()) {
                if let Some(gate) = stage.required_focus_choice_id() {
                    assert_ne!(
                        always.as_deref(),
                        Some(gate),
                        "no focus gate holds on Always allow"
                    );
                }
            }
        }

        #[test]
        fn bundled_opencode_reject_reason_requires_the_empty_placeholder_textarea() {
            let typed = observe(&replay_changed(
                DENY_3_FIXTURE,
                |lines| {
                    lines[21] = lines[21].replacen(
                        "Tell OpenCode what to do differently",
                        "run it in the sandbox instead      ",
                        1,
                    )
                },
                None,
            ));
            assert_ne!(typed.kind, ObservationKind::PermissionContinuation);
            assert_ne!(typed.rule_id, REASON_RULE);
            let appended = observe(&replay_changed(
                DENY_3_FIXTURE,
                |lines| {
                    lines[21] = lines[21].replacen(
                        "Tell OpenCode what to do differently ",
                        "Tell OpenCode what to do differently!",
                        1,
                    )
                },
                None,
            ));
            assert_ne!(
                appended.rule_id, REASON_RULE,
                "the span equals the placeholder exactly"
            );
            let without_prompt = observe(&replay_changed(
                DENY_3_FIXTURE,
                |lines| lines[12] = String::new(),
                None,
            ));
            assert_ne!(without_prompt.rule_id, REASON_RULE);
        }

        #[test]
        fn bundled_opencode_idle_composer_is_a_verified_non_interaction_boundary() {
            let clear = "opencode-2.4.5-composer-259-tmux-member-clear-120";
            let idle = observe(&replay(clear));
            assert_eq!(idle.kind, ObservationKind::ComposerEmpty);
            assert_eq!(idle.match_evidence, MatchEvidence::Complete);
            assert!(idle.verified_noninteraction);
            assert_eq!(idle.rule_id, IDLE_RULE);
            assert_eq!(idle.raw_evidence["operation"], Value::Null);
            assert!(idle.fingerprint.is_none());
            let draft = observe(&replay("opencode-2.4.5-composer-259-tmux-member-draft-120"));
            assert_eq!(draft.kind, ObservationKind::ComposerText, "typed draft");
            assert!(draft.verified_noninteraction);
            let mut away = replay(clear);
            let (row, _) = away.cursor.expect("tmux records the cursor position");
            away.cursor = Some((row, 0));
            let away = observe(&away);
            assert_ne!(
                away.kind,
                ObservationKind::ComposerEmpty,
                "cursor before the prefix end"
            );
            assert!(!away.verified_noninteraction);
            let working = observe(&replay(PERMISSION_FIXTURE));
            assert!(!working.verified_noninteraction);
            assert_ne!(working.kind, ObservationKind::ComposerEmpty);
        }

        #[test]
        fn bundled_opencode_detects_nothing_from_form_or_dialog_text_outside_a_live_region() {
            let form = fixture_lines(PERMISSION_FIXTURE);
            let dialog = fixture_lines(DENY_3_FIXTURE);
            let cases: [(&str, LineChange); 6] = [
                ("idle screen", Box::new(|_| {})),
                (
                    "quoted heading and command in the transcript",
                    Box::new(|lines: &mut Vec<String>| {
                        lines[5] = HEADING.into();
                        lines[6] =
                            "  $ /tmp/cafleet-194/opencode-cells-001/permission-probe allow".into();
                    }),
                ),
                (
                    "quoted form without its control line",
                    Box::new(move |lines: &mut Vec<String>| {
                        lines[..11].clone_from_slice(&form[10..21]);
                    }),
                ),
                (
                    "quoted control line without its heading",
                    Box::new(|lines: &mut Vec<String>| lines[5] = CHOICE_ROW.into()),
                ),
                (
                    "heading and control line too far apart",
                    Box::new(|lines: &mut Vec<String>| {
                        lines[0] = HEADING.into();
                        lines[34] = CHOICE_ROW.into();
                    }),
                ),
                (
                    "quoted reject dialog without its control line",
                    Box::new(move |lines: &mut Vec<String>| {
                        lines[5] = dialog[10].clone();
                        lines[7] = dialog[12].clone();
                    }),
                ),
            ];
            for (case, change) in cases {
                let observation = observe(&replay_changed(IDLE_FIXTURE, change, None));
                assert!(
                    !matches!(
                        observation.kind,
                        ObservationKind::Interaction(_) | ObservationKind::PermissionContinuation
                    ),
                    "{case} must not open a request"
                );
                assert_ne!(observation.rule_id, PERMISSION_RULE, "{case}");
                assert_ne!(observation.rule_id, REASON_RULE, "{case}");
            }
        }
    }
    mod bundled_compare {
        use crate::coding_agent::detector::{
            ComposerContext, ComposerPhase, ComposerSource, ExpectedComposer,
        };
        use crate::coding_agent::terminal::tests::*;

        /// `screen` cut to its first `rows` rows and replayed cursor-free, as a pane whose
        /// bottom edge closes the composer.
        fn cut(screen: &Value, rows: usize) -> ScreenSnapshot {
            let mut cut = screen.clone();
            cut["rows"] = json!(rows);
            cut["lines"] = json!(screen["lines"].as_array().unwrap()[..rows]);
            cut["cursor_row"] = Value::Null;
            cut["cursor_col"] = Value::Null;
            let limit = u64::try_from(rows).unwrap();
            for key in ["masked_rows", "cell_backgrounds", "cell_styles"] {
                if let Some(items) = screen.get(key) {
                    cut[key] = json!(
                        items
                            .as_array()
                            .unwrap()
                            .iter()
                            .filter(|item| item["row"].as_u64().unwrap() < limit)
                            .collect::<Vec<_>>()
                    );
                }
            }
            replay_captured_value(&cut)
        }

        /// `literal` with the scalar at `offset` replaced by another.
        fn contradicting(literal: &str, offset: usize) -> String {
            literal
                .chars()
                .enumerate()
                .map(|(index, scalar)| match (index == offset, scalar) {
                    (true, 'Z') => 'Y',
                    (true, _) => 'Z',
                    (false, scalar) => scalar,
                })
                .collect()
        }

        #[test]
        fn every_bundled_pre_submit_literal_cut_by_the_screen_bottom_is_incomplete() {
            let mut checked_cuts = 0;
            for &(backend, ref file) in bundled_corpus() {
                let detector = Detector::new(backend, None);
                for (id, screen) in file["screens"].as_object().unwrap() {
                    if screen.get("lines").is_none() {
                        continue;
                    }
                    for record in pre_submit_records(screen).unwrap() {
                        let literal = record.literal.as_str();
                        let prefix = std::str::from_utf8(record.operation.prefix()).unwrap();
                        let body = literal.strip_prefix(prefix).unwrap_or_else(|| {
                            panic!("{id}: pre-submit evidence carries its operation prefix")
                        });
                        let chunks = [prefix, body];
                        let original = replay_captured_value(screen);
                        let composer = detector
                            .composer_text(&original)
                            .unwrap()
                            .unwrap_or_else(|| panic!("{id}: the pre-submit composer reads"));
                        if composer.compare(&[literal]) != CompareOutcome::Complete {
                            continue;
                        }
                        if let Some(offset) = composer.first_text_offset() {
                            let outcome =
                                composer.compare(&[contradicting(literal, offset).as_str()]);
                            if composer.clipped_or_scrolled() {
                                assert_ne!(
                                    outcome,
                                    CompareOutcome::Complete,
                                    "{id}: another scalar where the text segment starts"
                                );
                            } else {
                                assert_eq!(
                                    outcome,
                                    CompareOutcome::Contradicts,
                                    "{id}: another scalar where the text segment starts"
                                );
                            }
                        }
                        let director = Some(backend.native_director_pty());
                        let sources = std::iter::once(ComposerSource::Member)
                            .chain(director.map(ComposerSource::Director));
                        for source in sources {
                            let context = ComposerContext {
                                source,
                                phase: ComposerPhase::PreSubmit,
                                operation: record.operation,
                                fit_cols: original.cols,
                                expected: Some(ExpectedComposer {
                                    chunks: &chunks,
                                    require_visible_literal: false,
                                }),
                            };
                            let inspected = detector.inspect_composer(&original, context).unwrap();
                            if inspected.comparison != CompareOutcome::Complete {
                                continue;
                            }
                            let region = inspected
                                .editor
                                .expect("complete comparison locates the editor")
                                .editable;
                            for rows in usize::from(region.top) + 1..=usize::from(region.bottom) {
                                let snapshot = cut(screen, rows);
                                let outcome = detector
                                    .inspect_composer(&snapshot, context)
                                    .unwrap()
                                    .comparison;
                                checked_cuts += 1;
                                assert!(
                                    matches!(
                                        outcome,
                                        CompareOutcome::Partial | CompareOutcome::Unreadable
                                    ),
                                    "{id} cut to {rows} rows: {outcome:?}"
                                );
                            }
                        }
                    }
                }
            }
            assert!(
                checked_cuts > 0,
                "bundled captures exercise the bottom-cut comparison"
            );
        }
    }

    mod composer_reliability {
        use super::*;

        fn selected_plan(
            operation: ComposerOperation,
            literal_framing: LiteralFraming,
            submit: &[u8],
            limit: Option<(LiteralUnit, u64)>,
        ) -> ComposerPlan {
            ComposerPlan {
                operation,
                literal_framing,
                submit: submit.to_vec(),
                plain_literal_limit: limit.map(|(unit, maximum)| PlainLiteralLimit {
                    unit,
                    max: std::num::NonZeroU64::new(maximum).unwrap(),
                }),
            }
        }

        #[test]
        fn plain_limit_diagnostics_count_the_prefix_in_the_measured_unit() {
            use ComposerOperation::{Exec, Prompt};

            for (operation, unit, literal, size, maximum, label) in [
                (
                    Prompt,
                    LiteralUnit::Bytes,
                    format!("{}é", "あ".repeat(341)),
                    1025,
                    1024,
                    "bytes",
                ),
                (
                    Exec,
                    LiteralUnit::Bytes,
                    "あ".repeat(333),
                    1001,
                    1000,
                    "bytes",
                ),
                (
                    Prompt,
                    LiteralUnit::Scalars,
                    "あ".repeat(1025),
                    1025,
                    1024,
                    "characters",
                ),
                (
                    Exec,
                    LiteralUnit::Scalars,
                    "あ".repeat(1023),
                    1025,
                    1024,
                    "characters",
                ),
            ] {
                for (framing, cause) in [
                    (
                        LiteralFraming::Plain,
                        "the codex profile has no bracketed-paste delivery",
                    ),
                    (
                        LiteralFraming::BracketedPaste,
                        "the native CLI has not enabled bracketed paste",
                    ),
                ] {
                    let case = format!("{operation:?} {framing:?} {label}");
                    let plan = selected_plan(operation, framing, b"\r", Some((unit, maximum)));
                    assert!(!plan.plain_literal_allowed(&literal), "{case}");
                    assert_eq!(
                        plan.plain_limit_refusal(&literal, "codex"),
                        format!(
                            "the input is {size} {label}, above the codex plain-input limit of {maximum} {label}, and {cause}"
                        ),
                        "{case}",
                    );
                }
            }
        }

        #[test]
        fn literal_stages_preserve_utf8_and_reserve_submit_bytes_at_the_payload_limit() {
            use ComposerOperation::{Exec, Prompt};
            use LiteralFraming::{BracketedPaste, Plain};

            let exec_key = b"0123456789abcdef0123456789abcdef".as_slice();
            let text = "  世界 '$x' `literal` \\\"quotes\\\" ␠⏎\t\r\ne\u{301} \u{a0} \u{3000} ";
            let cases = [
                (Prompt, Plain, 65535, "", "", b"\r".as_slice()),
                (Exec, Plain, 65502, "! ", "", exec_key),
                (
                    Exec,
                    BracketedPaste,
                    65490,
                    "! \x1b[200~",
                    "\x1b[201~",
                    exec_key,
                ),
            ];
            for (operation, framing, maximum, start, end, submit) in cases {
                let case = format!("{operation:?} {framing:?}");
                let plan = selected_plan(operation, BracketedPaste, submit, None);
                let literal = format!("{text}{} ", "x".repeat(maximum - text.len() - 1));
                let [bytes, key] = plan.stages(&literal, framing).unwrap();
                assert_eq!(bytes, format!("{start}{literal}{end}").as_bytes(), "{case}");
                assert_eq!(key, submit, "{case}");
                let error = plan
                    .literal_stage(&format!("{literal}x"), framing)
                    .unwrap_err();
                assert_eq!(
                    error.message(),
                    "native composer payload exceeds 65536 bytes",
                    "{case}"
                );
            }
        }

        #[test]
        fn unsupported_paste_is_checked_between_plain_and_framed_size_limits() {
            let plan = selected_plan(ComposerOperation::Exec, LiteralFraming::Plain, b"kl", None);
            for (size, reason) in [
                (65532, "native composer plan requires plain literal framing"),
                (65533, "native composer payload exceeds 65536 bytes"),
            ] {
                let error = plan
                    .stages(&"x".repeat(size), LiteralFraming::BracketedPaste)
                    .unwrap_err();
                assert_eq!(error.message(), reason, "{size} literal bytes");
            }
        }

        #[test]
        fn composer_plans_withhold_debug_serialization_and_private_bytes_from_errors() {
            assert_not_impl!(ComposerPlan: std::fmt::Debug, serde::Serialize);
            const SUBMIT: &str = "E16_PRIVATE_SUBMIT";
            const LITERAL: &str = "E16_PRIVATE_LITERAL";
            let plan = selected_plan(
                ComposerOperation::Exec,
                LiteralFraming::Plain,
                SUBMIT.as_bytes(),
                None,
            );
            let literal = format!("{LITERAL}{}", "x".repeat(65537));
            let error = plan.stages(&literal, LiteralFraming::Plain).unwrap_err();
            let diagnostic = format!("{error:?}\n{error}\n{}", error.message());
            for private in [SUBMIT, LITERAL, &crate::digest::hex(SUBMIT.as_bytes())] {
                assert!(
                    !diagnostic.contains(private),
                    "plan error exposed staged bytes"
                );
            }
        }
    }

    mod composer_text {
        use crate::coding_agent::terminal::tests::*;

        const BOX_TEXT: &str = "box-text";

        fn box_spec(wrap: TextWrap) -> ComposerTextSpec {
            let mut spec = ComposerTextSpec::native(
                BOX_TEXT,
                &Regex::new("^> ").unwrap(),
                &Regex::new("^  ").unwrap(),
                false,
                Some(&Regex::new(r"\[Pasted (?:Content )?(?P<count>[0-9]+) chars\]").unwrap()),
            );
            spec.wrap = wrap;
            spec.placeholders.push(Placeholder {
                regex: Regex::new(r"\[Pasted text #[0-9]+: (?P<count>[0-9]+) lines\]").unwrap(),
                unit: PlaceholderUnit::Lines,
            });
            spec
        }

        pub(super) fn box_screen(rows: &[&str]) -> ScreenSnapshot {
            screen_of(format!("\x1b[2J\x1b[18;1H{}\r\n-- footer", rows.join("\r\n")).as_bytes())
        }

        fn measured_text(
            rows: &[&str],
            cursor_col: Option<u16>,
            mode: ComposerMode,
        ) -> ComposerText {
            measured_text_with_margin(rows, cursor_col, mode, 2)
        }

        fn measured_text_with_margin(
            rows: &[&str],
            cursor_col: Option<u16>,
            mode: ComposerMode,
            margin_columns: u16,
        ) -> ComposerText {
            let spec = box_spec(TextWrap::Char);
            let mut geometry = CodingAgent::Codex.native_editor().geometry.clone();
            geometry.margin_columns = margin_columns;
            let mut screen = box_screen(rows);
            screen.cursor = cursor_col.map(|col| (17, col));
            spec.read_formatted_editor(
                spec.native_format(None),
                &screen,
                ScreenRegion {
                    top: 17,
                    bottom: 17 + u16::try_from(rows.len()).unwrap(),
                },
                &geometry,
                EditorTextEvidence {
                    clipped: false,
                    scrolled: false,
                    mode,
                    layout: ComposerLayout::Synthetic,
                },
            )
            .expect("the synthetic editor has measured boundaries and matching row prefixes")
        }

        #[test]
        fn measured_trailing_spaces_require_an_exact_cursor_or_independent_paint() {
            use CompareOutcome::{Complete, Contradicts, Unreadable};

            for (name, row, cursor, literal, expected) in [
                (
                    "exact cursor endpoint",
                    "> draft  ",
                    Some(9),
                    "draft  ",
                    Complete,
                ),
                (
                    "shorter cursor endpoint",
                    "> draft  ",
                    Some(8),
                    "draft  ",
                    Unreadable,
                ),
                (
                    "cursor returned home",
                    "> draft  ",
                    Some(2),
                    "draft  ",
                    Unreadable,
                ),
                (
                    "cursorless unpainted suffix",
                    "> draft  ",
                    None,
                    "draft  ",
                    Unreadable,
                ),
                (
                    "exact painted suffix",
                    "> draft\x1b[41m  \x1b[0m",
                    None,
                    "draft  ",
                    Complete,
                ),
                (
                    "shorter painted suffix",
                    "> draft\x1b[41m \x1b[0m",
                    None,
                    "draft  ",
                    Contradicts,
                ),
                (
                    "longer painted suffix despite a matching cursor",
                    "> draft\x1b[41m   \x1b[0m",
                    Some(9),
                    "draft  ",
                    Contradicts,
                ),
                (
                    "an ordinary space before reverse video on a cursorless row",
                    "> draft \x1b[7m \x1b[0m",
                    None,
                    "draft",
                    Contradicts,
                ),
                (
                    "a matching cursor before an ordinary space and reverse video",
                    "> draft \x1b[7m \x1b[0m",
                    Some(7),
                    "draft",
                    Contradicts,
                ),
                (
                    "italic trailing space on a cursorless row",
                    "> draft\x1b[3m \x1b[0m",
                    None,
                    "draft",
                    Contradicts,
                ),
                (
                    "underlined trailing space past a matching cursor",
                    "> draft\x1b[4m \x1b[0m",
                    Some(7),
                    "draft",
                    Contradicts,
                ),
                (
                    "Unicode spaces are visible content",
                    "> draft\u{a0}\u{3000}",
                    None,
                    "draft\u{a0}\u{3000}",
                    Complete,
                ),
                (
                    "a visible Unicode space differs from ASCII space",
                    "> draft\u{a0}",
                    None,
                    "draft ",
                    Contradicts,
                ),
            ] {
                let text = measured_text(&[row], cursor, ComposerMode::Chat);
                assert_eq!(
                    text.compare_operation(&[literal], ComposerOperation::Prompt, true),
                    expected,
                    "{name}"
                );
            }
        }

        #[test]
        fn reverse_video_at_the_painted_edge_counts_only_in_the_editable_span() {
            let padding = " ".repeat(72);
            let inverse_edge = format!("> draft{padding}\x1b[7m \x1b[0m");
            let padded_edge = format!("> draft{padding} ");
            for (name, row, margin, matches) in [
                ("plain padding through the last cell", &padded_edge, 2, true),
                (
                    "inverse video on the last editable cell",
                    &inverse_edge,
                    2,
                    false,
                ),
                (
                    "inverse video in a gutter outside the editable span",
                    &inverse_edge,
                    3,
                    true,
                ),
            ] {
                for cursor in [None, Some(7)] {
                    let text =
                        measured_text_with_margin(&[row], cursor, ComposerMode::Chat, margin);
                    let result =
                        text.compare_operation(&["draft"], ComposerOperation::Prompt, true);
                    if matches {
                        assert_eq!(
                            result,
                            CompareOutcome::Complete,
                            "{name}: cursor={cursor:?}"
                        );
                    } else {
                        assert!(
                            matches!(
                                result,
                                CompareOutcome::Contradicts | CompareOutcome::Unreadable
                            ),
                            "{name}: cursor={cursor:?}, {result:?}"
                        );
                    }
                }
            }
        }

        #[test]
        fn measured_paste_tokens_respect_visible_text_counts_and_chunk_boundaries() {
            use CompareOutcome::{Complete, Contradicts, Unreadable};

            type PasteCase<'a> = (
                &'a str,
                &'a str,
                &'a [&'a str],
                CompareOutcome,
                CompareOutcome,
            );
            let cases: [PasteCase<'_>; 11] = [
                (
                    "exact quoted placeholder",
                    "> quote [Pasted 42 chars] literally",
                    &["quote ", "[Pasted 42 chars]", " literally"],
                    Complete,
                    Complete,
                ),
                (
                    "whole scalar placeholder",
                    "> [Pasted 3 chars]",
                    &["日本語"],
                    Complete,
                    Unreadable,
                ),
                (
                    "mixed placeholder and visible text",
                    "> 前[Pasted 3 chars]後",
                    &["前", "日本語", "後"],
                    Complete,
                    Unreadable,
                ),
                (
                    "mixed placeholder with a changed visible suffix",
                    "> 前[Pasted 3 chars]違",
                    &["前", "日本語", "後"],
                    Contradicts,
                    Contradicts,
                ),
                (
                    "wrong scalar count",
                    "> 前[Pasted 2 chars]後",
                    &["前", "日本語", "後"],
                    Contradicts,
                    Contradicts,
                ),
                (
                    "truncated placeholder",
                    "> 前[Pasted 3 chars",
                    &["前", "日本語"],
                    Unreadable,
                    Unreadable,
                ),
                (
                    "a closed placeholder with an unknown count",
                    "> [Pasted Content ? chars]",
                    &["staged literal"],
                    Unreadable,
                    Unreadable,
                ),
                (
                    "an exact visible quote of a closed placeholder with an unknown count",
                    "> [Pasted Content ? chars]",
                    &["[Pasted Content ? chars]"],
                    Complete,
                    Complete,
                ),
                (
                    "a closed placeholder with a recognized but different numeric count",
                    "> [Pasted Content 2 chars]",
                    &["日本語"],
                    Contradicts,
                    Contradicts,
                ),
                (
                    "a lines placeholder covers a whole chunk",
                    "> 前[Pasted text #1: 2 lines]後",
                    &["前", "一\n二", "後"],
                    Complete,
                    Unreadable,
                ),
                (
                    "a lines placeholder cannot cover part of a chunk",
                    "> 前[Pasted text #1: 2 lines]後",
                    &["前一\n二後"],
                    Contradicts,
                    Contradicts,
                ),
            ];
            for (name, row, chunks, ordinary, visible_only) in cases {
                let text = measured_text(&[row], None, ComposerMode::Chat);
                for (require_visible_literal, expected) in [(false, ordinary), (true, visible_only)]
                {
                    assert_eq!(
                        text.compare_operation(
                            chunks,
                            ComposerOperation::Prompt,
                            require_visible_literal
                        ),
                        expected,
                        "{name}: require_visible_literal={require_visible_literal}"
                    );
                }
            }
        }

        #[test]
        fn measured_paste_tokens_only_consume_counts_across_proven_soft_wraps() {
            let body = "日".repeat(1200);
            let prefix = "x".repeat(67);
            let first_row = format!("> {prefix}[Pasted Con");
            let hard_split = measured_text(
                &["> [Pasted Con", "  tent 1200 chars]"],
                None,
                ComposerMode::Chat,
            );
            assert_ne!(
                hard_split.compare_operation(&[&body], ComposerOperation::Prompt, false),
                CompareOutcome::Complete,
                "the visible halves fit on one row"
            );

            let soft_wrap = measured_text(
                &[&first_row, "  tent 1200 chars]"],
                None,
                ComposerMode::Chat,
            );
            let chunks = [prefix.as_str(), body.as_str()];
            for (visible_only, expected) in [
                (false, CompareOutcome::Complete),
                (true, CompareOutcome::Unreadable),
            ] {
                assert_eq!(
                    soft_wrap.compare_operation(&chunks, ComposerOperation::Prompt, visible_only),
                    expected,
                    "the placeholder wraps at the physical margin, visible_only={visible_only}"
                );
            }
        }

        #[test]
        fn a_maximum_count_placeholder_after_visible_text_contradicts_a_short_literal() {
            let row = format!("> prefix[Pasted {} chars]", usize::MAX);
            let text = measured_text(&[&row], None, ComposerMode::Chat);
            assert_eq!(
                text.compare_operation(&["prefix", "short"], ComposerOperation::Prompt, false),
                CompareOutcome::Contradicts
            );
        }

        #[test]
        fn measured_comparison_preserves_blank_continuations_at_each_end() {
            use CompareOutcome::{Complete, Contradicts, TrailingNewline};

            let cases: [(&str, &[&str], &str, CompareOutcome); 5] = [
                (
                    "a blank after the literal",
                    &["> draft", ""],
                    "draft",
                    TrailingNewline,
                ),
                (
                    "two blanks after the literal",
                    &["> draft", "", ""],
                    "draft",
                    TrailingNewline,
                ),
                (
                    "a required trailing newline",
                    &["> draft", ""],
                    "draft\n",
                    Complete,
                ),
                ("a blank before the draft", &["> ", "  X"], "X", Contradicts),
                (
                    "a blank before a further edit",
                    &["> draft", "", "  X"],
                    "draft",
                    Contradicts,
                ),
            ];
            for (name, rows, literal, expected) in cases {
                let text = measured_text(rows, None, ComposerMode::Chat);
                assert_eq!(
                    text.compare_operation(&[literal], ComposerOperation::Prompt, true),
                    expected,
                    "{name}"
                );
            }
        }

        #[test]
        fn measured_exec_requires_shell_evidence_to_consume_its_prefix() {
            use CompareOutcome::{Complete, Contradicts};

            for (name, mode, operation, row, expected) in [
                (
                    "prompt starting with bang",
                    ComposerMode::Chat,
                    ComposerOperation::Prompt,
                    "> ! true",
                    Complete,
                ),
                (
                    "prompt loses its literal bang",
                    ComposerMode::Chat,
                    ComposerOperation::Prompt,
                    ">  true",
                    Contradicts,
                ),
                (
                    "exec loses its shell mode and bang",
                    ComposerMode::Chat,
                    ComposerOperation::Exec,
                    ">  true",
                    Contradicts,
                ),
                (
                    "exec keeps its literal prefix in chat",
                    ComposerMode::Chat,
                    ComposerOperation::Exec,
                    "> ! true",
                    Complete,
                ),
                (
                    "shell consumes the native bang",
                    ComposerMode::Shell,
                    ComposerOperation::Exec,
                    ">  true",
                    Complete,
                ),
            ] {
                let text = measured_text(&[row], None, mode);
                assert_eq!(
                    text.compare_operation(&["!", " true"], operation, true),
                    expected,
                    "{name}"
                );
            }
        }

        struct MatchCase {
            name: &'static str,
            wrap: TextWrap,
            rows: &'static [&'static str],
            chunks: &'static [&'static str],
            matches: bool,
        }

        const MATCH_CASES: &[MatchCase] = &[
            MatchCase {
                name: "one row",
                wrap: TextWrap::Char,
                rows: &["> hello"],
                chunks: &["hello"],
                matches: true,
            },
            MatchCase {
                name: "an appended key",
                wrap: TextWrap::Char,
                rows: &["> hello!"],
                chunks: &["hello"],
                matches: false,
            },
            MatchCase {
                name: "a missing tail",
                wrap: TextWrap::Char,
                rows: &["> hell"],
                chunks: &["hello"],
                matches: false,
            },
            MatchCase {
                name: "a longer literal",
                wrap: TextWrap::Char,
                rows: &["> hello"],
                chunks: &["hello!"],
                matches: false,
            },
            MatchCase {
                name: "the stripped prefix keeps an operation prefix",
                wrap: TextWrap::Char,
                rows: &["> ! true"],
                chunks: &["! true"],
                matches: true,
            },
            MatchCase {
                name: "trailing blanks are trimmed",
                wrap: TextWrap::Char,
                rows: &["> abc   "],
                chunks: &["abc"],
                matches: true,
            },
            MatchCase {
                name: "char wrap joins rows with nothing after the margin",
                wrap: TextWrap::Char,
                rows: &["> hello wor", "  ld"],
                chunks: &["hello world"],
                matches: true,
            },
            MatchCase {
                name: "char wrap adds no space at a row break",
                wrap: TextWrap::Char,
                rows: &["> hello", "  world"],
                chunks: &["hello world"],
                matches: false,
            },
            MatchCase {
                name: "a row without the continuation margin ends the text",
                wrap: TextWrap::Char,
                rows: &["> abc", "zzz"],
                chunks: &["abc"],
                matches: true,
            },
            MatchCase {
                name: "rows after the end are not composer text",
                wrap: TextWrap::Char,
                rows: &["> abc", "zzz"],
                chunks: &["abczzz"],
                matches: false,
            },
            MatchCase {
                name: "text spans written chunks",
                wrap: TextWrap::Char,
                rows: &["> hello"],
                chunks: &["hel", "lo"],
                matches: true,
            },
            MatchCase {
                name: "word wrap matches a row break as nothing",
                wrap: TextWrap::Word,
                rows: &["> hello", "  world"],
                chunks: &["helloworld"],
                matches: true,
            },
            MatchCase {
                name: "word wrap matches a row break as one space",
                wrap: TextWrap::Word,
                rows: &["> hello", "  world"],
                chunks: &["hello world"],
                matches: true,
            },
            MatchCase {
                name: "word wrap can hide multiple spaces at a row break",
                wrap: TextWrap::Word,
                rows: &["> hello", "  world"],
                chunks: &["hello  world"],
                matches: true,
            },
            MatchCase {
                name: "word wrap preserves visible spaces within a row",
                wrap: TextWrap::Word,
                rows: &["> hello world"],
                chunks: &["hello  world"],
                matches: false,
            },
            MatchCase {
                name: "a scalars placeholder consumes its count of scalars",
                wrap: TextWrap::Char,
                rows: &["> [Pasted 5 chars]a"],
                chunks: &["あいうえおa"],
                matches: true,
            },
            MatchCase {
                name: "a scalars placeholder counts scalars, not bytes",
                wrap: TextWrap::Char,
                rows: &["> [Pasted 3 chars]"],
                chunks: &["abc"],
                matches: true,
            },
            MatchCase {
                name: "a scalars placeholder with the wrong count",
                wrap: TextWrap::Char,
                rows: &["> [Pasted 5 chars]a"],
                chunks: &["あいうえa"],
                matches: false,
            },
            MatchCase {
                name: "a lines placeholder consumes one whole chunk of its line count",
                wrap: TextWrap::Char,
                rows: &["> [Pasted text #3: 2 lines]"],
                chunks: &["one\ntwo"],
                matches: true,
            },
            MatchCase {
                name: "a lines placeholder with the wrong line count",
                wrap: TextWrap::Char,
                rows: &["> [Pasted text #3: 2 lines]"],
                chunks: &["one"],
                matches: false,
            },
            MatchCase {
                name: "an unconsumed chunk after a lines placeholder",
                wrap: TextWrap::Char,
                rows: &["> [Pasted text #3: 2 lines]"],
                chunks: &["one\ntwo", "x"],
                matches: false,
            },
            MatchCase {
                name: "text after a lines placeholder reads the next chunk",
                wrap: TextWrap::Char,
                rows: &["> [Pasted text #1: 1 lines]x"],
                chunks: &["paste", "x"],
                matches: true,
            },
            MatchCase {
                name: "a lines placeholder never consumes part of a chunk",
                wrap: TextWrap::Char,
                rows: &["> [Pasted text #1: 1 lines]x"],
                chunks: &["pastex"],
                matches: false,
            },
            MatchCase {
                name: "text before a lines placeholder",
                wrap: TextWrap::Char,
                rows: &["> ab[Pasted text #1: 1 lines]"],
                chunks: &["ab", "paste"],
                matches: true,
            },
        ];

        #[test]
        fn a_whole_composer_compares_complete_or_contradicting_segment_by_segment() {
            for case in MATCH_CASES {
                let spec = box_spec(case.wrap);
                let screen = box_screen(case.rows);
                let region = ScreenRegion {
                    top: 17,
                    bottom: 17 + u16::try_from(case.rows.len()).unwrap(),
                };
                let rows = (region.top..region.bottom)
                    .map(|row| crate::coding_agent::detector::typed_row(&screen, row, &[]).unwrap())
                    .collect::<Vec<_>>();
                let composer = spec
                    .read_rows(
                        spec.native_format(None),
                        region,
                        &rows,
                        false,
                        Some(7),
                        |_| true,
                    )
                    .unwrap_or_else(|| panic!("{}: the composer text is extractable", case.name));
                let expected = if case.matches {
                    CompareOutcome::Complete
                } else {
                    CompareOutcome::Contradicts
                };
                assert_eq!(
                    composer.compare(case.chunks),
                    expected,
                    "{}: {:?} against {:?}",
                    case.name,
                    case.rows,
                    case.chunks
                );
            }
        }

        const TOP_MARKER: &str = "^─ ↑ [0-9]+ more ─$";

        struct CompareCase {
            name: &'static str,
            layout: (usize, bool, Option<&'static str>),
            clipped: bool,
            rows: &'static [&'static str],
            literal: &'static str,
            outcome: CompareOutcome,
        }

        const COMPARE_CASES: &[CompareCase] = &[
            CompareCase {
                name: "a clipped region holding the literal's first scalars",
                layout: (7, false, None),
                clipped: true,
                rows: &["> ab"],
                literal: "abc",
                outcome: CompareOutcome::Partial,
            },
            CompareCase {
                name: "a clipped region holding the whole literal",
                layout: (7, false, None),
                clipped: true,
                rows: &["> abc"],
                literal: "abc",
                outcome: CompareOutcome::Complete,
            },
            CompareCase {
                name: "a clipped region holding a later run",
                layout: (7, false, None),
                clipped: true,
                rows: &["> bc"],
                literal: "abc",
                outcome: CompareOutcome::Contradicts,
            },
            CompareCase {
                name: "a clipped region with text past the literal",
                layout: (7, false, None),
                clipped: true,
                rows: &["> abcd"],
                literal: "abc",
                outcome: CompareOutcome::Contradicts,
            },
            CompareCase {
                name: "a clipped region holding other text",
                layout: (7, false, None),
                clipped: true,
                rows: &["> xy"],
                literal: "abc",
                outcome: CompareOutcome::Contradicts,
            },
            CompareCase {
                name: "a clipped region holding wrapped first scalars",
                layout: (7, false, None),
                clipped: true,
                rows: &["> abc", "  def"],
                literal: "abcdefghi",
                outcome: CompareOutcome::Partial,
            },
            CompareCase {
                name: "an unclipped region missing the literal's tail",
                layout: (7, false, None),
                clipped: false,
                rows: &["> ab"],
                literal: "abc",
                outcome: CompareOutcome::Contradicts,
            },
            CompareCase {
                name: "a region at the window cap holding a later run",
                layout: (3, false, None),
                clipped: false,
                rows: &["> def", "  ghi", "  jkl"],
                literal: "abcdefghijklmno",
                outcome: CompareOutcome::Partial,
            },
            CompareCase {
                name: "a region at the window cap holding the first run",
                layout: (3, false, None),
                clipped: false,
                rows: &["> abc", "  def", "  ghi"],
                literal: "abcdefghijklmno",
                outcome: CompareOutcome::Partial,
            },
            CompareCase {
                name: "a region below the window cap holding a later run",
                layout: (3, false, None),
                clipped: false,
                rows: &["> def", "  ghi"],
                literal: "abcdefghijklmno",
                outcome: CompareOutcome::Contradicts,
            },
            CompareCase {
                name: "a region at the window cap with a gap in its run",
                layout: (3, false, None),
                clipped: false,
                rows: &["> def", "  xyz", "  jkl"],
                literal: "abcdefghijklmno",
                outcome: CompareOutcome::Contradicts,
            },
            CompareCase {
                name: "a region at the window cap with text past the literal",
                layout: (3, false, None),
                clipped: false,
                rows: &["> jkl", "  mno", "  pqr"],
                literal: "abcdefghijklmno",
                outcome: CompareOutcome::Contradicts,
            },
            CompareCase {
                name: "a clipped region at the window cap holding a later run",
                layout: (3, false, None),
                clipped: true,
                rows: &["> def", "  ghi", "  jkl"],
                literal: "abcdefghijklmno",
                outcome: CompareOutcome::Partial,
            },
            CompareCase {
                name: "a clipped region below the window cap holding a later run",
                layout: (3, false, None),
                clipped: true,
                rows: &["> def", "  ghi"],
                literal: "abcdefghijklmno",
                outcome: CompareOutcome::Contradicts,
            },
            CompareCase {
                name: "a top-marked region holding a later run",
                layout: (7, false, Some(TOP_MARKER)),
                clipped: false,
                rows: &["─ ↑ 1 more ─", "  def", "  ghi"],
                literal: "abcdefghi",
                outcome: CompareOutcome::Partial,
            },
            CompareCase {
                name: "a top-marked region whose visible text equals the literal",
                layout: (7, false, Some(TOP_MARKER)),
                clipped: false,
                rows: &["─ ↑ 1 more ─", "  def", "  ghi"],
                literal: "defghi",
                outcome: CompareOutcome::Partial,
            },
            CompareCase {
                name: "a top-marked region with text past the literal",
                layout: (7, false, Some(TOP_MARKER)),
                clipped: false,
                rows: &["─ ↑ 1 more ─", "  ghij"],
                literal: "abcdefghi",
                outcome: CompareOutcome::Contradicts,
            },
            CompareCase {
                name: "a marked rule at its window cap without the marker is not scrolled",
                layout: (3, false, Some(TOP_MARKER)),
                clipped: false,
                rows: &["> def", "  ghi", "  jkl"],
                literal: "abcdefghijklmno",
                outcome: CompareOutcome::Contradicts,
            },
            CompareCase {
                name: "a clipped top-marked region holding a later run",
                layout: (7, false, Some(TOP_MARKER)),
                clipped: true,
                rows: &["─ ↑ 1 more ─", "  def"],
                literal: "abcdefghi",
                outcome: CompareOutcome::Partial,
            },
            CompareCase {
                name: "an inline marker is stripped from the first visible row",
                layout: (7, false, Some(" ↑$")),
                clipped: false,
                rows: &["  def ↑", "  ghi"],
                literal: "abcdefghi",
                outcome: CompareOutcome::Partial,
            },
            CompareCase {
                name: "an inline-marked region whose visible text equals the literal",
                layout: (7, false, Some(" ↑$")),
                clipped: false,
                rows: &["  def ↑", "  ghi"],
                literal: "defghi",
                outcome: CompareOutcome::Partial,
            },
            CompareCase {
                name: "a framed region reads below its border",
                layout: (7, true, Some(TOP_MARKER)),
                clipped: false,
                rows: &["┌──", "> abc"],
                literal: "abc",
                outcome: CompareOutcome::Complete,
            },
            CompareCase {
                name: "a marker row opening a framed region is its frame",
                layout: (7, true, Some(TOP_MARKER)),
                clipped: false,
                rows: &["─ ↑ 1 more ─", "  def", "  ghi"],
                literal: "defghi",
                outcome: CompareOutcome::Partial,
            },
            CompareCase {
                name: "a marker row in a framed region still marks it scrolled",
                layout: (7, true, Some(TOP_MARKER)),
                clipped: false,
                rows: &["─ ↑ 1 more ─", "  def", "  ghi"],
                literal: "abcdefghi",
                outcome: CompareOutcome::Partial,
            },
        ];

        #[test]
        fn a_clipped_or_scrolled_region_holding_a_contiguous_run_compares_partial() {
            for case in COMPARE_CASES {
                let (window, framed, marker) = case.layout;
                let mut spec = box_spec(TextWrap::Char);
                spec.framed = framed;
                let marker = marker.map(|pattern| Regex::new(pattern).unwrap());
                let rows = case
                    .rows
                    .iter()
                    .map(|row| (*row).to_owned())
                    .collect::<Vec<_>>();
                let composer = spec
                    .read_rows(
                        spec.native_format(marker.as_ref()),
                        ScreenRegion {
                            top: 0,
                            bottom: u16::try_from(rows.len()).unwrap(),
                        },
                        &rows,
                        case.clipped,
                        Some(window),
                        |_| true,
                    )
                    .unwrap_or_else(|| panic!("{}: extractable composer text", case.name));
                assert_eq!(
                    composer.compare(&[case.literal]),
                    case.outcome,
                    "{}",
                    case.name
                );
            }
        }
    }

    mod submission_provenance {
        use super::*;

        #[test]
        fn post_submit_measurement_rejects_a_masked_legacy_inset() {
            let backend = CodingAgent::Codex;
            let (_, file) = bundled_corpus()
                .iter()
                .find(|(name, _)| *name == backend)
                .unwrap();
            let id = file["citations"]["composer"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_str().unwrap())
                .find(|id| {
                    let screen = &file["screens"][id];
                    screen["native_version"] == "0.167.0"
                        && screen.get("cell_styles").is_none()
                        && screen["composer_evidence"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|record| {
                                record["kind"] == "post_submit" && record["operation"] == "prompt"
                            })
                })
                .expect("the corpus includes an unstyled legacy post-submit suggestion");
            let mut changed = file.clone();
            let screen = &mut changed["screens"][id];
            let inset = usize::try_from(screen["cursor_row"].as_u64().unwrap() + 1).unwrap();
            assert!(screen["lines"][inset].as_str().unwrap().trim().is_empty());
            screen["lines"][inset] = json!("");
            screen["masked_rows"].as_array_mut().unwrap().push(json!({
                "row": inset, "reason": "reviewed_privacy",
            }));
            verify_bundled_screen(screen).unwrap();
            let error = validate_provenance(&[(backend, changed)]).unwrap_err();
            assert!(
                error.message().contains(&format!(
                    "post-submit fixture codex / {id} / prompt masks a composer row"
                )),
                "{error}",
            );
        }

        #[test]
        fn post_submit_measurement_rejects_a_cited_draft() {
            let backend = CodingAgent::Claude;
            let (_, file) = bundled_corpus()
                .iter()
                .find(|(name, _)| *name == backend)
                .unwrap();
            let id =
                file["citations"]["submission/prompt"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|id| id.as_str().unwrap())
                    .find(|id| {
                        let screen = &file["screens"][id];
                        screen["expected_observation"]["observe"]["kind"] == "composer_text"
                            && screen["composer_evidence"].as_array().unwrap().iter().any(
                                |record| {
                                    record["kind"] == "unsubmitted_literal"
                                        && record["operation"] == "prompt"
                                        && record["multiplexer"] == "tmux"
                                },
                            )
                    })
                    .expect("the prompt citations contain a verified tmux draft");
            let mut changed = file.clone();
            changed["screens"][id]["composer_evidence"]
                .as_array_mut()
                .unwrap()
                .push(json!({
                    "kind": "post_submit",
                    "operation": "prompt",
                    "multiplexer": "tmux",
                }));
            let error = validate_provenance(&[(backend, changed)]).unwrap_err();
            assert!(
                error.message().contains(&format!(
                    "post-submit fixture claude / {id} / prompt requires empty editor evidence"
                )),
                "{error}",
            );
        }
    }

    mod pre_submit_fixtures {
        use super::*;

        #[test]
        fn the_matrix_rejects_swapping_a_filled_window_and_an_overflowing_literal() {
            let backend = CodingAgent::Opencode;
            let (_, file) = bundled_corpus()
                .iter()
                .find(|(name, _)| *name == backend)
                .unwrap();
            let fixture_for = |kind| {
                file["citations"]["submission/prompt"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|id| id.as_str().unwrap())
                    .find(|id| {
                        matrix_cell(id).is_some_and(|cell| {
                            cell.state == "idle"
                                && cell.kind == kind
                                && cell.multiplexer == "tmux"
                                && cell.rows == 12
                                && cell.cols == 120
                        })
                    })
                    .expect("a measured OpenCode tmux matrix cell")
            };
            let v0 = fixture_for("v0");
            let partial = fixture_for("partial");
            let mut changed = file.clone();
            changed["screens"][v0] = file["screens"][partial].clone();
            changed["screens"][partial] = file["screens"][v0].clone();
            let error = validate_geometry_matrix(&[(backend, changed)]).unwrap_err();
            assert!(
                error.message().contains(v0) || error.message().contains(partial),
                "{error}",
            );
            assert!(
                error
                    .message()
                    .contains("scenario disagrees with literal fit R="),
                "{error}"
            );
        }

        #[test]
        fn a_held_exec_record_still_has_to_render_the_recorded_literal() {
            let id = "opencode-2.2.5-composer-exec-plain-41-args-literal-tapped-v2-tmux-120-68";
            let (backend, file) = bundled_file(id);
            let mut file = file.clone();
            let screen = file["screens"][id].clone();
            file["screens"] = json!({id: screen});
            validate_pre_submit_fixtures(&[(backend, file.clone())]).unwrap();
            let records = file["screens"][id]["composer_evidence"]
                .as_array_mut()
                .unwrap();
            let record = records
                .iter_mut()
                .find(|record| record["kind"] == "unsubmitted_literal")
                .unwrap();
            let original = record["expected_literal"].as_str().unwrap();
            let changed = original.replacen("true", "noop", 1);
            assert_ne!(original, changed);
            record["expected_literal"] = json!(changed);
            let error = validate_pre_submit_fixtures(&[(backend, file)]).unwrap_err();
            assert!(
                error.to_string().contains(&format!(
                    "pre-submit fixture {id} does not render its expected_literal"
                )),
                "{error}"
            );
        }

        #[test]
        fn a_cited_geometry_matrix_screen_requires_its_matching_measurement() {
            let id = "opencode-2.3.2-composer-geometry-idle-one-tmux-12x120-1";
            let (backend, file) = bundled_file(id);
            validate_geometry_matrix(&[(backend, file.clone())]).unwrap();
            for (case, diagnostic) in [
                (
                    "missing geometry",
                    "requires a matching prompt geometry record",
                ),
                (
                    "other multiplexer",
                    "requires a matching prompt geometry record",
                ),
                (
                    "wrong dimensions",
                    "capture dimensions must match the fixture ID",
                ),
                (
                    "wrong scenario",
                    "recorded geometry and literal must support the named scenario",
                ),
            ] {
                let mut changed = file.clone();
                let screen = &mut changed["screens"][id];
                let records = screen["composer_evidence"].as_array_mut().unwrap();
                let geometry = records
                    .iter()
                    .position(|record| record["kind"] == "geometry")
                    .unwrap();
                match case {
                    "missing geometry" => {
                        records.remove(geometry);
                    }
                    "other multiplexer" => records[geometry]["multiplexer"] = json!("herdr"),
                    "wrong dimensions" => screen["cols"] = json!(119),
                    "wrong scenario" => records[geometry]["text_rows"] = json!(2),
                    _ => unreachable!(),
                }
                let error = validate_geometry_matrix(&[(backend, changed)])
                    .unwrap_err()
                    .to_string();
                assert!(
                    error.contains(id) && error.contains(diagnostic),
                    "{case}: {error}"
                );
            }
        }

        fn detector_for(backend: CodingAgent) -> Detector {
            Detector::new(backend, None)
        }

        fn composer_rows(backend: CodingAgent, screen: &Value) -> usize {
            let snapshot = replay_captured_value(screen);
            detector_for(backend)
                .composer_text(&snapshot)
                .unwrap()
                .expect("a painted pre-submit fixture has composer text")
                .row_count()
        }

        /// The cited painted pre-submit fixtures of `operation` as (rows, literal) pairs.
        fn cited_pre_submit(
            backend: CodingAgent,
            file: &Value,
            cited: &Value,
            operation: ComposerOperation,
            multiplexer: Option<crate::multiplexer::MuxBackend>,
        ) -> Vec<(usize, String)> {
            cited
                .as_array()
                .unwrap()
                .iter()
                .map(|id| &file["screens"][id.as_str().unwrap()])
                .filter(|screen| screen.get("lines").is_some())
                .flat_map(|screen| {
                    pre_submit_records(screen)
                        .unwrap()
                        .into_iter()
                        .filter(|record| {
                            record.operation == operation
                                && multiplexer.is_none_or(|mux| record.multiplexer == mux)
                        })
                        .map(|record| (composer_rows(backend, screen), record.literal))
                        .collect::<Vec<_>>()
                })
                .collect()
        }

        fn without_prefix(operation: ComposerOperation, literal: &str) -> String {
            let prefix = std::str::from_utf8(operation.prefix()).unwrap();
            literal.strip_prefix(prefix).unwrap_or(literal).to_owned()
        }

        #[test]
        fn every_operation_plan_cites_one_row_wrapped_and_maximum_length_pre_submit_fixtures() {
            for &(backend, ref file) in bundled_corpus() {
                for operation in [ComposerOperation::Prompt, ComposerOperation::Exec] {
                    let subject = format!("submission/{}", operation_name(operation));
                    let label = format!("{} / {subject}", backend.name());
                    let Some(plan) = backend.composer_plan(operation) else {
                        continue;
                    };
                    let fixtures = cited_pre_submit(
                        backend,
                        file,
                        &file["citations"][&subject],
                        operation,
                        None,
                    );
                    assert!(
                        fixtures.iter().any(|(rows, _)| *rows == 1),
                        "{label}: a one-row pre-submit fixture"
                    );
                    assert!(
                        fixtures.iter().any(|(rows, _)| *rows > 1),
                        "{label}: a wrapped pre-submit fixture"
                    );
                    let at_limit = |literal: &str| {
                        let literal = without_prefix(operation, literal);
                        if plan.plain_literal_limit.is_none() {
                            literal.chars().count() == 4000
                        } else {
                            plan.plain_literal_allowed(&literal)
                                && !plan.plain_literal_allowed(&format!("{literal}a"))
                        }
                    };
                    assert!(
                        fixtures.iter().any(|(_, literal)| at_limit(literal)),
                        "{label}: a maximum-length pre-submit fixture"
                    );
                }
            }
        }

        #[test]
        fn every_director_pty_cites_one_row_wrapped_and_limit_prompt_fixtures_per_multiplexer() {
            for &(backend, ref file) in bundled_corpus() {
                let name = backend.name();
                let delivery = backend.native_director_pty();
                for multiplexer in ["tmux", "herdr"] {
                    let mux = crate::multiplexer::MuxBackend::parse(multiplexer).unwrap();
                    let fixtures = cited_pre_submit(
                        backend,
                        file,
                        &file["citations"]["director_pty"],
                        ComposerOperation::Prompt,
                        Some(mux),
                    );
                    let label = format!("{name} Director on {multiplexer}");
                    assert!(
                        fixtures.iter().any(|(rows, _)| *rows == 1),
                        "{label}: a one-row prompt fixture"
                    );
                    assert!(
                        fixtures.iter().any(|(rows, _)| *rows > 1),
                        "{label}: a wrapped prompt fixture"
                    );
                    assert!(
                        fixtures.iter().any(|(_, literal)| {
                            delivery.plain_literal_allowed(literal)
                                && (delivery.plain_limit.is_none()
                                    || !delivery.plain_literal_allowed(&format!("{literal}a")))
                        }),
                        "{label}: a prompt fixture at plain_limit"
                    );
                }
            }
        }
    }
}
