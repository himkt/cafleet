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
    pub(super) notification_wrap_margin: Option<u16>,
}

#[derive(Debug, Clone)]
struct MeasuredEditor {
    mode: ComposerMode,
    notification: bool,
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

pub(super) struct NotificationDraft {
    pub(super) text: String,
    pub(super) complete: bool,
    pub(super) caret: Option<usize>,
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
                    let notification_wrap = evidence.notification_wrap_margin;
                    let codex_wrap = matches!(
                        evidence.layout,
                        ComposerLayout::CodexBlankInsets | ComposerLayout::CodexHorizontalRules
                    ) && format.wrap == TextWrap::Word
                        && row.first_word_width > previous.remaining
                        && (previous.payload.ends_with('-')
                            || (previous.payload.ends_with(':')
                                && (row.payload.starts_with('{')
                                    || notification_wrap.is_some()
                                        && row.payload.starts_with('[')))
                            || (notification_wrap.is_some() && previous.payload.ends_with('/')));
                    let claude_wrap = evidence.layout == ComposerLayout::ClaudeFrame
                        && painted_width == width
                        && notification_wrap.is_some_and(|margin| {
                            row.first_cell_width
                                > previous.remaining.saturating_sub(usize::from(margin))
                        });
                    breaks.insert(
                        joined.len(),
                        TextItem::RowJoin {
                            remaining: previous.remaining,
                            painted_remaining: previous.painted_remaining,
                            word_width: row.first_word_width,
                            next_cell_width: row.first_cell_width,
                            terminal_wrap: previous.terminal_wrap || codex_wrap || claude_wrap,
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
                notification: evidence.notification_wrap_margin.is_some(),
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

impl ComposerText {
    pub(super) fn notification_draft(&self) -> Option<NotificationDraft> {
        let measured = self.measured.as_ref()?;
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
        if self.clipped || self.scrolled {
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
            } else if editor.notification || hidden || unproven || editor.unreadable_placeholder {
                CompareOutcome::Unreadable
            } else {
                CompareOutcome::Contradicts
            };
        }
        if editor.notification && (editor.uncertain_suffix || editor.has_unproven_wrap) {
            return CompareOutcome::Unreadable;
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
        if editor.notification
            && (partial_at(&editor.visible, false)
                || editor
                    .collapsed
                    .as_deref()
                    .is_some_and(|segments| partial_at(segments, false)))
        {
            return CompareOutcome::Partial;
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
            || (editor.notification && trailing > 0)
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
    pub(super) minimum_version: semver::Version,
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
        minimum_version: semver::Version,
        _idle_rule: &str,
        _suggestion_rule: &str,
        _text_rule: &str,
        literal_framing: LiteralFraming,
        plain_limit: Option<PlainLiteralLimit>,
    ) -> Self {
        Self {
            composer_locator,
            minimum_version,
            #[cfg(test)]
            rule_ids: [_idle_rule, _suggestion_rule, _text_rule]
                .map(str::to_owned)
                .into(),
            literal_framing,
            plain_limit,
        }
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

    fn decode<'a, T: Deserialize<'a>>(value: &'a Value) -> Result<T> {
        T::deserialize(value).map_err(|error| invalid(error.to_string()))
    }

    fn invalid(message: impl Into<String>) -> CafleetError {
        CafleetError::Usage(format!("invalid native recording: {}", message.into()))
    }

    fn require(valid: bool, reason: &str) -> Result<()> {
        if valid { Ok(()) } else { Err(invalid(reason)) }
    }

    fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Field<Option<T>, D::Error> {
        T::deserialize(d).map(Some)
    }

    static CORPUS: LazyLock<Vec<(CodingAgent, Value)>> = LazyLock::new(|| {
        CodingAgent::all()
            .iter()
            .map(|&backend| {
                let source = match backend {
                    CodingAgent::Claude => {
                        include_str!("../../assets/conformance/screens/claude.json")
                    }
                    CodingAgent::Codex => {
                        include_str!("../../assets/conformance/screens/codex.json")
                    }
                    CodingAgent::Opencode => {
                        include_str!("../../assets/conformance/screens/opencode.json")
                    }
                };
                let file = parse_bundled_text(source)
                    .unwrap_or_else(|error| panic!("{backend:?}: {error}"));
                (backend, file)
            })
            .collect()
    });

    pub(crate) fn bundled_corpus() -> &'static [(CodingAgent, Value)] {
        &CORPUS
    }

    fn fields<'a>(
        value: &'a Value,
        required: &[&str],
        optional: &[&str],
    ) -> Result<&'a Map<String, Value>> {
        let map = value
            .as_object()
            .ok_or_else(|| invalid("object required"))?;
        require(
            required.iter().all(|k| map.contains_key(*k))
                && map
                    .keys()
                    .all(|k| required.contains(&k.as_str()) || optional.contains(&k.as_str())),
            "invalid recording fields",
        )?;
        Ok(map)
    }

    fn object<'a>(value: &'a Value, keys: &[&str]) -> Result<&'a Map<String, Value>> {
        fields(value, keys, &[])
    }

    fn array(value: &Value) -> Result<&Vec<Value>> {
        value.as_array().ok_or_else(|| invalid("array required"))
    }
    struct Strict(Value);

    impl<'de> Deserialize<'de> for Strict {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Field<Self, D::Error> {
            d.deserialize_any(StrictVisitor)
        }
    }

    struct StrictVisitor;

    impl<'de> serde::de::Visitor<'de> for StrictVisitor {
        type Value = Strict;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a JSON value")
        }
        fn visit_bool<E: serde::de::Error>(self, v: bool) -> Field<Strict, E> {
            Ok(Strict(v.into()))
        }
        fn visit_i64<E: serde::de::Error>(self, v: i64) -> Field<Strict, E> {
            Ok(Strict(v.into()))
        }
        fn visit_u64<E: serde::de::Error>(self, v: u64) -> Field<Strict, E> {
            Ok(Strict(v.into()))
        }
        fn visit_f64<E: serde::de::Error>(self, v: f64) -> Field<Strict, E> {
            Ok(Strict(v.into()))
        }
        fn visit_str<E: serde::de::Error>(self, v: &str) -> Field<Strict, E> {
            Ok(Strict(v.into()))
        }
        fn visit_unit<E: serde::de::Error>(self) -> Field<Strict, E> {
            Ok(Strict(Value::Null))
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Field<Strict, A::Error> {
            let mut items = Vec::new();
            while let Some(Strict(value)) = seq.next_element()? {
                items.push(value);
            }
            Ok(Strict(Value::Array(items)))
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Field<Strict, A::Error> {
            let mut object = Map::new();
            while let Some((key, Strict(value))) = map.next_entry::<String, Strict>()? {
                if object.contains_key(&key) {
                    return Err(serde::de::Error::custom(format!(
                        "duplicate object key {key}"
                    )));
                }
                object.insert(key, value);
            }
            Ok(Strict(Value::Object(object)))
        }
    }

    pub(crate) fn parse_bundled_text(text: &str) -> Result<Value> {
        serde_json::from_str::<Strict>(text)
            .map(|parsed| parsed.0)
            .map_err(|e| invalid(e.to_string()))
    }

    pub(in crate::coding_agent) fn verify_bundled_screen(screen: &Value) -> Result<()> {
        let m = fields(
            screen,
            &[
                "native_version",
                "rows",
                "cols",
                "alternate_screen",
                "screen_seq",
                "cursor_row",
                "cursor_col",
                "lines",
                "masked_rows",
                "expected_observation",
            ],
            &[
                "composer_evidence",
                "notification_evidence",
                "cell_backgrounds",
                "cell_styles",
                "multiplexer",
                "painted_cols",
            ],
        )?;
        decode::<NativeVersion>(&m["native_version"])?;
        decode::<u64>(&m["screen_seq"])?;
        let rows: u16 = decode(&m["rows"])?;
        let cols: u16 = decode(&m["cols"])?;
        let painted = m
            .get("painted_cols")
            .map(decode)
            .transpose()?
            .unwrap_or(cols);
        require(
            rows > 0 && (1..=cols).contains(&painted),
            "invalid dimensions",
        )?;
        let cursor = match m.get("multiplexer") {
            Some(mux) => {
                mux == "herdr"
                    && ["alternate_screen", "cursor_row", "cursor_col"]
                        .iter()
                        .all(|k| m[*k].is_null())
            }
            None => {
                m["alternate_screen"].is_boolean()
                    && decode::<u16>(&m["cursor_row"])? < rows
                    && decode::<u16>(&m["cursor_col"])? <= cols
            }
        };
        require(cursor, "invalid screen mode or cursor")?;
        let lines: Vec<&str> = decode(&m["lines"])?;
        require(lines.len() == usize::from(rows), "missing viewport rows")?;
        let mut masked = BTreeSet::new();
        for mask in array(&m["masked_rows"])? {
            let mask = object(mask, &["row", "reason"])?;
            let row: u16 = decode(&mask["row"])?;
            require(
                masked.insert(row)
                    && mask["reason"] == "reviewed_privacy"
                    && lines.get(usize::from(row)) == Some(&""),
                "invalid masked row",
            )?;
        }
        for key in ["cell_backgrounds", "cell_styles"] {
            if let Some(runs) = m.get(key) {
                verify_runs(array(runs)?, key == "cell_styles", rows, painted, &masked)?;
            }
        }
        object(&m["expected_observation"], &EXPECTED_OBSERVATION_KEYS)?;
        Ok(())
    }

    fn verify_colour(value: &Value) -> Result<()> {
        let keys: &[&str] = match value["kind"].as_str() {
            Some("indexed") => &["kind", "index"],
            Some("rgb") => &["kind", "r", "g", "b"],
            _ => return Err(invalid("expected indexed or rgb colour")),
        };
        object(value, keys)?;
        for &key in &keys[1..] {
            decode::<u8>(&value[key])?;
        }
        Ok(())
    }

    fn verify_runs(
        runs: &[Value],
        style: bool,
        rows: u16,
        cols: u16,
        masked: &BTreeSet<u16>,
    ) -> Result<()> {
        let mut spans = Vec::new();
        for run in runs {
            let row: u16 = decode(&run["row"])?;
            let start: u16 = decode(&run["start_col"])?;
            let end: u16 = decode(&run["end_col"])?;
            require(
                row < rows && !masked.contains(&row) && start < end && end <= cols,
                "invalid cell run bounds",
            )?;
            if style {
                fields(
                    run,
                    &["row", "start_col", "end_col", "faint", "foreground"],
                    &["bold", "inverse"],
                )?;
                let mut painted: bool = decode(&run["faint"])?;
                for key in ["bold", "inverse"] {
                    if let Some(value) = run.get(key) {
                        painted |= decode::<bool>(value)?;
                    }
                }
                if run["foreground"].is_null() {
                    require(painted, "default style run")?;
                } else {
                    verify_colour(&run["foreground"])?;
                }
            } else {
                object(run, &["row", "start_col", "end_col", "bg"])?;
                verify_colour(&run["bg"])?;
            }
            spans.push((row, start, end));
        }
        spans.sort_unstable();
        require(
            spans
                .windows(2)
                .all(|pair| pair[0].0 != pair[1].0 || pair[0].2 <= pair[1].1),
            "overlapping cell runs",
        )
    }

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

    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum EvidenceMultiplexer {
        Tmux,
        Herdr,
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
        role: String,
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

    const MULTIPLEXERS: [EvidenceMultiplexer; 2] =
        [EvidenceMultiplexer::Tmux, EvidenceMultiplexer::Herdr];

    #[derive(Default)]
    struct NotificationBoundary {
        geometry: Option<(u16, u16)>,
        single: bool,
        hold: bool,
        series: Option<(String, usize)>,
        parts: BTreeMap<usize, String>,
    }

    impl NotificationBoundary {
        fn record(
            &mut self,
            record: &NotificationEvidence,
            boundary: usize,
            allowed: bool,
            id: &str,
        ) -> Result<String> {
            let parsed = NOTIFICATION_ENVELOPE
                .captures(&record.literal)
                .ok_or_else(|| invalid(id))?;
            let (envelope, tag, body) = (&parsed[1], &parsed[2], &parsed[3]);
            let size = record.literal.chars().count();
            match record.kind {
                NotificationKind::Single => {
                    require(
                        !self.single && tag == "body" && allowed && size == boundary,
                        id,
                    )?;
                    self.single = true;
                }
                NotificationKind::Hold => {
                    require(!self.hold && tag == "body" && size == boundary + 1, id)?;
                    self.hold = true;
                }
                NotificationKind::Part => {
                    require(tag == "part" && allowed && size <= boundary, id)?;
                    let suffix = NOTIFICATION_PART
                        .captures(body)
                        .ok_or_else(|| invalid(id))?;
                    let index: usize = suffix[2].parse().map_err(|_| invalid(id))?;
                    let total: usize = suffix[3].parse().map_err(|_| invalid(id))?;
                    require(total >= 2 && index <= total, id)?;
                    let series = (envelope.to_owned(), total);
                    require(
                        self.series.get_or_insert_with(|| series.clone()) == &series,
                        id,
                    )?;
                    require(self.parts.insert(index, suffix[1].to_owned()).is_none(), id)?;
                }
            }
            let first = body.chars().next().expect("nonempty body");
            Ok(format!("{envelope} | part: {first} [1/2]"))
        }

        fn validate(&self, boundary: usize, label: &str) -> Result<()> {
            require(self.single, label)?;
            let Some((envelope, total)) = &self.series else {
                return require(self.hold, label);
            };
            require(!self.hold && self.parts.len() == *total, label)?;
            let mut single = format!("{envelope} | body: ");
            for payload in self.parts.values() {
                single.push_str(payload);
            }
            require(single.chars().count() == boundary + 1, label)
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

    fn screens(file: &Value) -> Result<&Map<String, Value>> {
        file["screens"]
            .as_object()
            .ok_or_else(|| invalid("screens object required"))
    }

    fn citations<'a>(file: &'a Value, subject: &str) -> Result<Vec<&'a str>> {
        decode(&file["citations"][subject])
    }

    pub(crate) fn validate_notification_fixtures(files: &[(CodingAgent, Value)]) -> Result<()> {
        for (backend, file) in files {
            let prompt = backend.composer_plan(ComposerOperation::Prompt);
            let director = backend.native_director_pty();
            let mut cited = BTreeSet::new();
            for (role, source, frame, limit) in [
                (
                    "member",
                    ComposerSource::Member,
                    prompt.literal_framing,
                    prompt.plain_literal_limit,
                ),
                (
                    "director",
                    ComposerSource::Director(director),
                    director.literal_framing,
                    director.plain_limit,
                ),
            ] {
                let boundary = match (frame, limit) {
                    (LiteralFraming::Plain, Some(limit)) => usize::try_from(limit.max.get())
                        .unwrap()
                        .min(NOTIFICATION_SCALARS),
                    _ => NOTIFICATION_SCALARS,
                };
                let mut groups = BTreeMap::<_, NotificationBoundary>::new();
                for id in citations(file, &format!("notification/{role}"))? {
                    let screen = &file["screens"][id];
                    let record: NotificationEvidence = decode(&screen["notification_evidence"])?;
                    require(record.role == role && cited.insert(id), id)?;
                    if let Some(mux) = screen.get("multiplexer") {
                        require(
                            mux == "herdr" && record.multiplexer == EvidenceMultiplexer::Herdr,
                            id,
                        )?;
                    }
                    let allowed = frame != LiteralFraming::Plain
                        || match source {
                            ComposerSource::Member => prompt.plain_literal_allowed(&record.literal),
                            ComposerSource::Director(_) => {
                                director.plain_literal_allowed(&record.literal)
                            }
                        };
                    let group = groups.entry(record.multiplexer).or_default();
                    let minimum = group.record(&record, boundary, allowed, id)?;
                    let geometry = replay_notification(
                        *backend, screen, source, &record, frame, &minimum, id,
                    )?;
                    require(*group.geometry.get_or_insert(geometry) == geometry, id)?;
                }
                for mux in MULTIPLEXERS {
                    let label = format!("{backend:?} {role:?} {mux:?} notification boundary");
                    groups
                        .get(&mux)
                        .ok_or_else(|| invalid(&label))?
                        .validate(boundary, &label)?;
                }
            }
            for (id, screen) in screens(file)? {
                require(
                    screen.get("notification_evidence").is_none() || cited.contains(id.as_str()),
                    id,
                )?;
            }
        }
        Ok(())
    }

    /// The observation eligibility a `geometry_hold` screen classifies with.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
    enum HoldEligibility {
        #[serde(rename = "hold:geometry")]
        HoldGeometry,
        #[serde(rename = "composer_empty")]
        ComposerEmpty,
    }

    #[derive(Deserialize)]
    #[serde(untagged, deny_unknown_fields)]
    enum ExpectedLiteral {
        Text(String),
        Repeated {
            repeat: String,
            count: std::num::NonZeroUsize,
            prefix: String,
        },
    }

    impl ExpectedLiteral {
        fn text(&self) -> Result<String> {
            match self {
                Self::Text(text) => Ok(text.clone()),
                Self::Repeated {
                    repeat,
                    count,
                    prefix,
                } => {
                    require(!repeat.trim().is_empty(), "blank repeat unit")?;
                    Ok(format!("{prefix}{}", repeat.repeat(count.get())))
                }
            }
        }
    }

    #[derive(Deserialize)]
    struct Record {
        operation: ComposerOperation,
        multiplexer: EvidenceMultiplexer,
        #[serde(flatten)]
        evidence: ComposerEvidence,
    }

    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
    enum ComposerEvidence {
        Framing {
            literal_framing: LiteralFraming,
        },
        PlainLimit {
            #[serde(deserialize_with = "Option::deserialize")]
            plain_literal_limit: Option<PlainLiteralLimit>,
        },
        PostSubmit {},
        UnsubmittedLiteral {
            expected_literal: ExpectedLiteral,
        },
        Geometry(Measurement),
        GeometryHold {
            expected_eligibility: HoldEligibility,
        },
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Measurement {
        text_columns: usize,
        visible_text_rows: usize,
        text_rows: usize,
        #[serde(default, deserialize_with = "present")]
        typed_literal: Option<ExpectedLiteral>,
        #[serde(default, deserialize_with = "present")]
        rule_id: Option<String>,
    }

    #[derive(Default)]
    struct Claims {
        framing: Option<LiteralFraming>,
        limit: Option<Option<PlainLiteralLimit>>,
        post_submit: bool,
        literal: Option<String>,
        geometry: Option<Measurement>,
        hold: Option<HoldEligibility>,
    }

    type Measurements = BTreeMap<(ComposerOperation, EvidenceMultiplexer), Claims>;

    fn measurements(screen: &Value) -> Result<Measurements> {
        use ComposerEvidence::*;
        let mut claims = Measurements::new();
        let Some(value) = screen.get("composer_evidence") else {
            return Ok(claims);
        };
        for record in decode::<Vec<Record>>(value)? {
            let entry = claims
                .entry((record.operation, record.multiplexer))
                .or_default();
            let duplicate = match record.evidence {
                Framing { literal_framing } => entry.framing.replace(literal_framing).is_some(),
                PlainLimit {
                    plain_literal_limit,
                } => entry.limit.replace(plain_literal_limit).is_some(),
                PostSubmit {} => std::mem::replace(&mut entry.post_submit, true),
                UnsubmittedLiteral { expected_literal } => {
                    entry.literal.replace(expected_literal.text()?).is_some()
                }
                Geometry(measured) => entry.geometry.replace(measured).is_some(),
                GeometryHold {
                    expected_eligibility,
                } => entry.hold.replace(expected_eligibility).is_some(),
            };
            require(!duplicate, "duplicate operation/multiplexer/evidence kind")?;
        }
        require(!claims.is_empty(), "empty composer evidence")?;
        if claims.values().any(|c| c.hold.is_some()) {
            require(
                claims
                    .values()
                    .all(|c| c.geometry.is_none() && c.literal.is_none()),
                "conflicting geometry_hold evidence",
            )?;
        }
        Ok(claims)
    }

    /// One pre-submit record of a screen: its operation, multiplexer and written literal.
    pub(crate) struct PreSubmitRecord {
        pub(crate) operation: ComposerOperation,
        pub(crate) multiplexer: crate::multiplexer::MuxBackend,
        pub(crate) literal: String,
    }

    pub(crate) fn pre_submit_records(screen: &Value) -> Result<Vec<PreSubmitRecord>> {
        Ok(measurements(screen)?
            .into_iter()
            .filter_map(|((operation, mux), claims)| {
                claims.literal.map(|literal| PreSubmitRecord {
                    operation,
                    multiplexer: match mux {
                        EvidenceMultiplexer::Tmux => crate::multiplexer::MuxBackend::Tmux,
                        EvidenceMultiplexer::Herdr => crate::multiplexer::MuxBackend::Herdr,
                    },
                    literal,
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
    #[derive(Default)]
    struct Samples {
        one: bool,
        wrapped: bool,
        maximum: bool,
        paste: bool,
        framed: bool,
        submitted: bool,
        limited: bool,
        retained: bool,
    }

    impl Samples {
        fn record(
            &mut self,
            rows: usize,
            literal: &str,
            limit: Option<PlainLiteralLimit>,
            allowed: impl Fn(&str) -> bool,
        ) {
            self.one |= rows == 1;
            self.wrapped |= rows > 1;
            self.maximum |= allowed(literal)
                && if limit.is_some() {
                    !allowed(&format!("{literal}a"))
                } else {
                    literal.chars().count() == 4000
                };
            self.paste |= !allowed(literal);
        }

        fn complete(&self) -> bool {
            self.one && self.wrapped && self.maximum
        }
    }

    pub(crate) fn validate_provenance(files: &[(CodingAgent, Value)]) -> Result<()> {
        use ComposerOperation::{Exec, Prompt};
        for &(backend, ref file) in files {
            let detector = Detector::new(backend, None);
            let director = backend.native_director_pty();
            let director_ids = citations(file, "director_pty")?;
            let mut index = BTreeMap::new();
            for (id, screen) in screens(file)? {
                let claims =
                    measurements(screen).map_err(|error| invalid(format!("{id}: {error}")))?;
                for (&(operation, _), evidence) in &claims {
                    if evidence.post_submit {
                        validate_post_submit(
                            backend,
                            &detector,
                            id,
                            screen,
                            operation,
                            director_ids.contains(&id.as_str()),
                        )?;
                    }
                }
                index.insert(id.as_str(), claims);
            }
            let rows = |id: &str| {
                let snapshot = replay_captured_value(&file["screens"][id]);
                detector
                    .composer_text(&snapshot)?
                    .map(|text| text.row_count())
                    .ok_or_else(|| invalid(id))
            };
            for operation in [Prompt, Exec] {
                let plan = backend.composer_plan(operation);
                let subject = format!("submission/{}", operation_name(operation));
                let mut member = Samples::default();
                let mut groups = BTreeMap::<_, Samples>::new();
                for id in citations(file, &subject)? {
                    let mut found = false;
                    for (&(op, mux), claim) in &index[id] {
                        if op != operation {
                            continue;
                        }
                        found = true;
                        let evidence = groups.entry(mux).or_default();
                        if let Some(frame) = claim.framing {
                            require(frame == plan.literal_framing, id)?;
                            evidence.framed = true;
                        }
                        if let Some(limit) = claim.limit {
                            require(limit == plan.plain_literal_limit, id)?;
                            evidence.limited = true;
                        }
                        evidence.submitted |= claim.post_submit;
                        if let Some(literal) = &claim.literal {
                            evidence.retained = true;
                            let prefix = std::str::from_utf8(op.prefix()).unwrap();
                            let body = literal.strip_prefix(prefix).ok_or_else(|| invalid(id))?;
                            member.record(rows(id)?, body, plan.plain_literal_limit, |text| {
                                plan.plain_literal_allowed(text)
                            });
                        }
                    }
                    require(found, id)?;
                }
                let label = format!("{backend:?} {subject} measurement");
                require(
                    member.complete()
                        && (plan.literal_framing == LiteralFraming::Plain || member.paste),
                    &label,
                )?;
                for mux in MULTIPLEXERS {
                    let group = groups.get(&mux).ok_or_else(|| invalid(&label))?;
                    require(
                        group.framed && group.limited && group.submitted && group.retained,
                        &label,
                    )?;
                }
            }
            for mux in MULTIPLEXERS {
                let mut samples = Samples::default();
                for &id in &director_ids {
                    let Some(claim) = index[id].get(&(Prompt, mux)) else {
                        continue;
                    };
                    if let Some(frame) = claim.framing {
                        require(frame == director.literal_framing, id)?;
                        samples.framed = true;
                    }
                    samples.submitted |= claim.post_submit;
                    if let Some(literal) = &claim.literal {
                        samples.record(rows(id)?, literal, director.plain_limit, |text| {
                            director.plain_literal_allowed(text)
                        });
                    }
                }
                require(
                    samples.complete()
                        && (director.literal_framing == LiteralFraming::Plain
                            || (samples.framed && samples.submitted)),
                    &format!("{backend:?} Director {mux:?} measurement"),
                )?;
            }
        }
        Ok(())
    }

    fn sources(
        backend: CodingAgent,
        snapshot: &ScreenSnapshot,
        operation: ComposerOperation,
        cited: bool,
    ) -> impl Iterator<Item = ComposerSource<'static>> {
        let member = snapshot.cursor.is_some().then_some(ComposerSource::Member);
        let director = (member.is_none() || (cited && operation == ComposerOperation::Prompt))
            .then(|| ComposerSource::Director(backend.native_director_pty()));
        member.into_iter().chain(director)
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
        let label = format!("post-submit fixture {id} / {operation:?}");
        for source in sources(backend, &snapshot, operation, cited_by_director) {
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
            let director = citations(file, "director_pty")?;
            for (id, screen) in screens(file)? {
                for record in pre_submit_records(screen)? {
                    let snapshot = replay_captured_value(screen);
                    let cited = director.contains(&id.as_str());
                    for source in sources(backend, &snapshot, record.operation, cited) {
                        let inspected =
                            pre_submit_inspection(&detector, &snapshot, source, &record)?;
                        if let Some(editor) = &inspected.editor {
                            verify_unmasked_composer(
                                &format!("pre-submit fixture {id}"),
                                screen,
                                editor.editable,
                            )?;
                        }
                        let framing = backend.composer_plan(record.operation).literal_framing();
                        let fits = inspected
                            .live_composer()
                            .is_none_or(|live| live.fits(&record.literal, framing, Headroom::Zero));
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
                                &format!("pre-submit fixture {id} / {:?}", record.multiplexer),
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

    const SHORTEST_MESSAGE_FORM: &str =
        "[cafleet #1 from #1] resume your work if something was running | body: x";

    impl Measurement {
        fn fit(
            &self,
            backend: CodingAgent,
            operation: ComposerOperation,
            literal: &str,
            cols: u16,
        ) -> Result<usize> {
            let framing = backend.composer_plan(operation).literal_framing();
            backend
                .native_editor()
                .geometry
                .fit_rows(literal, cols, framing)
                .ok_or_else(|| invalid("missing text columns"))
        }

        fn verify(
            &self,
            backend: CodingAgent,
            snapshot: &ScreenSnapshot,
            operation: ComposerOperation,
            claims: &Measurements,
            id: &str,
        ) -> Result<()> {
            let detector = Detector::new(backend, None);
            let editor = backend.native_editor();
            let geometry = &editor.geometry;
            let visible = geometry.visible_text_rows(snapshot.rows, Headroom::Zero);
            require(
                geometry.text_columns(snapshot.cols) == Some(self.text_columns)
                    && self.visible_text_rows == visible,
                id,
            )?;
            let has_literal = claims.values().any(|c| c.literal.is_some());
            let unreadable = claims.values().any(|c| {
                c.geometry
                    .as_ref()
                    .is_some_and(|g| g.typed_literal.is_some())
            });
            if unreadable {
                let typed = self.typed_literal.as_ref().ok_or_else(|| invalid(id))?;
                let rule = self.rule_id.as_ref().ok_or_else(|| invalid(id))?;
                require(
                    !has_literal
                        && rule == editor.text_rule
                        && detector.composer_text(snapshot)?.is_none(),
                    id,
                )?;
                let prefix = std::str::from_utf8(operation.prefix()).unwrap();
                let literal = format!("{prefix}{}", typed.text()?);
                let needed = self.fit(backend, operation, &literal, snapshot.cols)?;
                return require(needed > visible && self.text_rows == visible, id);
            }
            let live = detector
                .composer_geometry(snapshot)?
                .ok_or_else(|| invalid(id))?;
            require(self.rule_id.is_none() && live.geometry == *geometry, id)?;
            if !has_literal {
                return Ok(());
            }
            let text = detector
                .composer_text(snapshot)?
                .ok_or_else(|| invalid(id))?;
            require(
                text.rule_id() == editor.text_rule && text.row_count() == self.text_rows,
                id,
            )?;
            Ok(())
        }
    }

    pub(crate) fn validate_geometry_fixtures(files: &[(CodingAgent, Value)]) -> Result<()> {
        for &(backend, ref file) in files {
            let detector = Detector::new(backend, None);
            let geometry = &backend.native_editor().geometry;
            for (id, screen) in screens(file)? {
                let claims = measurements(screen)?;
                let snapshot = replay_captured_value(screen);
                if claims
                    .values()
                    .any(|c| c.hold == Some(HoldEligibility::HoldGeometry))
                {
                    let (rows, cols) = backend.composer_minimum();
                    require(snapshot.rows < rows || snapshot.cols < cols, id)?;
                    continue;
                }
                let inspected = detector.inspect_composer(
                    &snapshot,
                    ComposerContext {
                        source: if snapshot.cursor.is_none() {
                            ComposerSource::Director(backend.native_director_pty())
                        } else {
                            ComposerSource::Member
                        },
                        phase: ComposerPhase::Admission,
                        operation: ComposerOperation::Prompt,
                        fit_cols: snapshot.cols,
                        expected: None,
                    },
                )?;
                let empty = inspected.observation.kind == ObservationKind::ComposerEmpty;
                let live = inspected.live_composer();
                require(!empty || live.is_some(), id)?;
                for (&(operation, _), claim) in &claims {
                    if claim.hold == Some(HoldEligibility::ComposerEmpty) {
                        let framing = backend
                            .composer_plan(ComposerOperation::Prompt)
                            .literal_framing();
                        require(
                            empty
                                && !live.is_some_and(|g| {
                                    g.fits_visible(SHORTEST_MESSAGE_FORM, framing, Headroom::Zero)
                                }),
                            id,
                        )?;
                    }
                    let Some(measured) = &claim.geometry else {
                        continue;
                    };
                    measured.verify(backend, &snapshot, operation, &claims, id)?;
                    let Some(literal) = &claim.literal else {
                        continue;
                    };
                    let fitted = measured.fit(backend, operation, literal, snapshot.cols)?;
                    let visible = measured.visible_text_rows;
                    let shown = measured.text_rows;
                    if fitted <= visible {
                        let slack = if geometry.fit_wrap == TextWrap::Word {
                            usize::from(geometry.wrap_slack_rows)
                        } else {
                            0
                        };
                        require((fitted.saturating_sub(slack)..=fitted).contains(&shown), id)?;
                    } else if shown < visible {
                        let text = detector
                            .composer_text(&snapshot)?
                            .ok_or_else(|| invalid(id))?;
                        require(text.region().bottom == snapshot.rows, id)?;
                    }
                }
            }
        }
        Ok(())
    }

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
    ) -> Result<()> {
        use ComposerOperation::Prompt;
        require(
            matches!(cell.state.as_str(), "idle" | "working")
                && screen["rows"] == cell.rows
                && screen["cols"] == cell.cols,
            id,
        )?;
        let mux = match cell.multiplexer.as_str() {
            "tmux" => EvidenceMultiplexer::Tmux,
            "herdr" => EvidenceMultiplexer::Herdr,
            _ => return Err(invalid(id)),
        };
        require(
            screen
                .get("multiplexer")
                .is_none_or(|m| m == cell.multiplexer.as_str()),
            id,
        )?;
        let records = measurements(screen)?;
        let claim = records.get(&(Prompt, mux)).ok_or_else(|| invalid(id))?;
        if cell.kind == "hold" {
            return require(claim.hold.is_some(), id);
        }
        let measured = claim.geometry.as_ref().ok_or_else(|| invalid(id))?;
        let shown = measured.text_rows;
        if cell.kind == "empty" {
            let snapshot = replay_captured_value(screen);
            let empty = !backend.native_empty_matches(&snapshot)?.is_empty()
                || Detector::new(backend, None)
                    .composer_text(&snapshot)?
                    .is_none_or(|text| text.compare(&[""]) == CompareOutcome::Complete);
            return require(
                empty && shown == 1 && claim.literal.is_none() && measured.typed_literal.is_none(),
                id,
            );
        }
        let typed = measured
            .typed_literal
            .as_ref()
            .map(ExpectedLiteral::text)
            .transpose()?;
        let literal = claim
            .literal
            .as_ref()
            .or(typed.as_ref())
            .ok_or_else(|| invalid(id))?;
        let needed = measured.fit(backend, Prompt, literal, cell.cols)?;
        let visible = backend
            .native_editor()
            .geometry
            .visible_text_rows(cell.rows, Headroom::Zero);
        let extra = backend == CodingAgent::Opencode
            && screen["native_version"] == "2.3.2"
            && matches!(
                (mux, cell.rows, cell.cols),
                (EvidenceMultiplexer::Tmux, 4 | 5, 40) | (EvidenceMultiplexer::Herdr, 3 | 4, 39)
            );
        let boundary = visible + usize::from(extra);
        let filled = shown >= visible && (!extra || shown == boundary);
        let valid = match cell.kind.as_str() {
            "one" => shown == 1 && needed == 1 && claim.literal.is_some(),
            "v0" => filled && shown > 1 && needed == boundary && claim.literal.is_some(),
            "partial" => filled && needed > boundary,
            _ => claim.literal.is_some(),
        };
        require(
            valid,
            &format!("{id}: R={needed}, V0={visible}, shown={shown}"),
        )
    }

    pub(crate) fn validate_geometry_matrix(files: &[(CodingAgent, Value)]) -> Result<()> {
        for &(backend, ref file) in files {
            let mut cells = Vec::new();
            let mut composers = BTreeSet::from([String::new()]);
            for id in citations(file, "submission/prompt")? {
                if let Some(cell) = matrix_cell(id) {
                    validate_matrix_measurement(id, &cell, &file["screens"][id], backend)?;
                    composers.insert(cell.composer.clone());
                    cells.push(cell);
                }
            }
            let minimum = backend.composer_minimum();
            for composer in composers {
                for mux in ["tmux", "herdr"] {
                    let label = format!(
                        "composer geometry for {} requires measured fixtures on {mux}",
                        backend.name()
                    );
                    let axis = cells
                        .iter()
                        .filter(|c| c.composer == composer && c.multiplexer == mux);
                    let mut sizes = BTreeSet::from([(9, 80), (9, 120), (12, 80), (12, 120)]);
                    if mux == "tmux" {
                        sizes.extend([minimum, (5, 40), (2, 10)]);
                    } else {
                        let smallest = axis
                            .clone()
                            .filter(|c| c.rows < 9)
                            .min_by_key(|c| u32::from(c.rows) * u32::from(c.cols))
                            .ok_or_else(|| invalid(&label))?;
                        sizes.insert((smallest.rows, smallest.cols));
                    }
                    for (rows, cols) in sizes {
                        for state in ["idle", "working"] {
                            let kinds: BTreeSet<_> = axis
                                .clone()
                                .filter(|c| c.state == state && c.fills(rows, cols))
                                .map(|c| c.kind.as_str())
                                .collect();
                            if kinds.contains("hold") {
                                continue;
                            }
                            let visible = backend
                                .native_editor()
                                .geometry
                                .visible_text_rows(rows, Headroom::Zero);
                            require(
                                ["empty", "one", "partial"]
                                    .iter()
                                    .all(|k| kinds.contains(k))
                                    && (visible <= 1 || kinds.contains("v0")),
                                &format!("{label}: {composer} {state} {rows}x{cols}"),
                            )?;
                        }
                    }
                }
            }
        }
        Ok(())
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
    use crate::coding_agent::detector::ObservationKind;
    use crate::coding_agent::detector::test_support::{replay_as_captured, screen_of};
    use serde_json::json;

    const WRAPPED: &str = "codex-0.177.3-exec-approval-wrapped-resized-tmux-90";

    #[test]
    fn malformed_permission_controls_admit_no_live_answer() {
        let ask = "claude-2.1.337-bash-user-ask-rule-tmux-130";
        let cases = [
            (ask, 38, " /permissions to let auto mode decide"),
            (
                ask,
                43,
                "   3. Yes, and don’t ask again for: /usr/bin/touch *",
            ),
            (
                "claude-2.1.337-bash-exact-command-herdr-split-57",
                31,
                "      CF275_ALLOW.rejected",
            ),
            (
                "claude-2.1.337-read-accept-edits-tmux-130",
                41,
                "   2. Yes, and switch to accept edits",
            ),
            (WRAPPED, 36, "  $ echo other"),
        ];
        for (id, row, replacement) in cases {
            let (backend, _) = bundled_file(id);
            let detector = Detector::new(backend, None);
            let screen = replay_as_captured(id, |lines| lines[row] = replacement.into(), None);
            let observed = detector.observe(&screen).unwrap();
            let plans = detector.answer_plans(&observed.rule_id);
            assert!(
                detector
                    .match_answers(&screen, &observed, &plans)
                    .unwrap()
                    .is_empty(),
                "{id} row {row}"
            );
        }
    }

    #[test]
    fn a_changed_final_operation_row_changes_the_bound_request() {
        let detector = Detector::new(CodingAgent::Codex, None);
        let original = replay_as_captured(WRAPPED, |_| {}, None);
        let changed = replay_as_captured(
            WRAPPED,
            |rows| {
                for row in [36, 42] {
                    rows[row] = rows[row].replace(".executed", ".rejected");
                }
            },
            None,
        );
        let before = detector.observe(&original).unwrap();
        let after = detector.observe(&changed).unwrap();
        assert_eq!(after.rule_id, "codex-exec-approval");
        assert_eq!(before.rule_id, after.rule_id);
        assert!(before.fingerprint.unwrap() != after.fingerprint.unwrap());
        assert_eq!(
            after.raw_evidence["operation"],
            before.raw_evidence["operation"]
                .as_str()
                .unwrap()
                .replace(".executed", ".rejected")
        );
        let plans = detector.answer_plans(&before.rule_id);
        assert!(!plans.is_empty());
        for plan in plans {
            let first = detector.match_answer(&original, &plan).unwrap().unwrap();
            let second = detector.match_answer(&changed, &plan).unwrap().unwrap();
            assert!(
                !first.same_request(&second),
                "{:?}",
                plan.capability().key()
            );
        }
    }

    #[test]
    fn permission_decisions_bind_only_the_requested_single_use_choice() {
        for &backend in CodingAgent::all() {
            for plan in backend.conformance_answer_plans() {
                let Some(decision) = plan.capability().key().decision() else {
                    continue;
                };
                let choice = match decision {
                    PermissionDecision::Allow => "allow-once",
                    PermissionDecision::Deny => "deny-once",
                };
                let id = plan.capability().answer_rule_id();
                assert_eq!(plan.choice_scope(), ChoiceScope::SingleRequest, "{id}");
                assert_eq!(plan.choice_id(), choice, "{id}");
            }
        }
    }

    #[test]
    fn claude_nudges_offer_only_safe_persistent_choices() {
        let detector = Detector::new(CodingAgent::Claude, None);
        for (rule, expected) in [
            ("claude-auto-default-nudge", &["decline"][..]),
            ("claude-auto-startup", &["dont-show-again", "not-now"]),
            ("claude-auto-env-setup-wizard", &[]),
            ("claude-question-pending-notice", &[]),
        ] {
            let plans = detector.answer_plans(rule);
            let mut choices = Vec::new();
            for plan in &plans {
                let choice = plan.choice_id();
                assert_eq!(plan.capability().key().choice(), Some(choice), "{rule}");
                assert_eq!(plan.choice_scope(), ChoiceScope::Persistent, "{rule}");
                choices.push(choice);
            }
            choices.sort_unstable();
            assert_eq!(choices, expected, "{rule}");
        }
    }

    #[test]
    fn edited_opencode_reasons_revoke_continuation() {
        let detector = Detector::new(CodingAgent::Opencode, None);
        for id in [
            "opencode-2.1.4-narrow-deny-pre-stage-3-057-1",
            "opencode-2.1.4-compact-deny-pre-stage-3-055-1",
        ] {
            let screen = replay_as_captured(
                id,
                |lines| {
                    let hint = "Tell OpenCode what to do differently";
                    let row = lines
                        .iter_mut()
                        .rev()
                        .find(|line| line.contains(hint))
                        .unwrap();
                    *row = row.replace(hint, "run it in the sandbox instead       ");
                },
                None,
            );
            let observed = detector.observe(&screen).unwrap();
            assert_ne!(
                observed.kind,
                ObservationKind::PermissionContinuation,
                "{id}"
            );
        }
    }

    #[test]
    fn director_delivery_uses_semver_precedence_and_the_frontends_minimum() {
        use CodingAgent::{Claude, Codex, Opencode};
        use DirectorComposerLocator::{ClaudeFrame, CodexEditor, OpencodeMini};
        use LiteralFraming::{BracketedPaste, Plain};

        for (backend, minimum, later, locator, framing, limit) in [
            (Claude, "2.1.337", "2.1.348", ClaudeFrame, Plain, Some(456)),
            (
                Codex,
                "0.177.3",
                "0.177.10",
                CodexEditor,
                BracketedPaste,
                None,
            ),
            (Opencode, "2.4.5", "2.5.0", OpencodeMini, Plain, Some(380)),
        ] {
            for version in [minimum, later] {
                let pty = backend.director_pty(version).unwrap();
                assert_eq!(pty.composer_locator(), locator, "{version}");
                assert_eq!(pty.literal_framing(), framing, "{version}");
                let max = limit.unwrap_or(4000);
                let allowed = |n| pty.plain_literal_allowed(&"é".repeat(n));
                assert!(allowed(max), "{version}");
                assert_eq!(allowed(max + 1), limit.is_none(), "{version}");
            }
            assert!(backend.director_pty(&format!("{minimum}-rc.1")).is_none());
            assert!(
                backend
                    .director_pty(&format!("{minimum}+build.1"))
                    .is_some()
            );
        }
        for version in ["0.176.99", "0.177.2", "0.178", "invalid"] {
            assert!(Codex.director_pty(version).is_none(), "{version}");
        }
        assert!(Codex.director_pty("1.0.0-beta.1").is_some());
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
                let plan = backend.composer_plan(operation);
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

    #[test]
    fn plain_limit_refusals_count_the_exec_prefix_in_the_declared_unit() {
        for (unit, framing, label, size, reason) in [
            (
                LiteralUnit::Bytes,
                LiteralFraming::Plain,
                "bytes",
                8,
                "the codex profile has no bracketed-paste delivery",
            ),
            (
                LiteralUnit::Scalars,
                LiteralFraming::BracketedPaste,
                "characters",
                4,
                "the native CLI has not enabled bracketed paste",
            ),
        ] {
            let plan = ComposerPlan {
                operation: ComposerOperation::Exec,
                literal_framing: framing,
                submit: vec![13],
                plain_literal_limit: Some(PlainLiteralLimit {
                    unit,
                    max: 3_u64.try_into().unwrap(),
                }),
            };
            assert!(!plan.plain_literal_allowed("日本"), "{label}");
            assert_eq!(
                plan.plain_limit_refusal("日本", "codex"),
                format!(
                    "the input is {size} {label}, above the codex plain-input limit of 3 {label}, and {reason}"
                ),
                "{label}"
            );
        }
    }

    #[test]
    fn framed_payload_reserves_submit_bytes_and_keeps_private_data_out_of_errors() {
        assert_not_impl!(ComposerPlan: std::fmt::Debug, serde::Serialize);
        let submit = "private-key";
        let mut plan = ComposerPlan {
            operation: ComposerOperation::Exec,
            literal_framing: LiteralFraming::BracketedPaste,
            submit: submit.as_bytes().to_vec(),
            plain_literal_limit: None,
        };
        let private = " private 日本語\t\r\n";
        let literal = format!(
            "{private}{}",
            "x".repeat(65536 - 14 - submit.len() - private.len())
        );
        let paste = LiteralFraming::BracketedPaste;
        let [bytes, key] = plan.stages(&literal, paste).unwrap();
        assert_eq!(bytes, format!("! \x1b[200~{literal}\x1b[201~").as_bytes());
        assert_eq!(key, submit.as_bytes());
        let error = plan.stages(&format!("{literal}x"), paste).unwrap_err();
        assert_eq!(
            error.message(),
            "native composer payload exceeds 65536 bytes"
        );
        let diagnostic = format!("{error:?} {error}");
        for secret in [submit, "日本語", &crate::digest::hex(submit.as_bytes())] {
            assert!(!diagnostic.contains(secret));
        }
        plan.literal_framing = LiteralFraming::Plain;
        assert_eq!(
            plan.stages(&literal, paste).unwrap_err().message(),
            "native composer plan requires plain literal framing"
        );
    }

    mod composer_text {
        use super::*;
        use CompareOutcome::{Complete, Contradicts, Partial, TrailingNewline, Unreadable};
        use ComposerMode::{Chat, Shell};
        use ComposerOperation::{Exec, Prompt};

        fn measured_text(rows: &[&str], cursor: Option<u16>, mode: ComposerMode) -> ComposerText {
            measured_window(rows, cursor, mode, false, false)
        }

        fn measured_window(
            rows: &[&str],
            cursor: Option<u16>,
            mode: ComposerMode,
            clipped: bool,
            scrolled: bool,
        ) -> ComposerText {
            let mut spec = ComposerTextSpec::native(
                "box-text",
                &Regex::new("^> ").unwrap(),
                &Regex::new("^  ").unwrap(),
                false,
                Some(&Regex::new(r"\[Pasted (?:Content )?(?P<count>[0-9]+) chars\]").unwrap()),
            );
            spec.wrap = TextWrap::Char;
            spec.placeholders.push(Placeholder {
                regex: Regex::new(r"\[Pasted text #[0-9]+: (?P<count>[0-9]+) lines\]").unwrap(),
                unit: PlaceholderUnit::Lines,
            });
            let mut geometry = CodingAgent::Codex.native_editor().geometry.clone();
            geometry.margin_columns = 2;
            let mut screen = screen_of(
                format!("\x1b[2J\x1b[18;1H{}\r\n-- footer", rows.join("\r\n")).as_bytes(),
            );
            screen.cursor = cursor.map(|col| (17, col));
            spec.read_formatted_editor(
                spec.native_format(None),
                &screen,
                ScreenRegion {
                    top: 17,
                    bottom: 17 + u16::try_from(rows.len()).unwrap(),
                },
                &geometry,
                EditorTextEvidence {
                    clipped,
                    scrolled,
                    mode,
                    layout: ComposerLayout::Synthetic,
                    notification_wrap_margin: None,
                },
            )
            .expect("the synthetic editor has measured boundaries and matching row prefixes")
        }

        #[test]
        fn trailing_spaces_require_cursor_or_paint_evidence() {
            for (row, cursor, expected) in [
                ("> draft  ", Some(9), Complete),
                ("> draft  ", Some(8), Unreadable),
                ("> draft\x1b[41m  \x1b[0m", None, Complete),
                ("> draft\x1b[41m   \x1b[0m", Some(9), Contradicts),
            ] {
                let text = measured_text(&[row], cursor, Chat);
                assert_eq!(
                    text.compare_operation(&["draft  "], Prompt, true),
                    expected,
                    "{row:?} {cursor:?}"
                );
            }
        }

        #[test]
        fn paste_tokens_preserve_visible_text_and_whole_chunk_boundaries() {
            let scalar = measured_text(&["> A[Pasted 3 chars]B"], None, Chat);
            let body = ["A", "日本語", "B"];
            assert_eq!(scalar.compare_operation(&body, Prompt, false), Complete);
            assert_eq!(scalar.compare_operation(&body, Prompt, true), Unreadable);
            assert_eq!(
                scalar.compare_operation(&["A[Pasted 3 chars]B"], Prompt, true),
                Complete
            );
            assert_eq!(
                scalar.compare_operation(&["A日本語C"], Prompt, false),
                Contradicts
            );
            let lines = measured_text(&["> A[Pasted text #1: 2 lines]B"], None, Chat);
            assert_eq!(
                lines.compare_operation(&["A", "一\n二", "B"], Prompt, false),
                Complete
            );
            assert_eq!(
                lines.compare_operation(&["A一\n二B"], Prompt, false),
                Contradicts
            );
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
        fn trailing_blank_rows_distinguish_a_newline_from_a_match() {
            let text = measured_text(&["> draft", ""], None, Chat);
            assert_eq!(
                text.compare_operation(&["draft"], Prompt, true),
                TrailingNewline
            );
            assert_eq!(text.compare_operation(&["draft\n"], Prompt, true), Complete);
            let leading = measured_text(&["> ", "  X"], None, Chat);
            assert_eq!(leading.compare_operation(&["X"], Prompt, true), Contradicts);
        }

        #[test]
        fn only_shell_exec_consumes_the_mode_prefix() {
            let chunks = ["!", " true"];
            for (mode, operation, expected) in [
                (Chat, Prompt, Contradicts),
                (Chat, Exec, Contradicts),
                (Shell, Exec, Complete),
                (Shell, Prompt, Unreadable),
            ] {
                let text = measured_text(&[">  true"], None, mode);
                assert_eq!(
                    text.compare_operation(&chunks, operation, true),
                    expected,
                    "{mode:?} {operation:?}"
                );
            }
        }

        #[test]
        fn clipped_and_scrolled_windows_require_a_contiguous_run() {
            for (row, literal, scrolled, expected) in [
                ("> draft", "draft", false, Partial),
                ("> aft", "draft", false, Contradicts),
                ("> aft", "draft", true, Partial),
                ("> dft", "draft", true, Contradicts),
            ] {
                let text = measured_window(&[row], None, Chat, !scrolled, scrolled);
                assert_eq!(
                    text.compare_operation(&[literal], Prompt, true),
                    expected,
                    "{row} scrolled={scrolled}"
                );
            }
        }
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
}
