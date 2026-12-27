use crate::broker::runtime::InteractionClass;
use crate::coding_agent::AnswerPlan;
use crate::coding_agent::CodingAgent;
use crate::coding_agent::codex::codex_visible_rows_cap;
use crate::coding_agent::geometry::ComposerGeometry;
use crate::coding_agent::geometry::Headroom;
use crate::coding_agent::geometry::LiveComposer;
use crate::coding_agent::native_match::{
    Bounds, FocusStyle as NativeFocusStyle, NativeMatch, ScreenLines,
};
use crate::coding_agent::terminal::CompareOutcome;
use crate::coding_agent::terminal::ComposerMode;
use crate::coding_agent::terminal::ComposerOperation;
use crate::coding_agent::terminal::ComposerText;
use crate::coding_agent::terminal::ComposerTextSpec;
use crate::coding_agent::terminal::CursorRule;
use crate::coding_agent::terminal::DirectorComposerLocator;
use crate::coding_agent::terminal::DirectorPty;
use crate::coding_agent::terminal::EditorTextEvidence;
use crate::coding_agent::terminal::LiteralFraming;
use crate::coding_agent::terminal::NotificationDraft;
use crate::coding_agent::terminal::PlainLiteralLimit;
use crate::coding_agent::terminal::ScreenSelector;
use crate::coding_agent::terminal::SuggestionStyle;
#[cfg(test)]
use crate::coding_agent::test_support::BehaviorOverride;
use crate::error::CafleetError;
use crate::error::Result;
use crate::runtime::ScreenSnapshot;
use cafleet_terminal::screen::{Cell, Color};
#[cfg(test)]
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(try_from = "String")]
pub(crate) enum ObservationKind {
    Interaction(InteractionClass),
    PermissionContinuation,
    ComposerEmpty,
    /// A composer holding typed text, which `composer.text` reads back.
    ComposerText,
    Unknown,
}

impl TryFrom<String> for ObservationKind {
    type Error = CafleetError;
    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl ObservationKind {
    fn parse(value: &str) -> Result<Self> {
        if let Ok(class) = InteractionClass::try_from(value) {
            return Ok(Self::Interaction(class));
        }
        Ok(match value {
            "permission_continuation" => Self::PermissionContinuation,
            "composer_empty" => Self::ComposerEmpty,
            "composer_text" => Self::ComposerText,
            "unknown" => Self::Unknown,
            _ => return Err(CafleetError::Usage("invalid terminal observation".into())),
        })
    }
    fn name(self) -> &'static str {
        match self {
            Self::Interaction(class) => class.as_str(),
            Self::PermissionContinuation => "permission_continuation",
            Self::ComposerEmpty => "composer_empty",
            Self::ComposerText => "composer_text",
            Self::Unknown => "unknown",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MatchEvidence {
    Complete,
    Conflicting,
    Absent,
}
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SemanticFingerprint {
    parts: Vec<SemanticPart>,
}
type SemanticPart = (&'static str, Option<String>, Vec<String>);
/// The full-width rows `top..bottom` a rule's region matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScreenRegion {
    pub(crate) top: u16,
    pub(crate) bottom: u16,
}

#[derive(Clone, Copy)]
pub(crate) enum ComposerSource<'a> {
    Member,
    Director(&'a DirectorPty),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ComposerPhase {
    Admission,
    PreSubmit,
    Verify,
}

#[derive(Clone, Copy)]
pub(crate) struct ExpectedComposer<'a> {
    pub(crate) chunks: &'a [&'a str],
    pub(crate) require_visible_literal: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct ComposerContext<'a> {
    pub(crate) source: ComposerSource<'a>,
    pub(crate) phase: ComposerPhase,
    pub(crate) operation: ComposerOperation,
    pub(crate) fit_cols: u16,
    pub(crate) expected: Option<ExpectedComposer<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ComposerOccupancy {
    Empty,
    Suggestion,
    Draft,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ComposerGuard {
    Clear,
    Interaction,
    Menu,
    Mode,
    Queue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ComposerLayout {
    ClaudeFrame,
    CodexBlankInsets,
    CodexHorizontalRules,
    OpencodeMini,
    #[cfg(test)]
    Synthetic,
}

impl ComposerLayout {
    fn is_synthetic(self) -> bool {
        match self {
            #[cfg(test)]
            Self::Synthetic => true,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ComposerReason {
    UnsupportedLayout,
    AmbiguousLayout,
    UnprovenEmpty,
}

pub(crate) struct InspectedEditor {
    pub(crate) editable: ScreenRegion,
    pub(crate) layout: ComposerLayout,
    pub(crate) rule_id: String,
    pub(crate) mode: ComposerMode,
    pub(crate) clipped: bool,
    pub(crate) scrolled: bool,
    pub(crate) live: Option<LiveComposer>,
    require_visible_literal: bool,
}

pub(crate) struct ComposerInspection {
    pub(crate) observation: ScreenObservation,
    pub(crate) editor: Option<InspectedEditor>,
    pub(crate) occupancy: ComposerOccupancy,
    pub(crate) guard: ComposerGuard,
    pub(crate) comparison: CompareOutcome,
    reason: Option<ComposerReason>,
    cursor_known: bool,
    structural_bare_clear: bool,
    notification: Option<NotificationText>,
    notification_comparison: Option<ComposerText>,
    notification_rows_cap: Option<usize>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct NotificationText {
    pub(crate) text: String,
    pub(crate) complete: bool,
    pub(crate) caret: Option<usize>,
    pub(crate) admission: bool,
    extent: Option<NotificationExtent>,
}

#[derive(Clone, PartialEq, Eq)]
struct NotificationExtent {
    editable: ScreenRegion,
    layout: ComposerLayout,
    painted_cols: u16,
    clipped: bool,
    scrolled: bool,
}

impl NotificationText {
    #[cfg(test)]
    pub(crate) fn for_test(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            complete: true,
            caret: Some(text.len()),
            admission: true,
            extent: None,
        }
    }
}

impl ComposerInspection {
    pub(crate) fn notification(&self) -> Option<&NotificationText> {
        self.notification.as_ref()
    }

    pub(crate) fn compare_notification(&self, literal: &str) -> CompareOutcome {
        self.notification_comparison
            .as_ref()
            .map_or(CompareOutcome::Unreadable, |text| {
                text.compare_operation(&[literal], ComposerOperation::Prompt, false)
            })
    }

    pub(crate) fn insertion<'a>(
        &self,
        literal: &'a str,
        framing: LiteralFraming,
    ) -> Option<&'a str> {
        self.notification()
            .filter(|editor| editor.admission && editor.complete && editor.text.is_empty())?;
        let live = self.live_composer()?;
        live.fits_visible_insertion(
            literal,
            literal,
            framing,
            Headroom::Zero,
            self.notification_rows_cap,
        )
        .then_some(literal)
    }

    pub(crate) fn live_composer(&self) -> Option<&LiveComposer> {
        let editor = self.editor.as_ref()?;
        if editor.clipped || editor.scrolled {
            return None;
        }
        editor.live.as_ref()
    }

    pub(crate) fn structural_bare_clear(&self) -> bool {
        self.structural_bare_clear
    }

    pub(crate) fn layout_name(&self) -> &'static str {
        match self.editor.as_ref().map(|editor| editor.layout) {
            Some(ComposerLayout::ClaudeFrame) => "claude_frame",
            Some(ComposerLayout::CodexBlankInsets) => "codex_blank_insets",
            Some(ComposerLayout::CodexHorizontalRules) => "codex_horizontal_rules",
            Some(ComposerLayout::OpencodeMini) => "opencode_mini",
            #[cfg(test)]
            Some(ComposerLayout::Synthetic) => "synthetic",
            None => "unknown",
        }
    }

    pub(crate) fn after_name(&self) -> &'static str {
        match self.comparison {
            CompareOutcome::Complete => "literal_complete",
            CompareOutcome::TrailingNewline => "literal_with_trailing_newline",
            CompareOutcome::Partial => "partial",
            CompareOutcome::Contradicts => "contradicts",
            CompareOutcome::Unreadable => match (self.occupancy, self.reason) {
                (ComposerOccupancy::Empty, _) => "empty",
                (ComposerOccupancy::Suggestion, _) => "suggestion",
                (ComposerOccupancy::Draft, _) => "draft",
                (_, Some(ComposerReason::UnsupportedLayout)) => "unsupported_layout",
                (_, Some(ComposerReason::AmbiguousLayout)) => "ambiguous_layout",
                _ if self.guard != ComposerGuard::Clear => "interaction",
                _ => "unknown",
            },
        }
    }

    pub(crate) fn cursor_name(&self) -> &'static str {
        if self.cursor_known {
            "known"
        } else {
            "unknown"
        }
    }

    pub(crate) fn require_visible_literal(&self) -> bool {
        self.editor
            .as_ref()
            .is_some_and(|editor| editor.require_visible_literal)
    }
}

#[cfg(test)]
pub(crate) struct DirectorComposerObservation {
    pub(crate) kind: ObservationKind,
    pub(crate) region: Option<ScreenRegion>,
    pub(crate) live: Option<LiveComposer>,
    pub(crate) comparison: Option<CompareOutcome>,
}

#[derive(Clone)]
pub(crate) struct ScreenObservation {
    pub(crate) kind: ObservationKind,
    pub(crate) rule_id: String,
    pub(crate) match_evidence: MatchEvidence,
    pub(crate) matched_region: Option<ScreenRegion>,
    backend: CodingAgent,
    native_version: Option<String>,
    #[cfg(test)]
    pub(crate) raw_evidence: Value,
    pub(crate) fingerprint: Option<SemanticFingerprint>,
    pub(crate) verified_noninteraction: bool,
    pub(crate) output_seq: u64,
    pub(crate) continues_rule_id: Option<String>,
}
impl ScreenObservation {
    pub(crate) fn evidence(&self) -> Result<serde_json::Value> {
        crate::broker::runtime::screen_evidence(
            self.backend.name(),
            self.native_version.as_deref(),
            &self.rule_id,
            self.output_seq,
        )
    }
}

pub(crate) struct Detector {
    backend: CodingAgent,
    version: Option<String>,
    #[cfg(test)]
    behavior: Option<BehaviorOverride>,
}
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AnswerMatch {
    plan: AnswerPlan,
    semantic: SemanticFingerprint,
    choices: Vec<String>,
    choice_label: String,
    focus: String,
    focus_capture: String,
    focused_choice: Option<String>,
    output_seq: u64,
}
impl AnswerMatch {
    pub(crate) fn focused_choice_id(&self) -> Option<&str> {
        self.focused_choice.as_deref()
    }
    /// The focus matcher's capture without the resolved focus, so it stays equal while only the
    /// styling-only focus moves and changes when the choice row's layout does.
    pub(crate) fn focus_capture(&self) -> &str {
        &self.focus_capture
    }
    pub(crate) fn plan(&self) -> &AnswerPlan {
        &self.plan
    }
    pub(crate) fn semantic(&self) -> &SemanticFingerprint {
        &self.semantic
    }
    pub(crate) fn choices(&self) -> &[String] {
        &self.choices
    }
    /// The extracted label of the choice the plan selects.
    pub(crate) fn choice_label(&self) -> &str {
        &self.choice_label
    }
    pub(crate) fn focus(&self) -> &str {
        &self.focus
    }
    pub(crate) fn output_seq(&self) -> u64 {
        self.output_seq
    }
    pub(crate) fn same_request(&self, other: &Self) -> bool {
        self.plan == other.plan
            && self.semantic == other.semantic
            && self.choices == other.choices
            && self.focus == other.focus
    }
}
pub(super) struct LogicalLine {
    pub(super) text: String,
    start: u16,
    end: u16,
    pub(super) boundaries: Vec<(u16, u16)>,
}
pub(crate) struct RowCell<'a> {
    pub(crate) col: u16,
    pub(crate) text: &'a str,
    pub(crate) width: u16,
}
/// The rendered cells of `row` among its first `width` columns, through the last cell that has
/// contents or continues a wide character; an empty cell renders as a space and a wide
/// continuation renders nothing.
pub(crate) fn row_cells(screen: &ScreenSnapshot, row: u16, width: u16) -> Result<Vec<RowCell<'_>>> {
    let end = (0..width)
        .rev()
        .find(|&col| {
            screen
                .view()
                .cell(row, col)
                .is_some_and(|c| c.has_contents() || c.is_wide_continuation())
        })
        .map_or(0, |col| col + 1);
    let mut cells = Vec::new();
    for col in 0..end {
        let cell = screen
            .view()
            .cell(row, col)
            .ok_or_else(|| CafleetError::App("screen cell geometry mismatch".into()))?;
        if cell.is_wide_continuation() {
            continue;
        }
        let text = if cell.has_contents() {
            cell.contents()
        } else {
            " "
        };
        let width = if cell.is_wide() { 2 } else { 1 };
        cells.push(RowCell { col, text, width });
    }
    Ok(cells)
}
/// `clips` maps a panel row to its separator column; such a row keeps only the cells left of
/// the separator and always ends its logical line.
pub(super) fn clipped_logical_lines(
    screen: &ScreenSnapshot,
    clips: &BTreeMap<u16, u16>,
) -> Result<Vec<LogicalLine>> {
    let mut lines = Vec::new();
    let mut current: Option<LogicalLine> = None;
    for row in screen.covered_rows.clone() {
        let width = clips.get(&row).copied().unwrap_or(screen.cols);
        let line = current.get_or_insert_with(|| LogicalLine {
            text: String::new(),
            start: row,
            end: row,
            boundaries: vec![(row, 0)],
        });
        line.end = row;
        for RowCell { col, text, width } in row_cells(screen, row, width)? {
            *line
                .boundaries
                .last_mut()
                .expect("line has initial boundary") = (row, col);
            line.text.push_str(text);
            for _ in 0..text.len() {
                line.boundaries.push((row, col));
            }
            *line.boundaries.last_mut().expect("cell end boundary") = (row, col + width);
        }
        if clips.contains_key(&row)
            || !screen.view().row_wrapped(row)
            || row + 1 == screen.covered_rows.end
        {
            lines.push(current.take().expect("current logical line"));
        }
    }
    Ok(lines)
}
/// The separator column of every panel row, when every panel row shares one column.
pub(super) fn panel_clips(screen: &ScreenSnapshot, separator: char) -> BTreeMap<u16, u16> {
    let mut glyph = [0; 4];
    let glyph = &*separator.encode_utf8(&mut glyph);
    let mut clips = BTreeMap::new();
    for row in screen.covered_rows.clone() {
        let column = (40..screen.cols.saturating_sub(1)).find(|&col| {
            let cell = |col| screen.view().cell(row, col);
            match (cell(col - 1), cell(col), cell(col + 1)) {
                (Some(before), Some(at), Some(after)) => {
                    at.contents() == glyph
                        && at.bgcolor() != before.bgcolor()
                        && at.bgcolor() == after.bgcolor()
                }
                _ => false,
            }
        });
        if let Some(column) = column {
            clips.insert(row, column);
        }
    }
    let mut columns = clips.values();
    match columns.next() {
        Some(first) if columns.all(|column| column == first) => clips,
        _ => BTreeMap::new(),
    }
}
/// The unclipped logical lines and, per declared separator glyph, the clipped ones.
pub(super) type Candidate = (usize, usize, ScreenRegion);

pub(crate) struct NativeEditor {
    pub(super) locator: DirectorComposerLocator,
    pub(super) minimum_version: semver::Version,
    pub(super) literal_framing: LiteralFraming,
    pub(super) plain_limit: Option<PlainLiteralLimit>,
    pub(super) empty: EmptyComposer,
    pub(super) text_rule: &'static str,
    pub(super) bounds: Bounds<'static>,
    pub(super) chat_footer: Option<(u16, &'static regex::Regex)>,
    pub(super) suggestion: SuggestionStyle,
    pub(super) spec: ComposerTextSpec,
    pub(super) scroll_marker: Option<&'static regex::Regex>,
    pub(super) geometry: ComposerGeometry,
}

pub(super) struct EmptyComposer {
    pub(super) idle_rule: &'static str,
    pub(super) suggestion_rule: &'static str,
    pub(super) prompt: &'static regex::Regex,
    pub(super) idle: &'static regex::Regex,
    pub(super) idle_cursor: CursorRule,
}

impl NativeEditor {
    pub(super) fn empty_matches(&self, screen: &ScreenSnapshot) -> Result<Vec<NativeMatch>> {
        let lines = ScreenLines::new(screen, None)?;
        let editor = &self.empty;
        let (max_rows, end) = self.chat_footer.unwrap_or((1, editor.prompt));
        let match_composer = |rule, pattern, cursor, style| {
            lines.composer(
                Bounds {
                    screen: self.bounds.screen,
                    start: editor.prompt,
                    end,
                    max_rows,
                    cursor,
                },
                style,
                false,
                |region| {
                    region.line(pattern)?;
                    let mut found =
                        NativeMatch::new(rule, 50, ObservationKind::ComposerEmpty, region);
                    found.composer_bottom = Some(found.region.bottom);
                    Some(found)
                },
            )
        };
        Ok([
            match_composer(editor.idle_rule, editor.idle, editor.idle_cursor, None),
            match_composer(
                editor.suggestion_rule,
                editor.prompt,
                CursorRule::AfterPrompt,
                Some(self.suggestion),
            ),
        ]
        .into_iter()
        .flatten()
        .collect())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct DirectorEditor {
    pub(super) editable: ScreenRegion,
    pub(super) clipped: bool,
    pub(super) layout: ComposerLayout,
    pub(super) mode: ComposerMode,
}

pub(super) fn prompt_mode(cell: Cell<'_>) -> ComposerMode {
    if cell.contents() == "!" {
        ComposerMode::Shell
    } else {
        ComposerMode::Chat
    }
}

pub(super) struct DirectorRows<'a> {
    pub(super) screen: &'a ScreenSnapshot,
    text: Vec<String>,
}

impl<'a> DirectorRows<'a> {
    fn new(screen: &'a ScreenSnapshot) -> Result<Self> {
        let text = screen
            .covered_rows
            .clone()
            .map(|row| {
                Ok(painted_row(screen, row, &[])?
                    .trim_end_matches(' ')
                    .to_owned())
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self { screen, text })
    }

    pub(super) fn at(&self, row: u16) -> &str {
        &self.text[usize::from(row - self.screen.covered_rows.start)]
    }

    pub(super) fn range(&self) -> std::ops::Range<u16> {
        self.screen.covered_rows.clone()
    }

    pub(super) fn whole(&self) -> bool {
        self.range() == (0..self.screen.rows)
    }

    pub(super) fn cell(&self, row: u16, col: u16) -> Cell<'_> {
        self.screen
            .view()
            .cell(row, col)
            .expect("Director frame coordinates are inside the replay")
    }

    pub(super) fn cell_at_text(&self, row: u16, needle: &str) -> Option<Cell<'_>> {
        let (before, _) = self.at(row).split_once(needle)?;
        let column = unicode_width::UnicodeWidthStr::width(before);
        self.screen.view().cell(row, u16::try_from(column).ok()?)
    }

    pub(super) fn text_cells(
        &self,
        row: u16,
        before: &str,
        text: &str,
    ) -> impl Iterator<Item = Cell<'_>> {
        let start = before.len();
        let end = start + text.len();
        assert!(
            end <= self.at(row).len(),
            "style range fits the painted row"
        );
        (0..self.screen.cols)
            .map(move |col| self.cell(row, col))
            .filter(|cell| !cell.is_wide_continuation())
            .scan(0, move |offset, cell| {
                let at = *offset;
                *offset += cell.contents().len().max(1);
                (at < end).then_some((at, cell))
            })
            .filter_map(move |(at, cell)| (at >= start).then_some(cell))
    }

    pub(super) fn has_foreground(&self, row: u16, before: &str, text: &str, color: Color) -> bool {
        self.text_cells(row, before, text)
            .all(|cell| cell.fgcolor() == color)
    }

    fn cursor_inside(&self, editable: ScreenRegion) -> bool {
        self.screen.cursor.is_none_or(|(row, col)| {
            (editable.top..editable.bottom).contains(&row) && (2..=self.screen.cols).contains(&col)
        })
    }

    #[cfg(test)]
    fn synthetic_editors(&self, max_rows: u16) -> Vec<DirectorEditor> {
        if !self.whole() {
            return Vec::new();
        }
        let (state_line, prefix, footer) = ("Synthetic state", "Synthetic input: ", "State end");
        self.range()
            .filter_map(|top| {
                let first = self.at(top);
                let state = first == state_line;
                if !state && first != prefix.trim_end() && !first.starts_with(prefix) {
                    return None;
                }
                let end = self.range().end.min(top.saturating_add(max_rows));
                let (bottom, clipped) = match (top + 1..end)
                    .find(|&row| !self.edit_continuation(row))
                {
                    Some(bottom) if self.at(bottom) == footer && (!state || bottom == top + 1) => {
                        (bottom, false)
                    }
                    None if !state && end == self.range().end => (end, true),
                    _ => return None,
                };
                Some(DirectorEditor {
                    editable: ScreenRegion { top, bottom },
                    clipped,
                    layout: ComposerLayout::Synthetic,
                    mode: ComposerMode::Chat,
                })
            })
            .collect()
    }

    pub(super) fn uniform_foreground(&self, row: u16, before: &str, text: &str) -> Option<Color> {
        let mut cells = self.text_cells(row, before, text);
        let color = cells.next()?.fgcolor();
        (color != Color::Default && cells.all(|cell| cell.fgcolor() == color)).then_some(color)
    }

    pub(super) fn edit_continuation(&self, row: u16) -> bool {
        self.at(row).is_empty() || self.at(row).starts_with("  ")
    }

    fn native_menu(&self, locator: DirectorComposerLocator, check_partial_approval: bool) -> bool {
        match locator {
            DirectorComposerLocator::ClaudeFrame => self.claude_menu(),
            DirectorComposerLocator::CodexEditor => self.codex_menu(check_partial_approval),
            DirectorComposerLocator::OpencodeMini => self.opencode_menu(),
        }
    }

    pub(super) fn empty_placeholder(&self, row: u16, styles: &[SuggestionStyle]) -> bool {
        (2..self.screen.cols).any(|col| !self.cell(row, col).contents().trim().is_empty())
            && styles
                .iter()
                .any(|&style| suggestion_only(self.screen, row, 2, style))
    }

    /// OpenCode draws its placeholder in the secondary colour of the footer's separators, which
    /// typed text never takes.
    pub(super) fn has_distinct_trailing_spaces(
        &self,
        row: u16,
        locator: DirectorComposerLocator,
    ) -> bool {
        let end = self.screen.painted_cols;
        let start = (2..end)
            .rfind(|&col| !matches!(self.cell(row, col).contents(), "" | " "))
            .map_or(2, |col| col + 1);
        let padding_col = match locator {
            DirectorComposerLocator::OpencodeMini if start == 2 => 1,
            _ => (start..end)
                .rfind(|&col| {
                    let cell = self.cell(row, col);
                    !cell.has_contents() && !cell.is_wide_continuation()
                })
                .unwrap_or(end - 1),
        };
        let padding = self.cell(row, padding_col);
        let block_cursor = if locator == DirectorComposerLocator::ClaudeFrame {
            crate::coding_agent::terminal::claude_block_cursor(self.screen, row)
        } else {
            None
        };
        (start..end).any(|col| {
            let cell = self.cell(row, col);
            cell.contents() == " "
                && Some(col) != block_cursor
                && (cell.inverse()
                    || cell.fgcolor() != padding.fgcolor()
                    || cell.bgcolor() != padding.bgcolor()
                    || cell.dim() != padding.dim()
                    || cell.bold() != padding.bold()
                    || cell.italic() != padding.italic()
                    || cell.underline() != padding.underline())
        })
    }
}

pub(super) fn cursor_free(screen: &ScreenSnapshot) -> bool {
    screen.cursor.is_none() || screen.alternate_screen.is_none()
}
/// With `first_later_end`, each start row's only candidate ends at the first later row that
/// matches `end_pattern`, as a `composer_text` region does.
pub(super) fn region_candidates(
    region_rule: Bounds<'_>,
    suggestion: Option<SuggestionStyle>,
    first_later_end: bool,
    screen: &ScreenSnapshot,
    lines: &[LogicalLine],
) -> Vec<Candidate> {
    let (cursor, alternate) = match (screen.cursor, screen.alternate_screen) {
        (Some(cursor), Some(alternate)) => (Some(cursor), Some(alternate)),
        _ => (None, None),
    };
    if (region_rule.screen == ScreenSelector::Primary && alternate == Some(true))
        || (region_rule.screen == ScreenSelector::Alternate && alternate == Some(false))
    {
        return Vec::new();
    }
    let mut regions = Vec::new();
    for (start, line) in lines.iter().enumerate() {
        let mut starts = region_rule.start.find_iter(&line.text);
        let (Some(prompt), None) = (starts.next(), starts.next()) else {
            continue;
        };
        let after_prompt = line.boundaries.get(prompt.end()).copied();
        let mut closed = false;
        for (end, last) in lines
            .iter()
            .enumerate()
            .skip(start + usize::from(first_later_end))
        {
            if last.end - line.start + 1 > region_rule.max_rows {
                closed = true;
                break;
            }
            let mut matches = region_rule.end.find_iter(&last.text);
            let Some(found) = matches.next() else {
                continue;
            };
            if matches.next().is_some() {
                continue;
            }
            closed = true;
            let region = ScreenRegion {
                top: line.start,
                bottom: last.end + 1,
            };
            let qualified = match (region_rule.cursor, cursor) {
                (CursorRule::Any, _) | (_, None) => true,
                (CursorRule::AtEnd, Some(at)) => last.boundaries.get(found.end()) == Some(&at),
                (CursorRule::AfterPrompt, Some(at)) => after_prompt == Some(at),
                // A pending-wrap cursor (column == cols) stands on its row's last cell, inside
                // the full-width region.
                (CursorRule::Inside, Some((row, col))) => {
                    row >= region.top && row < region.bottom && col <= screen.cols
                }
            } && suggestion.is_none_or(|style| {
                after_prompt.is_some_and(|(row, col)| suggestion_only(screen, row, col, style))
            });
            if qualified {
                regions.push((start, end, region));
            }
            if first_later_end {
                break;
            }
        }
        if first_later_end && !closed {
            regions.extend(bottom_closed(region_rule, cursor, screen, lines, start));
        }
    }
    regions
}
/// A composer drawn on the screen's last rows has no later end row; the screen's bottom edge
/// closes its region, and every row of it is composer text.
fn bottom_closed(
    region_rule: Bounds<'_>,
    cursor: Option<(u16, u16)>,
    screen: &ScreenSnapshot,
    lines: &[LogicalLine],
    start: usize,
) -> Option<Candidate> {
    let end = lines.len() - 1;
    let region = ScreenRegion {
        top: lines[start].start,
        bottom: lines[end].end + 1,
    };
    let qualified = match (region_rule.cursor, cursor) {
        (CursorRule::Any, _) | (_, None) => true,
        (CursorRule::Inside, Some((row, col))) => {
            row >= region.top && row < region.bottom && col <= screen.cols
        }
        (CursorRule::AtEnd | CursorRule::AfterPrompt, Some(_)) => false,
    };
    qualified.then_some((start, end, region))
}
/// `row`'s text without cells drawn in any of `styles`, trailing blanks trimmed.
#[cfg(test)]
pub(super) fn typed_row(
    screen: &ScreenSnapshot,
    row: u16,
    styles: &[SuggestionStyle],
) -> Result<String> {
    Ok(painted_row(screen, row, styles)?.trim_end().to_owned())
}

fn painted_row(screen: &ScreenSnapshot, row: u16, styles: &[SuggestionStyle]) -> Result<String> {
    let mut text = String::new();
    for col in 0..screen.cols {
        let cell = screen
            .view()
            .cell(row, col)
            .ok_or_else(|| CafleetError::App("screen cell geometry mismatch".into()))?;
        if cell.is_wide_continuation() || styles.iter().any(|style| suggestion_cell(cell, *style)) {
            continue;
        }
        text.push_str(if cell.has_contents() {
            cell.contents()
        } else {
            " "
        });
    }
    Ok(text)
}
/// Whether every cell from `col` to the row's last non-blank cell carries the suggestion style.
fn suggestion_only(screen: &ScreenSnapshot, row: u16, col: u16, style: SuggestionStyle) -> bool {
    let cells: Vec<_> = (col..screen.cols)
        .filter_map(|column| screen.view().cell(row, column))
        .collect();
    let Some(last) = cells
        .iter()
        .rposition(|cell| !matches!(cell.contents(), "" | " "))
    else {
        return true;
    };
    cells[..=last]
        .iter()
        .filter(|cell| !cell.is_wide_continuation())
        .all(|cell| suggestion_cell(*cell, style))
}
pub(crate) fn suggestion_cell(cell: Cell<'_>, style: SuggestionStyle) -> bool {
    match style {
        SuggestionStyle::Faint => cell.dim(),
        SuggestionStyle::Foreground(colour) => cell.fgcolor() == colour,
    }
}
/// The background covering more than half of the row's cells; a layout without a left margin
/// paints its highlight over the edge cells, so no single edge cell is the row background.
fn majority_background(screen: &ScreenSnapshot, row: u16) -> Option<Color> {
    let mut counts: Vec<(Color, usize)> = Vec::new();
    for col in 0..screen.cols {
        let background = screen.view().cell(row, col)?.bgcolor();
        match counts.iter_mut().find(|(seen, _)| *seen == background) {
            Some((_, count)) => *count += 1,
            None => counts.push((background, 1)),
        }
    }
    counts
        .into_iter()
        .find(|&(_, count)| count * 2 > usize::from(screen.cols))
        .map(|(background, _)| background)
}
/// The focused choice is the one label painted on a single background that differs from its
/// row's majority background, with no other label carrying such a background.
fn background_focus<'a>(
    screen: &ScreenSnapshot,
    labels: impl IntoIterator<Item = (&'a str, &'a [(u16, u16)])>,
) -> Option<String> {
    let mut focused = Vec::new();
    for (choice, cells) in labels {
        let &(row, _) = cells.first()?;
        let row_background = majority_background(screen, row)?;
        let backgrounds = cells
            .iter()
            .map(|&(row, col)| screen.view().cell(row, col).map(|cell| cell.bgcolor()))
            .collect::<Option<Vec<_>>>()?;
        if backgrounds.iter().all(|bg| *bg == row_background) {
            continue;
        }
        if backgrounds.iter().any(|bg| *bg != backgrounds[0]) {
            return None;
        }
        focused.push(choice);
    }
    match focused.as_slice() {
        [choice] => Some((*choice).to_owned()),
        _ => None,
    }
}
#[cfg(test)]
fn evidence(base: &Value, rule: &str, operation: Option<&str>, excerpt: &str) -> Value {
    let mut evidence = base.clone();
    evidence["rule_id"] = json!(rule);
    evidence["operation"] = json!(operation);
    evidence["operation_rows"] = json!(operation.map(|text| text.split('\n').count()));
    evidence["excerpt"] = json!(excerpt);
    evidence
}

struct ObservationMatch<'a> {
    id: &'a str,
    priority: i64,
    kind: ObservationKind,
    region: ScreenRegion,
    operation: Option<&'a str>,
    #[cfg(test)]
    excerpt: &'a str,
    choices: Vec<String>,
    verified: bool,
    continues: Option<&'a str>,
}

fn native_answer_match(
    matched: &NativeMatch,
    observed: &ScreenObservation,
    screen: &ScreenSnapshot,
    plan: &AnswerPlan,
) -> AnswerMatch {
    let focus = matched
        .focus
        .as_ref()
        .expect("native answer form has a focus anchor");
    let (capture, focused_choice) = match focus.style {
        NativeFocusStyle::Independent => (focus.capture(plan.focus_matcher_id()), None),
        NativeFocusStyle::Background => (
            focus.capture(plan.focus_matcher_id()),
            background_focus(
                screen,
                matched
                    .choices
                    .iter()
                    .map(|choice| (choice.id, choice.cells.as_slice())),
            ),
        ),
        NativeFocusStyle::Marker => (
            serde_json::to_string(
                &matched
                    .choices
                    .iter()
                    .map(|choice| (choice.id, choice.line))
                    .collect::<Vec<_>>(),
            )
            .expect("focus layout serializes"),
            crate::coding_agent::native_match::unique(
                matched
                    .choices
                    .iter()
                    .filter(|choice| choice.line == focus.line),
            )
            .map(|choice| choice.id.to_owned()),
        ),
    };
    let recorded_focus = match focus.style {
        NativeFocusStyle::Independent => capture.clone(),
        _ => serde_json::to_string(&(&capture, &focused_choice)).expect("focus strings serialize"),
    };
    AnswerMatch {
        plan: plan.clone(),
        semantic: observed
            .fingerprint
            .clone()
            .expect("complete interaction fingerprint"),
        choices: matched
            .choices
            .iter()
            .map(|choice| choice.label.clone())
            .collect(),
        choice_label: matched
            .choices
            .iter()
            .find(|choice| choice.id == plan.choice_id())
            .expect("native answer choice was observed")
            .label
            .clone(),
        focus: recorded_focus,
        focus_capture: capture,
        focused_choice,
        output_seq: screen.screen_seq,
    }
}

impl Detector {
    pub(crate) fn new(backend: CodingAgent, version: Option<&str>) -> Self {
        Self {
            backend,
            version: version.map(str::to_owned),
            #[cfg(test)]
            behavior: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_behavior(mut self, behavior: BehaviorOverride) -> Self {
        self.behavior = Some(behavior);
        self
    }

    fn interactions(&self, screen: &ScreenSnapshot) -> Result<Vec<NativeMatch>> {
        #[cfg(test)]
        if let Some(behavior) = &self.behavior {
            return behavior.interactions(screen);
        }
        self.backend.native_interactions(screen)
    }

    fn empty_matches(&self, screen: &ScreenSnapshot) -> Result<Vec<NativeMatch>> {
        #[cfg(test)]
        if let Some(behavior) = &self.behavior {
            return behavior.empty_matches(screen);
        }
        self.backend.native_empty_matches(screen)
    }

    #[cfg(test)]
    pub(crate) fn director_composer(
        &self,
        screen: &ScreenSnapshot,
        delivery: &DirectorPty,
        fit_cols: u16,
        literal: Option<&str>,
    ) -> Result<DirectorComposerObservation> {
        let chunks = literal.map(|literal| [literal]);
        let inspection = self.inspect_composer(
            screen,
            ComposerContext {
                source: ComposerSource::Director(delivery),
                phase: if literal.is_some() {
                    ComposerPhase::PreSubmit
                } else {
                    ComposerPhase::Admission
                },
                operation: ComposerOperation::Prompt,
                fit_cols,
                expected: chunks.as_ref().map(|chunks| ExpectedComposer {
                    chunks,
                    require_visible_literal: false,
                }),
            },
        )?;
        let kind = if inspection.guard == ComposerGuard::Menu {
            ObservationKind::Interaction(InteractionClass::UnknownInteraction)
        } else {
            inspection.observation.kind
        };
        Ok(DirectorComposerObservation {
            kind,
            region: inspection.editor.as_ref().map(|editor| editor.editable),
            live: inspection.live_composer().cloned(),
            comparison: (inspection.comparison != CompareOutcome::Unreadable)
                .then_some(inspection.comparison),
        })
    }

    pub(crate) fn inspect_composer(
        &self,
        screen: &ScreenSnapshot,
        context: ComposerContext<'_>,
    ) -> Result<ComposerInspection> {
        let observed = self.native_observation(screen, self.interactions(screen)?);
        let mut inspection = ComposerInspection {
            observation: observed,
            editor: None,
            occupancy: ComposerOccupancy::Unknown,
            guard: ComposerGuard::Clear,
            comparison: CompareOutcome::Unreadable,
            reason: Some(ComposerReason::UnsupportedLayout),
            cursor_known: screen.cursor.is_some(),
            structural_bare_clear: false,
            notification: None,
            notification_comparison: None,
            notification_rows_cap: None,
        };
        if inspection.observation.kind != ObservationKind::Unknown
            || inspection.observation.match_evidence == MatchEvidence::Conflicting
        {
            inspection.guard = ComposerGuard::Interaction;
            inspection.reason = None;
        }
        if screen.painted_cols < 2 || screen.covered_rows.is_empty() {
            return Ok(inspection);
        }
        let editor = self.backend.native_editor();
        let locator = match context.source {
            ComposerSource::Member => editor.locator,
            ComposerSource::Director(pty) => pty.composer_locator(),
        };
        let (spec, text_rule, marker, geometry) = (
            &editor.spec,
            editor.text_rule,
            editor.scroll_marker,
            &editor.geometry,
        );
        #[cfg(test)]
        let synthetic = matches!(context.source, ComposerSource::Member)
            .then_some(self.behavior.as_ref())
            .flatten();
        #[cfg(test)]
        let (spec, text_rule, marker, geometry) = if let Some(behavior) = synthetic {
            let Some(composer) = &behavior.composer else {
                return Ok(inspection);
            };
            static SPEC: std::sync::LazyLock<ComposerTextSpec> = std::sync::LazyLock::new(|| {
                ComposerTextSpec::synthetic(
                    crate::coding_agent::test_support::SYNTHETIC_TEXT_RULE,
                    crate::coding_agent::native_match::native_pattern!("^Synthetic input: "),
                    crate::coding_agent::native_match::native_pattern!("^  "),
                    crate::coding_agent::native_match::native_pattern!(
                        r"\[Typed (?P<count>[0-9]+) chars\]"
                    ),
                )
            });
            (
                &*SPEC,
                crate::coding_agent::test_support::SYNTHETIC_TEXT_RULE,
                None,
                &composer.geometry,
            )
        } else {
            (spec, text_rule, marker, geometry)
        };
        let format = spec.native_format(marker);
        let styles = std::slice::from_ref(&editor.suggestion);
        let max_rows = editor.bounds.max_rows;
        let rows = DirectorRows::new(screen)?;
        if !rows.whole()
            && (locator != DirectorComposerLocator::CodexEditor
                || screen.cursor.is_none()
                || screen.covered_rows.end != screen.rows)
        {
            return Ok(inspection);
        }
        let menu = rows.native_menu(locator, inspection.guard == ComposerGuard::Clear);
        if inspection.guard == ComposerGuard::Clear && menu {
            inspection.guard = ComposerGuard::Menu;
            inspection.reason = None;
        }
        let candidates = match locator {
            DirectorComposerLocator::ClaudeFrame => rows.claude_editors(max_rows),
            DirectorComposerLocator::CodexEditor => {
                rows.codex_editors(editor.bounds.screen, max_rows, styles)
            }
            DirectorComposerLocator::OpencodeMini => {
                let (footer_rows, footer) = editor
                    .chat_footer
                    .expect("OpenCode editor has a native chat footer");
                rows.opencode_editors(max_rows, footer_rows, footer)
            }
        };
        #[cfg(test)]
        let candidates = if synthetic.is_some() {
            rows.synthetic_editors(8)
        } else {
            candidates
        };
        let mut candidates = candidates;
        if inspection.guard == ComposerGuard::Clear {
            candidates.retain(|editor| {
                editor.layout.is_synthetic() || rows.cursor_inside(editor.editable)
            });
        }
        candidates.dedup();
        let [editor] = candidates.as_slice() else {
            if candidates.len() > 1 && inspection.guard == ComposerGuard::Clear {
                inspection.reason = Some(ComposerReason::AmbiguousLayout);
            }
            return Ok(inspection);
        };
        let DirectorEditor {
            editable,
            clipped,
            layout,
            mode,
        } = *editor;
        if !layout.is_synthetic()
            && locator == DirectorComposerLocator::ClaudeFrame
            && rows.claude_competing_prompt(editable, clipped)
        {
            if inspection.guard == ComposerGuard::Clear {
                inspection.reason = Some(ComposerReason::AmbiguousLayout);
            }
            return Ok(inspection);
        }

        let scrolled = (editable.top..editable.bottom).any(|row| rows.scroll_gutter(row))
            && locator == DirectorComposerLocator::CodexEditor;
        let bare = editable.bottom - editable.top == 1
            && match locator {
                DirectorComposerLocator::ClaudeFrame => rows.at(editable.top) == "❯\u{a0}",
                DirectorComposerLocator::CodexEditor => rows.at(editable.top) == "›",
                DirectorComposerLocator::OpencodeMini => rows.at(editable.top) == "┃",
            };
        let disjoint_interaction = inspection.observation.matched_region.filter(|region| {
            !menu
                && inspection.guard == ComposerGuard::Interaction
                && matches!(inspection.observation.kind, ObservationKind::Interaction(_))
                && inspection.observation.match_evidence == MatchEvidence::Complete
                && (region.bottom < editable.top || region.top > editable.bottom)
        });
        let at_prompt = screen.cursor.is_none_or(|(row, col)| {
            (row == editable.top && col == 2)
                || disjoint_interaction
                    .is_some_and(|region| (region.top..region.bottom).contains(&row))
        });
        let complete_chat = !clipped && !scrolled && mode == ComposerMode::Chat;
        let clear_can_be_observed =
            inspection.guard == ComposerGuard::Clear || disjoint_interaction.is_some();
        let missing_opencode_padding = bare
            && locator == DirectorComposerLocator::OpencodeMini
            && !rows.opencode_empty_padding(editable.top);
        let single_row = editable.bottom - editable.top == 1;
        let distinct_spaces =
            single_row && rows.has_distinct_trailing_spaces(editable.top, locator);
        let bare_clear = clear_can_be_observed
            && bare
            && complete_chat
            && at_prompt
            && !missing_opencode_padding
            && !distinct_spaces;
        let native_suggestion = complete_chat
            && at_prompt
            && single_row
            && !distinct_spaces
            && (rows.empty_placeholder(editable.top, styles)
                || (locator == DirectorComposerLocator::OpencodeMini
                    && rows.opencode_placeholder(editable.top, editable.bottom + 1)));
        let suggestion = clear_can_be_observed
            && (native_suggestion
                || (layout.is_synthetic()
                    && matches!(rows.at(editable.top), "Synthetic state" | ">")));
        let idle = (bare_clear || suggestion)
            .then(|| {
                self.empty_matches(screen)
                    .map(|matches| self.native_observation(screen, matches))
            })
            .transpose()?
            .filter(|idle| {
                idle.kind == ObservationKind::ComposerEmpty
                    && idle.match_evidence == MatchEvidence::Complete
                    && idle
                        .matched_region
                        .is_some_and(|region| (region.top..region.bottom).contains(&editable.top))
            });
        let empty = bare_clear
            && match locator {
                DirectorComposerLocator::ClaudeFrame => rows.claude_bare_editor_empty(
                    editable.top,
                    editable.bottom + 1..screen.covered_rows.end,
                ),
                DirectorComposerLocator::CodexEditor => {
                    matches!(context.source, ComposerSource::Member) && idle.is_some()
                }
                DirectorComposerLocator::OpencodeMini => true,
            };
        inspection.occupancy = if suggestion {
            ComposerOccupancy::Suggestion
        } else if empty {
            ComposerOccupancy::Empty
        } else if !bare || !at_prompt || distinct_spaces {
            ComposerOccupancy::Draft
        } else {
            ComposerOccupancy::Unknown
        };
        let comparing_shell = matches!(context.source, ComposerSource::Member)
            && matches!(context.phase, ComposerPhase::PreSubmit)
            && context.operation == ComposerOperation::Exec
            && context.expected.is_some();
        let queue_hint = locator == DirectorComposerLocator::CodexEditor
            && (editable.bottom + 1..screen.covered_rows.end)
                .any(|row| rows.codex_queue_hint(row) == Some(true));
        if inspection.guard == ComposerGuard::Clear {
            if mode == ComposerMode::Shell && !comparing_shell {
                inspection.guard = ComposerGuard::Mode;
            } else if queue_hint && inspection.occupancy != ComposerOccupancy::Draft {
                inspection.guard = ComposerGuard::Queue;
            }
        }
        inspection.structural_bare_clear = bare_clear
            && (inspection.guard == ComposerGuard::Clear || disjoint_interaction.is_some());
        inspection.reason = (inspection.occupancy == ComposerOccupancy::Unknown
            && inspection.guard == ComposerGuard::Clear)
            .then_some(ComposerReason::UnprovenEmpty);

        let live = Some(LiveComposer {
            rows: screen.rows,
            cols: context.fit_cols,
            geometry: geometry.clone(),
            wrap: format.wrap,
            measured_reserved_rows: if layout.is_synthetic() {
                None
            } else {
                match locator {
                    DirectorComposerLocator::ClaudeFrame => {
                        Some(rows.claude_reserved_rows_for(editable, context.source))
                    }
                    DirectorComposerLocator::OpencodeMini => Some(3),
                    DirectorComposerLocator::CodexEditor => None,
                }
            },
            wrap_margin_columns: u16::from(
                !layout.is_synthetic() && locator == DirectorComposerLocator::ClaudeFrame,
            ),
            visible_rows_cap: (!layout.is_synthetic()
                && locator == DirectorComposerLocator::CodexEditor)
                .then(|| codex_visible_rows_cap(screen.rows)),
        });
        let editor = InspectedEditor {
            editable,
            layout,
            rule_id: text_rule.to_owned(),
            mode,
            clipped,
            scrolled: scrolled || (clipped && locator == DirectorComposerLocator::ClaudeFrame),
            live,
            require_visible_literal: empty && inspection.guard == ComposerGuard::Clear,
        };
        let notification_chat = matches!(
            inspection.guard,
            ComposerGuard::Clear | ComposerGuard::Queue
        ) && mode == ComposerMode::Chat
            && screen.rows >= geometry.min_rows
            && screen.cols >= geometry.min_columns
            && screen.cursor.is_some()
            && rows.cursor_inside(editable);
        let comparing_notification = notification_chat
            && context.phase == ComposerPhase::PreSubmit
            && context.expected.is_none();
        if layout == ComposerLayout::OpencodeMini {
            inspection.notification_rows_cap = editor
                .live
                .as_ref()
                .and_then(|live| live.geometry.window(live.rows))
                .map(|window| window.saturating_sub(1));
        }
        let known_start = match layout {
            ComposerLayout::CodexBlankInsets | ComposerLayout::CodexHorizontalRules => {
                rows.codex_prompt(editable.top)
                    && !(editable.top..editable.bottom)
                        .any(|row| rows.scroll_arrow(row) == Some("↑"))
            }
            ComposerLayout::ClaudeFrame => !clipped,
            ComposerLayout::OpencodeMini => inspection
                .notification_rows_cap
                .is_none_or(|cap| usize::from(editable.bottom - editable.top) <= cap),
            #[cfg(test)]
            ComposerLayout::Synthetic => true,
        };
        let extent = NotificationExtent {
            editable,
            layout,
            painted_cols: screen.painted_cols,
            clipped: editor.clipped,
            scrolled: editor.scrolled,
        };
        if notification_chat
            && editor.live.is_some()
            && matches!(
                inspection.occupancy,
                ComposerOccupancy::Empty | ComposerOccupancy::Suggestion
            )
        {
            inspection.notification = Some(NotificationText {
                text: String::new(),
                complete: true,
                caret: Some(0),
                admission: !queue_hint,
                extent: Some(extent.clone()),
            });
        }
        if let Some(live) = &editor.live
            && inspection.occupancy == ComposerOccupancy::Draft
            && (editor.mode == ComposerMode::Chat || comparing_shell)
            && let Some(text) = spec.read_formatted_editor(
                format,
                screen,
                editor.editable,
                &live.geometry,
                EditorTextEvidence {
                    clipped: editor.clipped,
                    scrolled: editor.scrolled,
                    mode: editor.mode,
                    layout: editor.layout,
                    notification_wrap_margin: comparing_notification
                        .then_some(live.wrap_margin_columns),
                },
            )
        {
            if let Some(expected) = context.expected {
                inspection.comparison = text.compare_operation(
                    expected.chunks,
                    context.operation,
                    expected.require_visible_literal,
                );
            }
            if notification_chat
                && known_start
                && let Some(NotificationDraft {
                    text: logical,
                    complete,
                    caret,
                }) = text.notification_draft()
                && match logical.chars().find(|ch| !ch.is_whitespace()) {
                    Some('/' | '!') => false,
                    Some(_) => true,
                    None => complete && !logical.is_empty(),
                }
            {
                inspection.notification = Some(NotificationText {
                    text: logical,
                    complete,
                    caret,
                    admission: !queue_hint,
                    extent: Some(extent),
                });
                if comparing_notification {
                    inspection.notification_comparison = Some(text);
                }
            }
        }

        if inspection.guard == ComposerGuard::Clear {
            match inspection.occupancy {
                ComposerOccupancy::Empty | ComposerOccupancy::Suggestion => {
                    if let Some(idle) = idle {
                        inspection.observation = idle;
                    } else {
                        inspection.observation.rule_id = editor.rule_id.clone();
                        #[cfg(test)]
                        {
                            inspection.observation.raw_evidence["rule_id"] = json!(editor.rule_id);
                        }
                    }
                    inspection.observation.kind = ObservationKind::ComposerEmpty;
                    inspection.observation.match_evidence = MatchEvidence::Complete;
                    inspection.observation.matched_region = Some(editable);
                    inspection.observation.verified_noninteraction = true;
                }
                ComposerOccupancy::Draft => {
                    inspection.observation.kind = ObservationKind::ComposerText;
                    inspection.observation.rule_id = editor.rule_id.clone();
                    #[cfg(test)]
                    {
                        inspection.observation.raw_evidence["rule_id"] = json!(editor.rule_id);
                    }
                    inspection.observation.match_evidence = if clipped || scrolled {
                        MatchEvidence::Absent
                    } else {
                        MatchEvidence::Complete
                    };
                    inspection.observation.matched_region = Some(editable);
                    inspection.observation.verified_noninteraction = complete_chat;
                }
                ComposerOccupancy::Unknown => {}
            }
        }
        inspection.editor = Some(editor);
        Ok(inspection)
    }

    pub(crate) fn answer_plans(&self, request: &str) -> Vec<AnswerPlan> {
        #[cfg(test)]
        if let Some(behavior) = &self.behavior {
            return behavior.answer_plans(self.backend, request);
        }
        self.backend.native_answer_plans(request)
    }

    pub(crate) fn composer_minimum(&self) -> (u16, u16) {
        #[cfg(test)]
        if let Some(minimum) = self
            .behavior
            .as_ref()
            .and_then(BehaviorOverride::composer_minimum)
        {
            return minimum;
        }
        self.backend.composer_minimum()
    }

    pub(crate) fn match_answers(
        &self,
        screen: &ScreenSnapshot,
        observed: &ScreenObservation,
        plans: &[AnswerPlan],
    ) -> Result<Vec<AnswerMatch>> {
        if plans.is_empty() || observed.match_evidence != MatchEvidence::Complete {
            return Ok(Vec::new());
        }
        let matches = self.interactions(screen)?;
        let Some(matched) = matches
            .iter()
            .find(|matched| matched.id == observed.rule_id)
        else {
            return Ok(Vec::new());
        };
        Ok(plans
            .iter()
            .map(|plan| {
                debug_assert_eq!(plan.capability().request_rule_id(), matched.id);
                debug_assert_eq!(plan.capability().backend(), self.backend);
                native_answer_match(matched, observed, screen, plan)
            })
            .collect())
    }

    /// The composer text of `screen`: the one `composer.text` rule matching the screen bounds
    /// the rows, read with the backend's prefixes after dropping suggestion-styled cells; `None`
    /// when no rule or several rules match, or the first row lacks the first prefix.
    #[cfg(test)]
    pub(crate) fn composer_text(&self, screen: &ScreenSnapshot) -> Result<Option<ComposerText>> {
        let Some(matched) = self.backend.native_draft_match(screen)? else {
            return Ok(None);
        };
        let editor = self.backend.native_editor();
        let bottom = matched
            .composer_bottom
            .expect("draft match has composer bounds");
        let rows = (matched.region.top..bottom)
            .map(|row| typed_row(screen, row, &[]))
            .collect::<Result<Vec<_>>>()?;
        let can_mark_scroll = |index| {
            if self.backend != CodingAgent::Codex {
                return true;
            }
            let row = matched.region.top + u16::try_from(index).expect("text rows fit in u16");
            screen
                .painted_cols
                .checked_sub(1)
                .and_then(|column| screen.view().cell(row, column))
                .is_some_and(|cell| cell.dim() && matches!(cell.contents(), "↑" | "↓"))
        };
        Ok(editor.spec.read_rows(
            editor.spec.native_format(editor.scroll_marker),
            matched.region,
            &rows,
            bottom == screen.rows,
            Some(
                editor
                    .geometry
                    .visible_text_rows(screen.rows, Headroom::Zero),
            ),
            can_mark_scroll,
        ))
    }

    /// The live size of `screen` and the effective geometry of the one `composer.text` rule
    /// matching it; `None` when the backend reads no composer text or declares no geometry, or
    /// when no rule or several rules match.
    #[cfg(test)]
    pub(crate) fn composer_geometry(
        &self,
        screen: &ScreenSnapshot,
    ) -> Result<Option<LiveComposer>> {
        let Some(matched) = self.backend.native_draft_match(screen)? else {
            return Ok(None);
        };
        let editor = self.backend.native_editor();
        let mut measured_reserved_rows = None;
        if self.backend == CodingAgent::Claude
            && matched.composer_bottom != Some(matched.region.bottom)
        {
            let mut reserved = 2;
            for row in (matched.region.bottom..screen.rows).rev() {
                if !typed_row(screen, row, &[])?.is_empty() {
                    reserved += row + 1 - matched.region.bottom;
                    break;
                }
            }
            measured_reserved_rows = Some(reserved);
        }
        Ok(Some(LiveComposer {
            rows: screen.rows,
            cols: screen.cols,
            geometry: editor.geometry.clone(),
            wrap: editor.spec.native_format(editor.scroll_marker).wrap,
            measured_reserved_rows,
            wrap_margin_columns: u16::from(self.backend == CodingAgent::Claude),
            visible_rows_cap: (self.backend == CodingAgent::Codex)
                .then(|| codex_visible_rows_cap(screen.rows)),
        }))
    }

    #[cfg(test)]
    pub(crate) fn observe(&self, screen: &ScreenSnapshot) -> Result<ScreenObservation> {
        Ok(self.inspect_member_admission(screen)?.observation)
    }

    pub(crate) fn inspect_member_admission(
        &self,
        screen: &ScreenSnapshot,
    ) -> Result<ComposerInspection> {
        let inspection = self.inspect_composer(
            screen,
            ComposerContext {
                source: ComposerSource::Member,
                phase: ComposerPhase::Admission,
                operation: ComposerOperation::Prompt,
                fit_cols: screen.cols,
                expected: None,
            },
        )?;
        #[cfg(test)]
        if let Some(behavior) = &self.behavior
            && behavior.composer_plan(ComposerOperation::Prompt).is_none()
            && behavior.composer_plan(ComposerOperation::Exec).is_none()
            && inspection.guard != ComposerGuard::Menu
        {
            let mut matches = self.interactions(screen)?;
            matches.extend(self.empty_matches(screen)?);
            let mut inspection = inspection;
            inspection.observation = self.native_observation(screen, matches);
            return Ok(inspection);
        }
        Ok(inspection)
    }

    /// Observes a Director screen over `composer_rules` plus every interaction rule.
    #[cfg(test)]
    pub(crate) fn observe_director(
        &self,
        screen: &ScreenSnapshot,
        composer_rules: [&str; 3],
    ) -> Result<ScreenObservation> {
        let mut matched = self.interactions(screen)?;
        let mut composers = self.empty_matches(screen)?;
        composers.extend(self.backend.native_draft_match(screen)?);
        matched.extend(
            composers
                .into_iter()
                .filter(|matched| composer_rules.contains(&matched.id)),
        );
        Ok(self.native_observation(screen, matched))
    }

    fn native_observation(
        &self,
        screen: &ScreenSnapshot,
        mut matched: Vec<NativeMatch>,
    ) -> ScreenObservation {
        if cursor_free(screen)
            && let Some(lowest) = matched
                .iter()
                .filter_map(|matched| matched.composer_bottom)
                .max()
        {
            matched.retain(|matched| {
                matched
                    .composer_bottom
                    .is_none_or(|bottom| bottom == lowest)
            });
        }
        self.reduce_observation(
            screen,
            matched
                .iter()
                .map(|matched| ObservationMatch {
                    id: matched.id,
                    priority: matched.priority,
                    kind: matched.kind,
                    region: matched.region,
                    operation: matched.operation.as_deref(),
                    #[cfg(test)]
                    excerpt: &matched.excerpt,
                    choices: matched
                        .choices
                        .iter()
                        .map(|choice| choice.label.clone())
                        .collect(),
                    verified: matched.verified_noninteraction,
                    continues: matched.continues,
                })
                .collect(),
        )
    }

    fn reduce_observation(
        &self,
        screen: &ScreenSnapshot,
        mut matched: Vec<ObservationMatch<'_>>,
    ) -> ScreenObservation {
        let mut observation = ScreenObservation {
            kind: ObservationKind::Unknown,
            rule_id: "unmatched-screen".into(),
            match_evidence: MatchEvidence::Absent,
            matched_region: None,
            backend: self.backend,
            native_version: self.version.clone(),
            #[cfg(test)]
            raw_evidence: json!({"backend":self.backend.name(),"native_version":self.version,"rule_id":"unmatched-screen","screen_seq":screen.screen_seq,"operation":null,"operation_rows":null,"choices":null,"excerpt":null,"truncated":false}),
            fingerprint: None,
            verified_noninteraction: false,
            output_seq: screen.screen_seq,
            continues_rule_id: None,
        };
        let Some(priority) = matched.iter().map(|m| m.priority).max() else {
            return observation;
        };
        matched.retain(|m| m.priority == priority);
        matched.sort_by(|a, b| a.id.cmp(b.id));
        let mut parts = matched
            .iter()
            .map(|m| {
                (
                    m.kind.name(),
                    m.operation.map(str::to_owned),
                    m.choices.clone(),
                )
            })
            .collect::<Vec<SemanticPart>>();
        parts.sort();
        parts.dedup();
        let conflict = parts.len() > 1;
        let best = &matched[0];
        observation.kind = if conflict {
            if matched
                .iter()
                .any(|m| matches!(m.kind, ObservationKind::Interaction(_)))
            {
                ObservationKind::Interaction(InteractionClass::UnknownInteraction)
            } else {
                ObservationKind::Unknown
            }
        } else {
            best.kind
        };
        observation.rule_id = best.id.to_owned();
        observation.match_evidence = if conflict {
            MatchEvidence::Conflicting
        } else {
            MatchEvidence::Complete
        };
        observation.matched_region = Some(best.region);
        observation.verified_noninteraction = !conflict && best.verified;
        if observation.kind == ObservationKind::PermissionContinuation {
            observation.continues_rule_id = best.continues.map(str::to_owned);
        }
        #[cfg(test)]
        {
            let operation = if conflict { None } else { best.operation };
            observation.raw_evidence =
                evidence(&observation.raw_evidence, best.id, operation, best.excerpt);
            observation.raw_evidence["choices"] = if conflict {
                Value::Null
            } else {
                json!(best.choices)
            };
        }
        if matches!(
            observation.kind,
            ObservationKind::Interaction(_) | ObservationKind::PermissionContinuation
        ) {
            observation.fingerprint = Some(SemanticFingerprint { parts });
        }
        observation
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::coding_agent::detector::*;
    use crate::coding_agent::terminal::test_support::bundled_fixture_value;
    use crate::runtime::TerminalSize;
    use crate::runtime::TerminalState;

    impl Detector {
        /// Observes `screen` and matches the one `plan` against it; a plan of another backend
        /// or request rule than the observation, which production never offers, matches nothing.
        pub(crate) fn match_answer(
            &self,
            screen: &ScreenSnapshot,
            plan: &AnswerPlan,
        ) -> Result<Option<AnswerMatch>> {
            let observed = self.observe(screen)?;
            let capability = plan.capability();
            if capability.backend() != self.backend
                || observed.rule_id != capability.request_rule_id()
            {
                return Ok(None);
            }
            Ok(self
                .match_answers(screen, &observed, std::slice::from_ref(plan))?
                .pop())
        }
    }

    pub(crate) fn bundled_screen(id: &str) -> String {
        crate::digest::canonical_json(bundled_fixture_value(id))
    }

    pub(crate) fn observe_bundled(
        backend: CodingAgent,
        version: &str,
        screen: &ScreenSnapshot,
    ) -> ScreenObservation {
        Detector::new(backend, Some(version))
            .observe(screen)
            .unwrap()
    }

    /// A 24-row, 80-column screen after `bytes`.
    pub(crate) fn screen_of(bytes: &[u8]) -> ScreenSnapshot {
        let mut state = TerminalState::new(TerminalSize { rows: 24, cols: 80 }).unwrap();
        state.feed(bytes).unwrap();
        state.snapshot()
    }

    pub(crate) fn fixture_lines(id: &str) -> Vec<String> {
        bundled_fixture_value(id)["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap().to_owned())
            .collect()
    }

    pub(crate) fn fixture_size(id: &str) -> TerminalSize {
        size_of(bundled_fixture_value(id))
    }

    /// Replays a bundled screen on the screen it was captured on.
    pub(crate) fn replay_as_captured(
        id: &str,
        change: impl FnOnce(&mut Vec<String>),
        cursor: Option<(u16, u16)>,
    ) -> ScreenSnapshot {
        let screen = bundled_fixture_value(id);
        replay_fixture_value(screen, change, fixture_alternate(screen), cursor)
    }

    /// The screen mode a replay paints a fixture on. A herdr capture records no screen mode
    /// (`null`); it paints on the primary screen and its replay is observed cursor-free.
    pub(crate) fn fixture_alternate(screen: &Value) -> bool {
        match &screen["alternate_screen"] {
            Value::Bool(alternate) => *alternate,
            Value::Null => false,
            other => panic!("a fixture screen mode is a boolean or null: {other}"),
        }
    }

    /// The fixture's recorded cursor, or `None` for a herdr capture, which records none.
    pub(crate) fn fixture_cursor(screen: &Value) -> Option<(u16, u16)> {
        let coordinate = |key: &str| {
            let value = &screen[key];
            (!value.is_null()).then(|| {
                u16::try_from(value.as_u64().expect("a fixture cursor coordinate")).unwrap()
            })
        };
        match (coordinate("cursor_row"), coordinate("cursor_col")) {
            (Some(row), Some(col)) => Some((row, col)),
            (None, None) => None,
            partial => panic!("a fixture cursor records both coordinates or neither: {partial:?}"),
        }
    }

    pub(crate) fn replay_captured_value(screen: &Value) -> ScreenSnapshot {
        replay_fixture_value(screen, |_| {}, fixture_alternate(screen), None)
    }

    pub(crate) fn replay_fixture_value(
        screen: &Value,
        change: impl FnOnce(&mut Vec<String>),
        alternate: bool,
        cursor: Option<(u16, u16)>,
    ) -> ScreenSnapshot {
        let mut terminal = TerminalState::new(size_of(screen)).unwrap();
        terminal
            .feed(&fixture_bytes(screen, change, alternate, cursor))
            .unwrap();
        let mut snapshot = terminal.snapshot();
        if let Some(cols) = screen.get("painted_cols") {
            snapshot.painted_cols = u16::try_from(cols.as_u64().expect("a fixture painted width"))
                .expect("fixture painted width fits in u16");
        }
        if cursor.is_none() && fixture_cursor(screen).is_none() {
            snapshot.cursor = None;
            snapshot.alternate_screen = None;
        }
        snapshot
    }

    /// The byte stream that paints a committed native screen, using its own screen mode and cursor.
    pub(crate) fn native_fixture_bytes(fixture: &str) -> Vec<u8> {
        let screen: Value = serde_json::from_str(fixture).unwrap();
        let alternate = fixture_alternate(&screen);
        fixture_bytes(&screen, |_| {}, alternate, None)
    }

    fn size_of(screen: &Value) -> TerminalSize {
        TerminalSize {
            rows: u16::try_from(screen["rows"].as_u64().unwrap()).unwrap(),
            cols: u16::try_from(screen["cols"].as_u64().unwrap()).unwrap(),
        }
    }

    pub(crate) fn fixture_bytes(
        screen: &Value,
        change: impl FnOnce(&mut Vec<String>),
        alternate: bool,
        cursor: Option<(u16, u16)>,
    ) -> Vec<u8> {
        let mut lines: Vec<String> = screen["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap().to_owned())
            .collect();
        change(&mut lines);
        let mut bytes = Vec::new();
        if alternate {
            bytes.extend(b"\x1b[?1049h");
        }
        bytes.extend(b"\x1b[2J");
        for (row, line) in lines.iter().enumerate() {
            if !line.is_empty() {
                bytes.extend(format!("\x1b[{};1H{line}", row + 1).into_bytes());
            }
        }
        let mut written = TerminalState::new(size_of(screen)).unwrap();
        written.feed(&bytes).unwrap();
        bytes.extend(attribute_rewrite(screen, &written.snapshot()));
        if let Some((row, col)) = cursor.or_else(|| fixture_cursor(screen)) {
            bytes.extend(format!("\x1b[{};{}H", row + 1, col + 1).into_bytes());
        }
        bytes
    }

    fn colour_sgr(layer: u8, colour: &Value) -> String {
        match colour["kind"].as_str().unwrap() {
            "rgb" => format!(
                "{layer};2;{};{};{}",
                colour["r"].as_u64().unwrap(),
                colour["g"].as_u64().unwrap(),
                colour["b"].as_u64().unwrap()
            ),
            "indexed" => format!("{layer};5;{}", colour["index"].as_u64().unwrap()),
            other => panic!("unknown fixture colour kind {other}"),
        }
    }

    fn run_cells<'a>(
        fixture: &'a Value,
        key: &str,
    ) -> impl Iterator<Item = (u16, u16, &'a Value)> + 'a {
        fixture
            .get(key)
            .map(|runs| runs.as_array().unwrap().as_slice())
            .unwrap_or_default()
            .iter()
            .flat_map(|run| {
                let row = u16::try_from(run["row"].as_u64().unwrap()).unwrap();
                let start = u16::try_from(run["start_col"].as_u64().unwrap()).unwrap();
                let end = u16::try_from(run["end_col"].as_u64().unwrap()).unwrap();
                (start..end).map(move |col| (row, col, run))
            })
    }

    /// Repaints every cell a `cell_backgrounds` or `cell_styles` run covers over the already
    /// written text, so the replayed cells keep their captured contents and gain the captured
    /// background, foreground, bold, faint and inverse attributes.
    pub(crate) fn attribute_rewrite(fixture: &Value, text: &ScreenSnapshot) -> Vec<u8> {
        let mut cells = std::collections::BTreeMap::<(u16, u16), Vec<String>>::new();
        for (row, col, run) in run_cells(fixture, "cell_backgrounds") {
            cells
                .entry((row, col))
                .or_default()
                .push(colour_sgr(48, &run["bg"]));
        }
        for (row, col, run) in run_cells(fixture, "cell_styles") {
            let attributes = cells.entry((row, col)).or_default();
            if run["bold"].as_bool() == Some(true) {
                attributes.push("1".into());
            }
            if run["faint"].as_bool().unwrap() {
                attributes.push("2".into());
            }
            if run["inverse"].as_bool() == Some(true) {
                attributes.push("7".into());
            }
            if !run["foreground"].is_null() {
                attributes.push(colour_sgr(38, &run["foreground"]));
            }
        }
        let mut bytes = Vec::new();
        let mut segment: Option<(u16, u16, String)> = None;
        for ((row, col), attributes) in cells {
            let sgr = attributes.join(";");
            let continues = segment
                .as_ref()
                .is_some_and(|(at_row, next, open)| *at_row == row && *next == col && *open == sgr);
            if !continues {
                if segment.is_some() {
                    bytes.extend(b"\x1b[0m");
                }
                bytes.extend(format!("\x1b[{};{}H\x1b[{sgr}m", row + 1, col + 1).into_bytes());
            }
            segment = Some((row, col + 1, sgr));
            let cell = text.view().cell(row, col).expect("run inside geometry");
            if cell.is_wide_continuation() {
                continue;
            }
            if cell.has_contents() {
                bytes.extend(cell.contents().as_bytes());
            } else {
                bytes.push(b' ');
            }
        }
        if segment.is_some() {
            bytes.extend(b"\x1b[0m");
        }
        bytes
    }
    pub(crate) fn lines(operation: &str) -> Vec<String> {
        vec![
            "Synthetic permission request".into(),
            format!("Operation: {operation}"),
            "> Allow once".into(),
            "  Deny once".into(),
            "Request form: synthetic-only".into(),
            "Selection: ".into(),
        ]
    }

    pub(crate) fn terminal(lines: &[String], cols: u16, alternate: bool) -> TerminalState {
        assert!(lines.len() <= 24);
        let mut state = TerminalState::new(TerminalSize { rows: 24, cols }).unwrap();
        if alternate {
            state.feed(b"\x1b[?1049h").unwrap();
        }
        state.feed(b"\x1b[2J").unwrap();
        for (index, line) in lines.iter().enumerate() {
            state
                .feed(format!("\x1b[{};1H{line}", 25 - lines.len() + index).as_bytes())
                .unwrap();
        }
        state
    }
}

#[cfg(test)]
mod tests {
    mod native_conformance {
        use std::collections::{BTreeMap, BTreeSet};

        use serde_json::Value;

        use super::super::{
            ComposerContext, ComposerPhase, ComposerSource, Detector, DirectorRows,
            ObservationKind, ScreenRegion,
        };
        use crate::broker::runtime::{InteractionClass, PermissionDecision};
        use crate::coding_agent::CodingAgent;
        use crate::coding_agent::detector::test_support::replay_captured_value;
        use crate::coding_agent::terminal::test_support::{
            bundled_corpus, bundled_file, expected_observation, expected_observation_difference,
            parse_bundled_text, validate_geometry_fixtures, validate_geometry_matrix,
            validate_notification_fixtures, validate_pre_submit_fixtures, validate_provenance,
            verify_bundled_screen,
        };
        use crate::coding_agent::terminal::{
            AnswerKey, AnswerPlan, ChoiceScope, ComposerOperation, LiteralFraming,
        };
        use crate::runtime::ScreenSnapshot;
        use cafleet_terminal::screen::Color;

        fn citation_subjects(backend: CodingAgent) -> BTreeMap<String, bool> {
            let mut subjects = BTreeMap::new();
            for &rule in backend.conformance_continuation_rules() {
                subjects.insert(format!("rule/{rule}"), true);
            }
            for plan in backend.conformance_answer_plans() {
                let answer = plan.capability().answer_rule_id();
                assert!(subjects.insert(format!("answer/{answer}"), true).is_none());
            }
            for subject in [
                "detection",
                "composer",
                "submission/prompt",
                "submission/exec",
                "director_pty",
                "notification/member",
                "notification/director",
            ] {
                subjects.insert(subject.into(), true);
            }
            subjects
        }

        fn validate_citations(files: &[(CodingAgent, Value)]) -> Result<(), String> {
            let mut screen_ids = BTreeSet::new();
            for (backend, file) in files {
                let name = backend.name();
                let object = file
                    .as_object()
                    .ok_or_else(|| format!("{name}: expected object"))?;
                if object.len() != 3 || file["backend"] != name {
                    return Err(format!(
                        "{name}: expected fields backend, screens and citations with matching backend identity"
                    ));
                }
                let screens = file["screens"]
                    .as_object()
                    .ok_or_else(|| format!("{name}: expected screens object"))?;
                let citations = file["citations"]
                    .as_object()
                    .ok_or_else(|| format!("{name}: expected citations object"))?;
                for id in screens.keys() {
                    if id.trim().is_empty() || !screen_ids.insert(id.as_str()) {
                        return Err(format!("{name}: blank or duplicate screen ID {id:?}"));
                    }
                }
                let subjects = citation_subjects(*backend);
                for (subject, required) in &subjects {
                    if *required && !citations.contains_key(subject) {
                        return Err(format!("{name}: missing required citation {subject}"));
                    }
                }
                for (subject, ids) in citations {
                    if !subjects.contains_key(subject) && !subject.starts_with("rule/") {
                        return Err(format!("{name}: unknown citation subject {subject}"));
                    }
                    let ids = ids
                        .as_array()
                        .filter(|ids| !ids.is_empty())
                        .ok_or_else(|| {
                            format!("{name}: {subject} needs a nonempty screen array")
                        })?;
                    let mut unique = BTreeSet::new();
                    for id in ids {
                        let id = id
                            .as_str()
                            .ok_or_else(|| format!("{name}: {subject} needs string screen IDs"))?;
                        if !screens.contains_key(id) || !unique.insert(id) {
                            return Err(format!(
                                "{name}: {subject} cites missing or repeated screen {id}"
                            ));
                        }
                    }
                }
            }
            Ok(())
        }

        fn validate_cited_region(
            screen: &Value,
            region: ScreenRegion,
            label: &str,
        ) -> Result<(), String> {
            let bounds = u64::from(region.top)..u64::from(region.bottom);
            for masked in screen["masked_rows"].as_array().unwrap() {
                let row = masked["row"].as_u64().unwrap();
                if bounds.contains(&row) {
                    return Err(format!("{label}: cited region overlaps masked row {row}"));
                }
            }
            Ok(())
        }

        fn validate_detection_citations(backend: CodingAgent, file: &Value) -> Result<(), String> {
            let detector = Detector::new(backend, None);
            for id in file["citations"]["detection"].as_array().unwrap() {
                let id = id.as_str().unwrap();
                let label = format!("{} / detection / {id}", backend.name());
                let screen = &file["screens"][id];
                let observation = detector
                    .observe(&replay_captured_value(screen))
                    .map_err(|error| format!("{label}: {error}"))?;
                if !matches!(
                    observation.kind,
                    ObservationKind::Interaction(_) | ObservationKind::PermissionContinuation
                ) {
                    return Err(format!(
                        "{label}: detection evidence must show an interaction"
                    ));
                }
                let region = observation
                    .matched_region
                    .ok_or_else(|| format!("{label}: missing interaction region"))?;
                let anchors_only = observation.kind
                    == ObservationKind::Interaction(InteractionClass::Question)
                    && detector.answer_plans(&observation.rule_id).is_empty()
                    && observation.raw_evidence["operation"].is_null()
                    && observation.raw_evidence["choices"]
                        .as_array()
                        .is_some_and(Vec::is_empty);
                if anchors_only {
                    for row in [region.top, region.bottom - 1] {
                        validate_cited_region(
                            screen,
                            ScreenRegion {
                                top: row,
                                bottom: row + 1,
                            },
                            &label,
                        )?;
                    }
                } else {
                    validate_cited_region(screen, region, &label)?;
                }
            }
            Ok(())
        }

        fn validate_rule_citations(files: &[(CodingAgent, Value)]) -> Result<(), String> {
            for &(backend, ref file) in files {
                for (subject, ids) in file["citations"].as_object().unwrap() {
                    let Some(rule) = subject.strip_prefix("rule/") else {
                        continue;
                    };
                    for id in ids.as_array().unwrap() {
                        let id = id.as_str().unwrap();
                        let screen = &file["screens"][id];
                        let label = format!("{} / {subject} / {id}", backend.name());
                        verify_bundled_screen(screen)
                            .map_err(|error| format!("{label}: {error}"))?;
                        let snapshot = replay_captured_value(screen);
                        let matched = || -> crate::error::Result<_> {
                            let mut matches = backend.native_interactions(&snapshot)?;
                            matches.extend(backend.native_empty_matches(&snapshot)?);
                            matches.extend(backend.native_draft_match(&snapshot)?);
                            Ok(matches
                                .into_iter()
                                .filter_map(|matched| {
                                    (matched.id == rule).then_some(matched.region)
                                })
                                .collect::<Vec<_>>())
                        };
                        let regions = matched().map_err(|error| format!("{label}: {error}"))?;
                        if regions.is_empty() {
                            return Err(format!(
                                "{label}: unknown citation subject or screen does not match the rule"
                            ));
                        }
                        for region in regions {
                            validate_cited_region(screen, region, &label)?;
                        }
                    }
                }
            }
            Ok(())
        }

        fn held_editor_boundary(
            backend: CodingAgent,
            screen: &ScreenSnapshot,
        ) -> crate::error::Result<Option<ScreenRegion>> {
            let editor = backend.native_editor();
            let rows = DirectorRows::new(screen)?;
            match backend {
                CodingAgent::Claude => Ok(rows
                    .claude_editors(editor.bounds.max_rows)
                    .into_iter()
                    .find(|candidate| !candidate.clipped)
                    .map(|candidate| ScreenRegion {
                        top: candidate.editable.top - 1,
                        bottom: candidate.editable.bottom + 1,
                    })),
                CodingAgent::Codex => Ok(None),
                CodingAgent::Opencode => {
                    let (_, minimum_cols) = backend.composer_minimum();
                    if screen.painted_cols >= minimum_cols
                        || screen.alternate_screen == Some(true)
                        || !rows.whole()
                    {
                        return Ok(None);
                    }
                    let (_, native_footer) =
                        editor.chat_footer.expect("OpenCode has a chat footer");
                    Ok((1..screen.rows.saturating_sub(2))
                        .find(|&row| {
                            if rows.at(row) != "┃"
                                || !rows.at(row - 1).is_empty()
                                || !rows.at(row + 1).is_empty()
                            {
                                return false;
                            }
                            let footer = row + 2;
                            let text = rows.at(footer);
                            let separator = " · ";
                            // The legacy compact footer records agent, model and provider with
                            // the same relative foregrounds as the current editor.
                            let mut fields = text.split(separator);
                            let (Some(agent), Some(model), Some(provider), None) =
                                (fields.next(), fields.next(), fields.next(), fields.next())
                            else {
                                return false;
                            };
                            if [agent, model, provider].contains(&"")
                                || !native_footer.is_match(text)
                            {
                                return false;
                            }
                            let gutter = rows.cell(row, 0).fgcolor();
                            let Some(secondary) = rows.uniform_foreground(footer, agent, separator)
                            else {
                                return false;
                            };
                            let model_start = agent.len() + separator.len();
                            let model_end = model_start + model.len();
                            gutter != Color::Default
                                && gutter != secondary
                                && rows.has_foreground(footer, "", agent, gutter)
                                && rows.has_foreground(
                                    footer,
                                    &text[..model_end],
                                    &text[model_end..],
                                    secondary,
                                )
                                && rows
                                    .uniform_foreground(footer, &text[..model_start], model)
                                    .is_some_and(|color| color != gutter && color != secondary)
                        })
                        .map(|row| ScreenRegion {
                            top: row - 1,
                            bottom: row + 3,
                        }))
                }
            }
        }

        fn validate_editor_citations(files: &[(CodingAgent, Value)]) -> Result<(), String> {
            for &(backend, ref file) in files {
                let detector = Detector::new(backend, None);
                for (subject, source) in [
                    ("composer", ComposerSource::Member),
                    (
                        "director_pty",
                        ComposerSource::Director(backend.native_director_pty()),
                    ),
                ] {
                    for id in file["citations"][subject].as_array().unwrap() {
                        let id = id.as_str().unwrap();
                        let label = format!("{} / {subject} / {id}", backend.name());
                        let screen = &file["screens"][id];
                        let snapshot = replay_captured_value(screen);
                        let evidence = || -> crate::error::Result<Option<ScreenRegion>> {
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
                            if let Some(editor) = inspected.editor {
                                return Ok(Some(editor.editable));
                            }
                            if detector.composer_text(&snapshot)?.is_some() {
                                return Ok(backend
                                    .native_draft_match(&snapshot)?
                                    .map(|draft| draft.region));
                            }
                            held_editor_boundary(backend, &snapshot)
                        };
                        let Some(region) =
                            evidence().map_err(|error| format!("{label}: {error}"))?
                        else {
                            return Err(format!("{label}: missing native editor evidence"));
                        };
                        validate_cited_region(screen, region, &label)?;
                    }
                }
            }
            Ok(())
        }

        #[test]
        fn migrated_screens_replay_every_recorded_entry_point() {
            for (backend, file) in bundled_corpus() {
                for (id, screen) in file["screens"].as_object().unwrap() {
                    let context = format!("{} / {id}", backend.name());
                    verify_bundled_screen(screen)
                        .unwrap_or_else(|error| panic!("{context}: {error}"));
                    let actual = expected_observation(*backend, screen)
                        .unwrap_or_else(|error| panic!("{context}: {error}"));
                    if let Some(field) =
                        expected_observation_difference(&screen["expected_observation"], &actual)
                    {
                        panic!("{context}: {field} differs");
                    }
                }
            }
        }

        #[test]
        fn migrated_citations_preserve_independent_subjects_and_measurements() {
            validate_citations(bundled_corpus()).unwrap();
            validate_rule_citations(bundled_corpus()).unwrap();
            validate_editor_citations(bundled_corpus()).unwrap();
            validate_provenance(bundled_corpus()).unwrap();
            validate_pre_submit_fixtures(bundled_corpus()).unwrap();
            validate_geometry_fixtures(bundled_corpus()).unwrap();
            validate_geometry_matrix(bundled_corpus()).unwrap();
        }

        #[test]
        fn native_notifications_cover_each_recipient_and_multiplexer_boundary() {
            validate_notification_fixtures(bundled_corpus()).unwrap();
        }

        fn validate_answer_citations(
            backend: CodingAgent,
            file: &Value,
            plan: &AnswerPlan,
            expects_empty: bool,
        ) -> Result<(), String> {
            let detector = Detector::new(backend, None);
            let request = plan.capability().request_rule_id();
            let answer = plan.capability().answer_rule_id();
            let subject = format!("answer/{answer}");
            let label = format!("{} / {subject}", backend.name());
            let stages = plan.stages();
            let mut request_focus = BTreeSet::new();
            let mut continuation_rules = BTreeSet::new();
            let mut empty_seen = false;
            for id in file["citations"][subject].as_array().unwrap() {
                let id = id.as_str().unwrap();
                let cited = format!("{label} / {id}");
                let screen = &file["screens"][id];
                let snapshot = replay_captured_value(screen);
                let observed = detector
                    .observe(&snapshot)
                    .map_err(|error| format!("{cited}: {error}"))?;
                let region = observed
                    .matched_region
                    .ok_or_else(|| format!("{cited}: missing answer evidence"))?;
                validate_cited_region(screen, region, &cited)?;
                if observed.rule_id == request {
                    let matched = detector
                        .match_answers(&snapshot, &observed, std::slice::from_ref(plan))
                        .map_err(|error| format!("{cited}: {error}"))?;
                    let [matched] = matched.as_slice() else {
                        return Err(format!("{cited}: request does not match the cited answer"));
                    };
                    let focused = matched.focused_choice_id();
                    if !stages.iter().any(|stage| {
                        stage.required_screen_rule_id().is_none()
                            && stage
                                .required_focus_choice_id()
                                .is_none_or(|choice| focused == Some(choice))
                    }) {
                        return Err(format!(
                            "{cited}: focus {focused:?} satisfies no request stage"
                        ));
                    }
                    request_focus.insert(focused.map(str::to_owned));
                } else if observed.kind == ObservationKind::PermissionContinuation {
                    if observed.continues_rule_id.as_deref() != Some(request)
                        || !stages
                            .iter()
                            .any(|stage| stage.required_screen_rule_id() == Some(&observed.rule_id))
                    {
                        return Err(format!("{cited}: continuation satisfies no answer stage"));
                    }
                    continuation_rules.insert(observed.rule_id);
                } else if expects_empty
                    && observed.kind == ObservationKind::ComposerEmpty
                    && observed.verified_noninteraction
                {
                    empty_seen = true;
                } else {
                    return Err(format!("{cited}: unexpected answer evidence"));
                }
            }
            if request_focus.is_empty() {
                return Err(format!("{label}: missing cited request"));
            }
            for stage in stages {
                if let Some(focus) = stage.required_focus_choice_id()
                    && !request_focus
                        .iter()
                        .any(|found| found.as_deref() == Some(focus))
                {
                    return Err(format!("{label}: missing cited focus {focus}"));
                }
                if let Some(screen) = stage.required_screen_rule_id()
                    && !continuation_rules.contains(screen)
                {
                    return Err(format!("{label}: missing cited continuation {screen}"));
                }
            }
            if expects_empty && !empty_seen {
                return Err(format!("{label}: missing cited empty editor after answer"));
            }
            Ok(())
        }

        #[test]
        fn declared_answers_preserve_staged_bytes_and_cite_each_gate() {
            for (backend, file) in bundled_corpus() {
                let mut cited = file["citations"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .filter_map(|subject| subject.strip_prefix("answer/"))
                    .collect::<BTreeSet<_>>();
                for plan in backend.conformance_answer_plans() {
                    let answer = plan.capability().answer_rule_id();
                    let (choice, stages, expects_empty) = expected_answer(answer);
                    assert!(
                        cited.remove(answer),
                        "{answer}: duplicate or unexpected answer"
                    );
                    assert_eq!(plan.capability().backend(), *backend, "{answer}");
                    let (key, scope) = match choice {
                        "allow-once" => (
                            AnswerKey::Decision(PermissionDecision::Allow),
                            ChoiceScope::SingleRequest,
                        ),
                        "deny-once" => (
                            AnswerKey::Decision(PermissionDecision::Deny),
                            ChoiceScope::SingleRequest,
                        ),
                        _ => (AnswerKey::Choice(choice.into()), ChoiceScope::Persistent),
                    };
                    assert_eq!(plan.capability().key(), &key, "{answer}");
                    assert_eq!(plan.choice_scope(), scope, "{answer}");
                    assert_eq!(plan.choice_id(), choice, "{answer}");
                    assert_eq!(plan.stages().len(), stages.len(), "{answer}");
                    for (index, (stage, declared)) in plan.stages().iter().zip(stages).enumerate() {
                        let label = format!("{answer}, stage {}", index + 1);
                        let &(bytes, focus, screen) = declared;
                        assert_eq!(stage.bytes(), bytes, "{label}");
                        assert_eq!(stage.required_focus_choice_id(), focus, "{label}");
                        assert_eq!(stage.required_screen_rule_id(), screen, "{label}");
                    }
                    validate_answer_citations(*backend, file, &plan, expects_empty).unwrap();
                }
                assert!(
                    cited.is_empty(),
                    "{}: uncataloged answers {cited:?}",
                    backend.name()
                );
            }
        }

        #[test]
        fn declared_submission_plans_preserve_literal_and_submit_bytes() {
            let literal = "echo 日本語";
            for &backend in CodingAgent::all() {
                for (operation, prefix) in [
                    (ComposerOperation::Prompt, ""),
                    (ComposerOperation::Exec, "! "),
                ] {
                    let label = format!("{} / {operation:?}", backend.name());
                    let plan = backend.composer_plan(operation);
                    let framing = if backend == CodingAgent::Codex {
                        LiteralFraming::BracketedPaste
                    } else {
                        LiteralFraming::Plain
                    };
                    assert_eq!(plan.literal_framing(), framing, "{label}");
                    let [staged, submit] = plan.stages(literal, LiteralFraming::Plain).unwrap();
                    assert_eq!(staged, format!("{prefix}{literal}").as_bytes(), "{label}");
                    assert_eq!(submit, b"\r", "{label}");
                    if framing == LiteralFraming::BracketedPaste {
                        let [staged, submit] = plan.stages(literal, framing).unwrap();
                        assert_eq!(
                            staged,
                            format!("{prefix}\x1b[200~{literal}\x1b[201~").as_bytes(),
                            "{label}"
                        );
                        assert_eq!(submit, b"\r", "{label}");
                    }
                }
            }
        }

        #[test]
        fn migrated_citations_require_a_declared_answer_even_with_all_screens_present() {
            let mut files = bundled_corpus().to_vec();
            let (_, codex) = files
                .iter_mut()
                .find(|(backend, _)| *backend == CodingAgent::Codex)
                .unwrap();
            let subject = "answer/codex-exec-allow-y";
            let ids = codex["citations"]
                .as_object_mut()
                .unwrap()
                .remove(subject)
                .unwrap();
            assert!(
                ids.as_array()
                    .unwrap()
                    .iter()
                    .all(|id| codex["screens"].get(id.as_str().unwrap()).is_some())
            );
            assert_eq!(
                validate_citations(&files),
                Err(format!("codex: missing required citation {subject}")),
            );
        }

        #[test]
        fn editor_footer_and_permission_box_mutations_revoke_recorded_evidence() {
            let cases = [
                (
                    "codex-0.171.0-preview-stalls-goal-staged-tmux-120-1",
                    43,
                    "(0s)",
                    "(0x)",
                    "codex-composer-text",
                    None,
                ),
                (
                    "opencode-2.2.7-allow-pre-stage-tmux-120-1",
                    23,
                    "█",
                    "X",
                    "opencode-shell-permission",
                    Some("opencode-shell-allow-once"),
                ),
                (
                    "claude-2.1.346-bash-ask-tmux-130",
                    38,
                    "/permissions to update rules",
                    "/permissions to let auto mode decide",
                    "claude-auto-ask-permission",
                    Some("claude-auto-ask-allow-digit"),
                ),
                (
                    "opencode-2.2.7-deny-pre-stage-3-tmux-120-1",
                    22,
                    "differently  ",
                    "differently x",
                    "opencode-reject-reason",
                    None,
                ),
            ];
            for (id, row, old, new, rule, answer) in cases {
                let (backend, file) = bundled_file(id);
                let original = &file["screens"][id];
                let mut changed = original.clone();
                let line = original["lines"][row].as_str().unwrap();
                let replacement = line.replace(old, new);
                assert_ne!(replacement, line, "{id}");
                changed["lines"][row] = Value::String(replacement);

                for (label, screen, expected) in
                    [("original", original, true), ("mutated", &changed, false)]
                {
                    let observed = expected_observation(backend, screen).unwrap();
                    assert_eq!(
                        observed["observe"]["rule_id"] == rule,
                        expected,
                        "{id}: {label}"
                    );
                    if let Some(answer) = answer {
                        assert_eq!(
                            observed["answers"].get(answer).is_some(),
                            expected,
                            "{id}: {label}"
                        );
                    }
                }
            }
        }

        #[test]
        fn mask_inside_replayable_approval_invalidates_both_citations() {
            let id = "codex-0.177.3-exec-approval-tmux-130";
            let (backend, file) = bundled_file(id);
            let mut changed = file.clone();
            let screen = &mut changed["screens"][id];
            screen["lines"][33] = Value::String(String::new());
            screen["masked_rows"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({"row": 33, "reason": "reviewed_privacy"}));
            verify_bundled_screen(screen).unwrap();
            let replayed = expected_observation(backend, screen).unwrap();
            assert_eq!(
                expected_observation_difference(&screen["expected_observation"], &replayed),
                None
            );
            let plan = backend
                .conformance_answer_plans()
                .into_iter()
                .find(|p| p.capability().answer_rule_id() == "codex-exec-allow-y")
                .unwrap();
            for error in [
                validate_detection_citations(backend, &changed),
                validate_answer_citations(backend, &changed, &plan, false),
            ] {
                assert!(
                    error
                        .unwrap_err()
                        .contains(&format!("{id}: cited region overlaps masked row 33"))
                );
            }
        }

        type ExpectedStage = (&'static [u8], Option<&'static str>, Option<&'static str>);

        fn expected_answer(answer: &str) -> (&'static str, &'static [ExpectedStage], bool) {
            let (choice, stages): (&str, &[ExpectedStage]) = match answer {
                "claude-auto-check-allow" => (
                    "allow-once",
                    &[
                        (b"\x0e", Some("deny-once"), None),
                        (b"\x0d", Some("allow-once"), None),
                    ],
                ),
                "claude-auto-check-deny" => ("deny-once", &[(b"\x0d", Some("deny-once"), None)]),
                "claude-bash-allow-digit"
                | "claude-auto-ask-allow-digit"
                | "claude-bash-auto-tip-allow-digit"
                | "claude-read-file-allow-digit"
                | "claude-edit-file-allow-digit"
                | "claude-create-file-allow-digit"
                | "claude-bash-no-tip-allow-digit" => ("allow-once", &[(b"\x31", None, None)]),
                "claude-bash-deny-digit" | "claude-bash-auto-tip-deny-digit" => {
                    ("deny-once", &[(b"\x34", None, None)])
                }
                "claude-auto-ask-deny-digit" => ("deny-once", &[(b"\x32", None, None)]),
                "claude-read-outside-allow-digit" => ("allow-once", &[(b"\x34", None, None)]),
                "claude-read-outside-deny-digit"
                | "claude-read-file-deny-digit"
                | "claude-edit-file-deny-digit"
                | "claude-create-file-deny-digit"
                | "claude-bash-no-tip-deny-digit"
                | "codex-exec-deny-digit" => ("deny-once", &[(b"\x33", None, None)]),
                "claude-auto-default-decline" => {
                    return (
                        "decline",
                        &[
                            (b"\x0e", Some("accept"), None),
                            (b"\x0d", Some("decline"), None),
                        ],
                        true,
                    );
                }
                "claude-auto-env-setup-not-now-digit" => ("not-now", &[(b"\x32", None, None)]),
                "claude-auto-env-setup-dont-show-again-digit" => {
                    ("dont-show-again", &[(b"\x33", None, None)])
                }
                "codex-exec-allow-y" => ("allow-once", &[(b"\x79", None, None)]),
                "opencode-shell-allow-once" | "opencode-shell-compact-allow-once" => {
                    ("allow-once", &[(b"\x0d", Some("allow-once"), None)])
                }
                "opencode-shell-deny-once" => (
                    "deny-once",
                    &[
                        (b"\x68", Some("allow-once"), None),
                        (b"\x0d", Some("deny-once"), None),
                        (b"\x0d", None, Some("opencode-reject-reason")),
                    ],
                ),
                "opencode-shell-compact-deny-once" => (
                    "deny-once",
                    &[
                        (b"\x68", Some("allow-once"), None),
                        (b"\x0d", Some("deny-once"), None),
                        (b"\x0d", None, Some("opencode-reject-reason-compact")),
                    ],
                ),
                _ => panic!("missing expected bytes and gates for {answer}"),
            };
            (choice, stages, false)
        }

        #[test]
        fn conformance_loader_rejects_duplicate_keys_in_nested_screens() {
            let duplicate = r#"{"screens":{"recording":{"rows":9,"rows":12}}}"#;
            let error = parse_bundled_text(duplicate).unwrap_err().to_string();
            assert!(error.contains("duplicate object key rows"), "{error}");
        }

        #[test]
        fn cited_detection_and_composer_screens_exercise_their_capabilities() {
            for &(backend, ref file) in bundled_corpus() {
                let detector = Detector::new(backend, None);
                validate_detection_citations(backend, file).unwrap();
                let has_verified_editor = file["citations"]["composer"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|id| {
                        let screen = &file["screens"][id.as_str().unwrap()];
                        detector
                            .observe(&replay_captured_value(screen))
                            .unwrap()
                            .verified_noninteraction
                    });
                assert!(
                    has_verified_editor,
                    "{}: composer citations require a verified editor",
                    backend.name()
                );
            }
        }
    }

    mod director_localization {
        use super::super::test_support::replay_as_captured;
        use super::super::*;
        use crate::multiplexer::ScreenCapture;
        use crate::runtime::{TerminalSize, TerminalState};

        const CLAUDE_ROWS: u16 = 60;
        const CLAUDE_EDIT: u16 = 43;

        fn inspect(
            backend: CodingAgent,
            screen: &ScreenSnapshot,
            source: ComposerSource<'_>,
            phase: ComposerPhase,
            literal: Option<&str>,
        ) -> ComposerInspection {
            let chunks = literal.map(|text| [text]);
            let context = ComposerContext {
                source,
                phase,
                operation: ComposerOperation::Prompt,
                fit_cols: screen.cols,
                expected: chunks.as_ref().map(|chunks| ExpectedComposer {
                    chunks,
                    require_visible_literal: phase == ComposerPhase::PreSubmit,
                }),
            };
            Detector::new(backend, None)
                .inspect_composer(screen, context)
                .unwrap()
        }

        fn observe(
            backend: CodingAgent,
            screen: &ScreenSnapshot,
            literal: Option<&str>,
        ) -> DirectorComposerObservation {
            let capability = backend.native_director_pty();
            Detector::new(backend, None)
                .director_composer(screen, capability, screen.cols, literal)
                .unwrap()
        }

        fn replay(
            lines: &[String],
            height: u16,
            first_row: u16,
            cursor: Option<(u16, u16)>,
            alternate_screen: Option<bool>,
        ) -> ScreenSnapshot {
            let body = format!("{}\n", lines[usize::from(first_row)..].join("\n"));
            TerminalState::replay_rows(
                &ScreenCapture {
                    rows: height,
                    cols: 120,
                    cursor,
                    alternate_screen,
                    body,
                },
                first_row..height,
            )
            .unwrap()
        }

        fn claude_frame(lines: &mut [String], editor: u16, tmux: bool, content: &str) {
            let editor = usize::from(editor);
            let (color, width) = if tmux {
                ("38;5;244", 120)
            } else {
                ("38;2;136;136;136", 118)
            };
            let border = format!("\x1b[{color}m{}\x1b[0m", "─".repeat(width));
            lines[editor - 1] = border.clone();
            lines[editor] = format!("❯\u{a0}{content}");
            lines[editor + 1] = border;
        }

        fn claude_sample(
            lines: &[String],
            editor: u16,
            tmux: bool,
            first_row: u16,
        ) -> ScreenSnapshot {
            replay(
                lines,
                CLAUDE_ROWS,
                first_row,
                tmux.then_some((editor, 2)),
                tmux.then_some(false),
            )
        }

        fn editable(top: u16, bottom: u16) -> Option<ScreenRegion> {
            Some(ScreenRegion { top, bottom })
        }

        #[test]
        fn claude_physical_blank_tail_reduces_the_visible_editor_capacity() {
            let literal = ["preview"; 210].join(" ");
            for tmux in [true, false] {
                for (editor, expected_fit) in [(CLAUDE_EDIT, false), (CLAUDE_EDIT + 12, true)] {
                    let mut lines = vec![String::new(); usize::from(CLAUDE_ROWS)];
                    claude_frame(&mut lines, editor, tmux, "\x1b[2mTry \"fix a test\"\x1b[0m");
                    if !tmux {
                        lines.truncate(usize::from(editor + 2));
                    }
                    let screen = claude_sample(&lines, editor, tmux, 0);
                    let result = observe(CodingAgent::Claude, &screen, None);
                    assert_eq!(
                        result.kind,
                        ObservationKind::ComposerEmpty,
                        "tmux={tmux}, row={editor}"
                    );
                    assert_eq!(
                        result.region,
                        editable(editor, editor + 1),
                        "tmux={tmux}, row={editor}"
                    );
                    assert_eq!(
                        result
                            .live
                            .unwrap()
                            .fits(&literal, LiteralFraming::Plain, Headroom::Zero),
                        expected_fit,
                        "tmux={tmux}, row={editor}"
                    );
                }
            }
        }

        #[test]
        fn claude_painted_cursor_preserves_only_typed_spaces() {
            let literal = "[cafleet #1]";
            let mut rows = vec![String::new(); 32];
            rows[31] = "  ⏵⏵ auto mode on (shift+tab to cycle)".into();
            rows[0] = "\x1b[?25l".into();
            for text in ["", " ", literal, "[cafleet #1] "] {
                claude_frame(&mut rows, 29, true, &format!("{text}\x1b[7m \x1b[0m"));
                let cursor = (29, text.len() as u16 + 2);
                let screen = replay(&rows, 32, 0, Some(cursor), Some(true));
                assert!(screen.view().hide_cursor(), "{text:?}");
                assert_eq!(screen.view().cursor_position(), cursor, "{text:?}");
                let result = inspect(
                    CodingAgent::Claude,
                    &screen,
                    ComposerSource::Member,
                    ComposerPhase::PreSubmit,
                    Some(literal),
                );
                assert_eq!(result.notification().unwrap().text, text, "{text:?}");
                assert_eq!(
                    result.comparison == CompareOutcome::Complete,
                    text == literal,
                    "{text:?}"
                );
            }
        }

        #[test]
        fn claude_running_prompt_needs_a_styled_interrupt_hint_in_the_footer() {
            let mut rows = vec![String::new(); 60];
            claude_frame(&mut rows, 42, true, "");
            rows[40] = "\x1b[38;5;246m◐ medium · /effort\x1b[0m".into();
            rows[42] = "\x1b[38;5;246m❯\u{a0}\x1b[0m".into();
            let footer = "  \x1b[38;5;220m⏵⏵ auto mode on\x1b[38;5;246m (shift+tab to cycle)";
            for slot in &mut rows[44..59] {
                *slot = "  CFSTATUS\x1b[38;5;246m · esc to interrupt\x1b[0m".into();
            }
            for (name, suffix, empty) in [
                ("status only", "", false),
                ("footer", " · esc to interrupt", true),
                ("unstyled", "\x1b[0m · esc to interrupt", false),
            ] {
                rows[59] = format!("{footer}{suffix}\x1b[0m");
                let screen = replay(&rows, 60, 0, Some((42, 2)), Some(true));
                let result = observe(CodingAgent::Claude, &screen, None);
                assert_eq!(result.region, editable(42, 43), "{name}");
                assert_eq!(
                    result.kind == ObservationKind::ComposerEmpty,
                    empty,
                    "{name}"
                );
            }
        }

        #[test]
        fn claude_status_cannot_supply_a_replacement_editor() {
            let mut lines = vec![String::new(); usize::from(CLAUDE_ROWS)];
            claude_frame(&mut lines, CLAUDE_EDIT, false, "operator draft");
            claude_frame(&mut lines, 53, false, "\x1b[2mTry \"fix a test\"\x1b[0m");
            let screen = claude_sample(&lines, CLAUDE_EDIT, false, 0);
            let result = observe(CodingAgent::Claude, &screen, Some("operator draft"));
            assert_ne!(result.kind, ObservationKind::ComposerEmpty);
            assert_ne!(result.comparison, Some(CompareOutcome::Complete));
        }

        fn codex_footer() -> String {
            "  \x1b[1m←\x1b[0m for agents · \x1b[1m?\x1b[0m for shortcuts".into()
        }

        #[test]
        fn codex_notification_insertion_requires_empty_chat_for_both_roles() {
            let pty = CodingAgent::Codex.native_director_pty();
            let literal = "[cafleet #42 from #2]";
            let mut rows = vec![String::new(); 44];
            rows[43] = codex_footer();
            for (name, draft, cursor, empty) in [
                ("start of draft", "abc", 2, false),
                ("middle of draft", "abc", 3, false),
                ("end of wide draft", "猫", 4, false),
                ("inside a wide cell", "猫", 3, false),
                (
                    "empty chat with placeholder",
                    "\x1b[2mAsk Codex\x1b[0m",
                    2,
                    true,
                ),
            ] {
                rows[41] = format!("\x1b[1m›\x1b[0m {draft}");
                let screen = replay(&rows, 44, 0, Some((41, cursor)), Some(true));
                for (role, source) in [
                    ("Director", ComposerSource::Director(pty)),
                    ("member", ComposerSource::Member),
                ] {
                    let inspection = inspect(
                        CodingAgent::Codex,
                        &screen,
                        source,
                        ComposerPhase::Admission,
                        None,
                    );
                    assert_eq!(
                        inspection.insertion(literal, LiteralFraming::Plain),
                        empty.then_some(literal),
                        "{role}: {name}"
                    );
                }
            }
        }

        #[test]
        fn codex_recognizes_manual_chat_drafts_and_holds_notification_insertion() {
            let mut rows = vec![String::new(); 44];
            rows[43] = codex_footer();
            for (name, prefix, draft, gutter, complete) in [
                ("clipped tail", "›", "short", "↓", Some(false)),
                ("unknown start", " ", "continuation", "↑", None),
                ("slash", "›", "   /status", "", None),
                ("bang", "›", "   !echo", "", None),
                ("chat", "›", "   ordinary", "", Some(true)),
            ] {
                rows[41] = format!("\x1b[1m{prefix}\x1b[0m {draft}");
                if !gutter.is_empty() {
                    let pad = " ".repeat(117 - draft.len());
                    rows[41].push_str(&format!("{pad}\x1b[2m{gutter}\x1b[0m"));
                }
                let cursor = (41, draft.len() as u16 + 2);
                let screen = replay(&rows, 44, 0, Some(cursor), Some(true));
                let result = inspect(
                    CodingAgent::Codex,
                    &screen,
                    ComposerSource::Member,
                    ComposerPhase::Admission,
                    None,
                );
                assert_eq!(
                    result.notification().map(|d| d.complete),
                    complete,
                    "{name}"
                );
                assert!(
                    result.insertion("sample", LiteralFraming::Plain).is_none(),
                    "{name}"
                );
            }
        }

        #[test]
        fn native_punctuation_joins_only_at_a_wrap_boundary() {
            let mut rows = vec![String::new(); 44];
            rows[43] = codex_footer();
            for (left, padding, complete) in [
                ("[cafleet #1] 2026-12-", 95, true),
                ("[cafleet #1] 2026-12-", 0, false),
                ("[cafleet #1] 2026-12", 95, false),
            ] {
                let right = format!("18T01:10:51{}", "x".repeat(padding));
                rows[40] = format!("\x1b[1m›\x1b[0m {left}");
                rows[41] = format!("  {right}");
                let cursor = (41, right.len() as u16 + 2);
                let screen = replay(&rows, 44, 0, Some(cursor), Some(true));
                let result = inspect(
                    CodingAgent::Codex,
                    &screen,
                    ComposerSource::Member,
                    ComposerPhase::PreSubmit,
                    Some(&format!("{left}{right}")),
                );
                assert_eq!(
                    result.comparison == CompareOutcome::Complete,
                    complete,
                    "{left}/{padding}"
                );
            }

            let codex_left = r#"[cafleet #4 from #2] resume your work if something was running | body: ward.","inspect_argv":"#;
            let codex_middle = r#"["cafleet","permission","inspect","1","--event-id","1","--from-member-id","1","--json","--database-url","sqlite:////private/"#;
            let codex_right = r#"tmp/v1ziva5se/db"]}} [3/3]"#;
            let claude_left = "[cafleet #4 from #2] resume your work if something was running | body: -bound CAFleet response command, or give that complete";
            let claude_middle = r#"command to the user. Inspect the native result and continuation afterward.","inspect_argv":["cafleet","permission","inspect""#;
            let claude_right = r#","1","--event-id","1","--from-member-id","1","--json","--database-url","sqlite:////private/tmp/vde8tliic/db"]}} [3/3]"#;
            let rail = "─".repeat(129);
            for (backend, top, cursor, body, literal) in [
                (
                    CodingAgent::Codex,
                    39,
                    (42, 28),
                    format!(
                        "\x1b[38;2;128;128;128m{rail}\n\x1b[0;1m›\x1b[0m {codex_left}\n  {codex_middle}\n  {codex_right}\n\x1b[38;2;128;128;128m{rail}\n\x1b[39m  \x1b[38;2;246;226;183mGPT-6-Luna default fast\x1b[39m\n\n"
                    ),
                    format!("{codex_left}{codex_middle}{codex_right}"),
                ),
                (
                    CodingAgent::Claude,
                    40,
                    (43, 119),
                    format!(
                        "\x1b[?25l\x1b[38;5;244m{rail}\n\x1b[39m❯\u{a0}{claude_left}\n  {claude_middle}\n  {claude_right}\x1b[7m \x1b[0m\n\x1b[38;5;244m{rail}\n\x1b[39m  \x1b[38;5;248m⏸ manual mode on\x1b[39m\n"
                    ),
                    format!("{claude_left} {claude_middle}{claude_right}"),
                ),
            ] {
                let screen = TerminalState::replay_rows(
                    &ScreenCapture {
                        rows: 46,
                        cols: 129,
                        cursor: Some(cursor),
                        alternate_screen: Some(true),
                        body: format!("{}{body}", "\n".repeat(top)),
                    },
                    0..46,
                )
                .unwrap();
                let result = inspect(
                    backend,
                    &screen,
                    ComposerSource::Director(backend.native_director_pty()),
                    ComposerPhase::PreSubmit,
                    None,
                );
                assert_eq!(
                    result.compare_notification(&literal),
                    CompareOutcome::Complete,
                    "{backend:?}"
                );
                assert_eq!(
                    result.compare_notification(&format!("{literal}x")),
                    CompareOutcome::Partial,
                    "{backend:?}"
                );
                assert_eq!(
                    result.compare_notification(&literal.replace("inspect", "inspectx")),
                    CompareOutcome::Contradicts,
                    "{backend:?}"
                );
            }
        }

        #[test]
        fn codex_notification_comparison_requires_proven_width_and_suffix() {
            let backend = CodingAgent::Codex;
            let header = "[cafleet #42 from #2] resume your work if something was running | body: ";
            let first = format!("{header}{}", "x".repeat(117 - header.len()));
            let literal = format!("{first}z");
            let mut rows = vec![String::new(); 44];
            rows[40] = format!("\x1b[1m›\x1b[0m {first}");
            rows[43] = codex_footer();
            let plain = format!("  {:<117}", "z");
            let cases = [
                (
                    "full width",
                    120,
                    Some((41, 3)),
                    plain.clone(),
                    CompareOutcome::Complete,
                ),
                (
                    "unproven width",
                    119,
                    None,
                    plain.clone(),
                    CompareOutcome::Unreadable,
                ),
                (
                    "scroll gutter",
                    120,
                    Some((41, 3)),
                    format!("{plain}\x1b[2m↓\x1b[0m"),
                    CompareOutcome::Partial,
                ),
                (
                    "uncertain suffix",
                    120,
                    Some((40, 119)),
                    format!("  z\x1b[31m{}\x1b[0;7m \x1b[0m", " ".repeat(116)),
                    CompareOutcome::Unreadable,
                ),
            ];
            for (name, painted, cursor, row, expected) in cases {
                rows[41] = row;
                let source = if cursor.is_some() {
                    ComposerSource::Member
                } else {
                    ComposerSource::Director(backend.native_director_pty())
                };
                let screen = replay(&rows, 44, 0, cursor, Some(true));
                assert_eq!(screen.painted_cols, painted, "{name}");
                let result = inspect(backend, &screen, source, ComposerPhase::PreSubmit, None);
                assert_eq!(result.compare_notification(&literal), expected, "{name}");
            }
        }

        #[test]
        fn codex_painted_suffix_blocks_admission_and_clearance() {
            let agent = CodingAgent::Codex;
            let mut rows = vec![String::new(); 44];
            rows[43] = codex_footer();
            for (suffix, empty) in [("", true), ("\x1b[7m \x1b[0m", false)] {
                rows[41] =
                    format!("\x1b[1m›\x1b[0m \x1b[2mAsk Codex to do anything\x1b[0m{suffix}");
                let screen = replay(&rows, 44, 0, None, None);
                let source = ComposerSource::Director(agent.native_director_pty());
                let admission = inspect(agent, &screen, source, ComposerPhase::Admission, None);
                assert_eq!(
                    admission.observation.kind == ObservationKind::ComposerEmpty,
                    empty,
                    "{suffix:?}"
                );
                let result = inspect(
                    agent,
                    &screen,
                    source,
                    ComposerPhase::Verify,
                    Some("delivered"),
                );
                assert_eq!(
                    matches!(
                        result.occupancy,
                        ComposerOccupancy::Empty | ComposerOccupancy::Suggestion
                    ) || result.structural_bare_clear(),
                    empty,
                    "{suffix:?}"
                );
            }
        }

        #[test]
        fn codex_wrapped_title_and_borders_require_matching_styles() {
            let rail = "─".repeat(120);
            let mut rows = vec![String::new(); 40];
            rows[34] = format!("\x1b[38;5;244m{rail}\x1b[0m");
            rows[35] = "\x1b[1m›\x1b[0m \x1b[2mAsk Codex to do anything\x1b[0m".into();
            rows[37] = concat!(
                "  \x1b[38;2;246;226;183mgpt-5.4-mini default\x1b[39m · ",
                "\x1b[38;2;171;223;167m/private/tmp/xxxxxxxxxxxxxx/workspace\x1b[39m · ",
                "\x1b[38;2;148;226;213m[cafleet #1 from #2] resume your work if something was\x1b[39m"
            ).into();
            rows[39] = codex_footer();
            for (name, border, tail, eligible) in [
                ("matching", 244, 148, true),
                ("border", 245, 148, false),
                ("title", 244, 149, false),
            ] {
                rows[36] = format!("\x1b[38;5;{border}m{rail}\x1b[0m");
                rows[38] = format!("  \x1b[38;2;{tail};226;213mrunn…\x1b[39m");
                let screen = replay(&rows, 40, 0, Some((35, 2)), Some(true));
                let result = inspect(
                    CodingAgent::Codex,
                    &screen,
                    ComposerSource::Member,
                    ComposerPhase::Admission,
                    None,
                );
                assert_eq!(
                    result.insertion("sample", LiteralFraming::Plain).is_some(),
                    eligible,
                    "{name}"
                );
            }
        }

        #[test]
        fn codex_empty_editor_requires_compatible_known_screen_mode() {
            let mut rows = vec![String::new(); 44];
            rows[41] = "\x1b[1m›\x1b[0m \x1b[2mAsk Codex to do anything\x1b[0m".into();
            rows[43] = codex_footer();
            for (name, cursor, alternate, empty) in [
                ("tmux alternate", Some((41, 2)), Some(true), true),
                ("herdr has no screen mode", None, None, true),
                ("tmux primary", Some((41, 2)), Some(false), false),
            ] {
                let screen = replay(&rows, 44, 0, cursor, alternate);
                let result = observe(CodingAgent::Codex, &screen, None);
                assert_eq!(
                    result.kind == ObservationKind::ComposerEmpty,
                    empty,
                    "{name}"
                );
            }
        }

        #[test]
        fn codex_distinguishes_a_quote_from_a_focused_partial_approval() {
            let mut rows = vec![String::new(); 44];
            rows[35] = "  Would you like to run the following command?".into();
            rows[41] = "\x1b[1m›\x1b[0m \x1b[2mAsk Codex to do anything\x1b[0m".into();
            rows[43] = codex_footer();
            for (line, expected) in [
                (
                    "• The above text is an example.",
                    ObservationKind::ComposerEmpty,
                ),
                (
                    "\x1b[1m›\x1b[0m 1. Yes, proceed (y)",
                    ObservationKind::Interaction(InteractionClass::UnknownInteraction),
                ),
            ] {
                rows[37] = line.into();
                let screen = replay(&rows, 44, 0, Some((41, 2)), Some(true));
                assert_eq!(
                    observe(CodingAgent::Codex, &screen, None).kind,
                    expected,
                    "{line}"
                );
            }
        }

        #[test]
        fn director_shell_prefixes_cannot_prove_a_staged_chat_literal() {
            let literal = "staged chat preview";
            let complete = [CodingAgent::Claude, CodingAgent::Codex].map(|backend| {
                let mut rows = vec![String::new(); 44];
                let top = 41;
                match backend {
                    CodingAgent::Claude => {
                        claude_frame(&mut rows, top, true, literal);
                        rows[usize::from(top)] = format!("!\u{a0}{literal}");
                    }
                    CodingAgent::Codex => {
                        rows[usize::from(top)] = format!("\x1b[1m!\x1b[0m {literal}");
                        rows[43] = codex_footer();
                    }
                    _ => unreachable!("this case paints Claude or Codex"),
                }
                let screen = replay(&rows, 44, 0, Some((top, 2)), Some(true));
                let result = observe(backend, &screen, Some(literal));
                result.comparison == Some(CompareOutcome::Complete)
            });
            assert_eq!(complete, [false; 2], "Claude and Codex");
        }

        #[test]
        fn codex_goal_queue_holds_admission_and_requires_a_styled_key_for_staged_text() {
            let literal = "review the changes";
            let queue = "  tab to queue message";
            let width = 119 - queue.len();
            let goal = "Goal achieved (1.2K tokens)";
            let mut rows = vec![String::new(); 44];
            for styled in [true, false] {
                let key = if styled { "\x1b[1mtab\x1b[0m" } else { "tab" };
                rows[43] = format!("  {key} to queue message{goal:>width$} ");
                rows[41] = "\x1b[1m›\x1b[0m \x1b[2mAsk Codex to do anything\x1b[0m".into();
                let initial = replay(&rows, 44, 36, Some((41, 2)), Some(true));
                let agent = CodingAgent::Codex;
                assert_ne!(
                    observe(agent, &initial, None).kind,
                    ObservationKind::ComposerEmpty,
                    "styled={styled}"
                );
                rows[41] = format!("\x1b[1m›\x1b[0m {literal}");
                let staged = replay(&rows, 44, 36, Some((41, 20)), Some(true));
                let result = observe(agent, &staged, Some(literal));
                assert_eq!(
                    result.comparison == Some(CompareOutcome::Complete),
                    styled,
                    "styled={styled}"
                );
            }
        }

        #[test]
        fn codex_prompt_lookalike_outside_the_editor_cannot_supply_the_literal() {
            let literal = "review the changes";
            let mut rows = vec![String::new(); 44];
            rows[34] = format!("\x1b[1m›\x1b[0m {literal}");
            rows[36] = "• Earlier reply".into();
            rows[41] = "\x1b[1m›\x1b[0m operator draft".into();
            rows[43] = codex_footer();
            for (mux, cursor, alternate) in
                [("tmux", Some((41, 16)), Some(true)), ("herdr", None, None)]
            {
                let screen = replay(&rows, 44, 0, cursor, alternate);
                let result = observe(CodingAgent::Codex, &screen, Some(literal));
                assert_eq!(result.region, editable(41, 42), "{mux}");
                assert_eq!(
                    result.comparison,
                    Some(CompareOutcome::Contradicts),
                    "{mux}"
                );
            }
        }

        #[test]
        fn codex_continuation_cursor_keeps_blank_interior_rows_in_full_and_suffix_reads() {
            let mut rows = vec![String::new(); 60];
            rows[2] = "Earlier transcript".into();
            rows[53] = "\x1b[1m›\x1b[0m first line".into();
            rows[55] = "  last line".into();
            rows[57] = "  GPT-6.2-Sol medium · Context 100% left · /tmp/test · 0.170.0 · 01a221aa-0c23-7462-8564-".into();
            rows[58] = "  fa66b445400e".into();
            rows[59] = format!("{:94}⚠ 1 warning · \x1b[1mf2\x1b[0m to view", "");
            for start in [0, 15] {
                let screen = replay(&rows, 60, start, Some((55, 11)), Some(true));
                let result = observe(CodingAgent::Codex, &screen, Some("first line\n\nlast line"));
                assert_eq!(result.kind, ObservationKind::ComposerText, "start={start}");
                assert_eq!(result.region, editable(53, 56), "start={start}");
                assert_eq!(
                    result.comparison,
                    Some(CompareOutcome::Complete),
                    "start={start}"
                );
            }
            let clipped = replay(&rows, 60, 54, Some((55, 11)), Some(true));
            let result = observe(
                CodingAgent::Codex,
                &clipped,
                Some("first line\n\nlast line"),
            );
            assert_ne!(result.comparison, Some(CompareOutcome::Complete));
        }

        #[test]
        fn codex_blank_status_slot_cannot_hide_a_possible_trailing_edit_row() {
            let mut rows = vec![String::new(); 44];
            rows[40] = "\x1b[1m›\x1b[0m draft".into();
            rows[43] = codex_footer();
            for (source, cursor, mode) in [
                ("tmux cursor at the prompt", Some((40, 2)), Some(true)),
                ("herdr without a cursor", None, None),
            ] {
                let screen = replay(&rows, 44, 0, cursor, mode);
                let result = observe(CodingAgent::Codex, &screen, Some("draft"));
                assert_ne!(result.kind, ObservationKind::ComposerEmpty, "{source}");
                assert_ne!(
                    result.comparison,
                    Some(CompareOutcome::Complete),
                    "{source}"
                );
            }
        }

        #[test]
        fn codex_scroll_evidence_comes_from_the_dim_right_gutter() {
            let mut rows = vec![String::new(); 44];
            rows[43] = codex_footer();
            for (name, row, literal, expected) in [
                (
                    "arrow in text",
                    "\x1b[1m›\x1b[0m move ↑".into(),
                    "move ↑",
                    CompareOutcome::Complete,
                ),
                (
                    "arrow in gutter",
                    format!("\x1b[1m›\x1b[0m move{:113}\x1b[2m↑\x1b[0m", ""),
                    "move",
                    CompareOutcome::Partial,
                ),
            ] {
                rows[41] = row;
                let screen = replay(&rows, 44, 0, Some((41, 6)), Some(true));
                let result = observe(CodingAgent::Codex, &screen, Some(literal));
                assert_eq!(result.comparison, Some(expected), "{name}");
            }
        }

        #[test]
        fn opencode_compact_idle_requires_measured_width_and_relative_footer_styles() {
            let gutter = "239;108;108";
            let white = "255;255;255";
            let secondary = "128;128;128";
            for (name, cols, agent, model, empty) in [
                ("compact", 57, gutter, white, true),
                ("wider", 58, gutter, white, false),
                ("foreign agent", 57, white, white, false),
                ("unstyled model", 57, gutter, secondary, false),
            ] {
                let mut terminal = TerminalState::new(TerminalSize { rows: 46, cols }).unwrap();
                let padding = " ".repeat(usize::from(cols) - 1);
                let editor = format!("\x1b[38;2;{gutter}m┃\x1b[38;2;{white}m{padding}\x1b[0m");
                let footer = format!(
                    "\x1b[38;2;{agent}mcafleet-ask\x1b[38;2;{secondary}m · \
                     \x1b[38;2;{model}mCF275\x1b[38;2;{secondary}m · 11.0K (1%) · OpenCode Go\x1b[0m"
                );
                terminal
                    .feed(format!("\x1b[18;1H{editor}\x1b[20;1H{footer}\x1b[18;3H").as_bytes())
                    .unwrap();
                let result = Detector::new(CodingAgent::Opencode, None)
                    .observe(&terminal.snapshot())
                    .unwrap();
                assert_eq!(
                    result.kind == ObservationKind::ComposerEmpty && result.verified_noninteraction,
                    empty,
                    "{name}"
                );
            }
        }

        #[test]
        fn opencode_empty_editor_requires_matching_padding_across_the_row() {
            let mut rows = vec![String::new(); 44];
            let padding = "\x1b[38;2;255;255;255m";
            rows[8] = format!("{padding}{:120}\x1b[0m", "");
            rows[10] = rows[8].clone();
            rows[11] = "\x1b[38;2;92;156;245mBuild\x1b[38;2;128;128;128m · \
                        \x1b[38;2;238;238;238mGPT-6 Luna\x1b[38;2;128;128;128m · \
                        11.9K (1%) · OpenCode Go · \x1b[38;2;238;238;238mctrl+p\
                        \x1b[38;2;128;128;128m menu\x1b[0m"
                .into();
            for (name, cells, empty) in [
                ("full", " ".repeat(118), true),
                ("missing", String::new(), false),
                (
                    "typed",
                    format!("\x1b[38;2;238;238;238m    {padding}{:114}", ""),
                    false,
                ),
            ] {
                rows[9] = format!("\x1b[38;2;92;156;245m┃{padding} {cells}\x1b[0m");
                let screen = replay(&rows, 44, 0, Some((9, 2)), Some(false));
                let result = observe(CodingAgent::Opencode, &screen, None);
                assert_eq!(
                    result.kind == ObservationKind::ComposerEmpty,
                    empty,
                    "{name}"
                );
            }
        }

        #[test]
        fn opencode_warmed_editor_rejects_a_hard_split_despite_a_valid_status_change() {
            let fixture = "opencode-2.4.5-director-preview-after-turn-tmux-120-1";
            let screen = replay_as_captured(
                fixture,
                |rows| {
                    rows[15] = "┃ check the test results".into();
                    rows[16] = "┃ before the handoff".into();
                    rows[18] = rows[18].replacen("Build", "Plan ", 1);
                },
                Some((16, 20)),
            );
            let result = observe(
                CodingAgent::Opencode,
                &screen,
                Some("check the test results before the handoff"),
            );
            assert_eq!(result.kind, ObservationKind::ComposerText);
            assert_eq!(result.region, editable(15, 17));
            assert_eq!(result.comparison, Some(CompareOutcome::Contradicts));
        }

        #[test]
        fn opencode_compact_busy_footer_requires_complete_styled_control_and_chat_fields() {
            let mut rows = vec![String::new(); 50];
            let literal = "check the test results";
            rows[45] = "\x1b[38;2;255;255;255m".into();
            rows[46] = format!(
                "\x1b[38;2;92;156;245m┃\x1b[38;2;255;255;255m \x1b[38;2;238;238;238m{literal}\x1b[0m"
            );
            for (name, queue, mode, complete) in [
                ("pending", "ctrl+x q", "Build", true),
                ("clipped control", "ctrl+x", "Build", false),
                ("shell", "ctrl+x q", "Shell", false),
            ] {
                rows[48] = format!(
                    "\x1b[38;2;55;90;139m🯦\x1b[38;2;255;255;255m \x1b[38;2;238;238;238mesc stop\
                     \x1b[38;2;128;128;128m · \x1b[38;2;238;238;238m{queue}\
                     \x1b[38;2;128;128;128m 1 pending · \x1b[38;2;92;156;245m{mode}\
                     \x1b[38;2;128;128;128m · \x1b[38;2;238;238;238mSeaglass Alpha Free\x1b[0m"
                );
                let screen = replay(&rows, 50, 0, Some((46, 23)), Some(false));
                let result = observe(CodingAgent::Opencode, &screen, Some(literal));
                assert_eq!(
                    result.comparison == Some(CompareOutcome::Complete),
                    complete,
                    "{name}: {:?}",
                    result.kind
                );
                if complete {
                    assert_eq!(result.region, editable(46, 47), "{name}");
                }
            }
        }

        #[test]
        fn cursor_free_director_selects_the_lower_draft_and_holds_admission() {
            let agent = CodingAgent::Codex;
            let detector = Detector::new(agent, None);
            let pty = agent.native_director_pty();
            let mut rows = vec![String::new(); 44];
            rows[0] = "x".repeat(120);
            rows[30] = "\x1b[1m›\x1b[0m \x1b[2mAsk Codex to do anything\x1b[0m".into();
            let idle = replay(&rows, 44, 0, None, None);
            let raw = |screen| detector.observe_director(screen, pty.rule_ids()).unwrap();
            assert_eq!(raw(&idle).kind, ObservationKind::ComposerEmpty);
            rows[41] = "\x1b[1m›\x1b[0m draft".into();
            rows[43] = codex_footer();
            let screen = replay(&rows, 44, 0, None, None);
            let selected = raw(&screen);
            assert_eq!(selected.kind, ObservationKind::ComposerText);
            assert_eq!(selected.matched_region.unwrap().top, 41);
            let live = observe(agent, &screen, None);
            assert_eq!(live.kind, ObservationKind::ComposerText);
            assert_eq!(live.region, editable(41, 42));
        }
    }

    use super::test_support::*;
    use super::*;
    use crate::coding_agent::terminal::test_support::bundled_fixture_value;
    use crate::coding_agent::test_support::{PermissionScenario, RULE, SYNTHETIC_VERSION};
    use crate::runtime::TerminalState;

    const PERMISSION: ObservationKind =
        ObservationKind::Interaction(InteractionClass::PermissionRequest);

    #[test]
    fn claude_auto_check_requires_the_exact_explanation_and_unambiguous_choices() {
        let detector = Detector::new(CodingAgent::Claude, None);
        let cases = [
            (38, " This command requires approval"),
            (41, "   No"),
            (42, " ❯ Yes"),
            (42, "   Yes, always"),
            (43, "   Always allow"),
        ];
        for (row, replacement) in cases {
            let screen = replay_fixture_value(
                bundled_fixture_value("claude-2.1.346-auto-check-no-tmux-130"),
                |rows| rows[row] = replacement.into(),
                true,
                None,
            );
            assert_eq!(
                detector.observe(&screen).unwrap().kind,
                ObservationKind::Unknown,
                "{replacement}"
            );
        }
    }

    const READ_OUTSIDE: &str = "claude-2.1.309-read-outside-permission-1";
    const READ_OUTSIDE_RULE: &str = "claude-read-outside-permission";
    const AUTO_IDLE: &str = "claude-2.1.337-composer-259-tmux-member-warm-120";

    #[test]
    fn bundled_claude_read_outside_dialog_outside_a_live_region_or_on_the_idle_composer_is_no_request()
     {
        let permission = ObservationKind::Interaction(InteractionClass::PermissionRequest);
        let dialog = &bundled_fixture_value(READ_OUTSIDE)["lines"]
            .as_array()
            .unwrap()[16..=33];
        let quoted = observe_bundled(
            CodingAgent::Claude,
            "2.1.337",
            &replay_fixture_value(
                bundled_fixture_value(AUTO_IDLE),
                |lines| {
                    for (offset, row) in dialog.iter().enumerate() {
                        lines[12 + offset] = row.as_str().unwrap().to_owned();
                    }
                },
                true,
                None,
            ),
        );
        assert_ne!(quoted.kind, permission, "dialog quoted above the composer");
        assert_ne!(quoted.rule_id, READ_OUTSIDE_RULE);
        assert_eq!(quoted.kind, ObservationKind::ComposerEmpty);
        assert!(quoted.fingerprint.is_none());

        let cursor_outside = observe_bundled(
            CodingAgent::Claude,
            "2.1.309",
            &replay_fixture_value(
                bundled_fixture_value(READ_OUTSIDE),
                |_| {},
                true,
                Some((2, 0)),
            ),
        );
        assert_ne!(
            cursor_outside.rule_id, READ_OUTSIDE_RULE,
            "the cursor lies outside the dialog region"
        );
    }

    fn wrapped_request(change: impl FnOnce(&mut Vec<String>)) -> ScreenObservation {
        let screen = replay_as_captured("claude-2.1.302-wrapped-permission-1", change, None);
        observe_bundled(CodingAgent::Claude, "2.1.302", &screen)
    }

    #[test]
    fn claude_rewrap_changes_identity_but_padding_preserves_it() {
        let original = wrapped_request(|_| {});
        let padded = wrapped_request(|rows| rows[23].push_str("   "));
        let rewrapped = wrapped_request(|rows| {
            rows[22] = " /tmp/cafleet-194/claude-wrap-cells-001/".into();
            rows[23] = " permission-probe allow".into();
        });
        for (observed, operation) in [
            (
                &original,
                "/tmp/cafleet-194/claude-wrap-cells-001/permission-\nprobe allow",
            ),
            (
                &rewrapped,
                "/tmp/cafleet-194/claude-wrap-cells-001/\npermission-probe allow",
            ),
        ] {
            assert_eq!(observed.kind, PERMISSION, "{operation}");
            assert_eq!(observed.raw_evidence["operation"], operation, "{operation}");
            assert_eq!(observed.raw_evidence["operation_rows"], 2, "{operation}");
            assert!(observed.fingerprint.is_some(), "{operation}");
        }
        assert!(original.fingerprint == padded.fingerprint);
        assert!(original.fingerprint != rewrapped.fingerprint);
    }

    #[test]
    fn claude_request_requires_a_unique_heading_within_24_rows() {
        let duplicate = wrapped_request(|rows| rows[26] = " Bash command".into());
        assert_ne!(duplicate.kind, PERMISSION);
        for (height, accepted) in [(24, true), (25, false)] {
            let observed = wrapped_request(|rows| {
                let extra = height - 19;
                rows.drain(..extra);
                for _ in 0..extra {
                    rows.insert(26 - extra, String::new());
                }
            });
            assert_eq!(observed.kind == PERMISSION, accepted, "height={height}");
        }
    }

    const APPROVAL: &str = "codex-0.163.0-on-request-permission-1";

    #[test]
    fn codex_accepts_a_pending_wrap_cursor_on_the_closing_row() {
        let size = fixture_size(APPROVAL);
        let mut terminal = TerminalState::new(size).unwrap();
        terminal.feed(b"\x1b[?1049h").unwrap();
        for (row, line) in fixture_lines(APPROVAL).iter().enumerate() {
            terminal
                .feed(format!("\x1b[{};1H{line}", row + 1).as_bytes())
                .unwrap();
        }
        let screen = terminal.snapshot();
        assert_eq!(screen.cursor, Some((size.rows - 1, size.cols)));
        let detector = Detector::new(CodingAgent::Codex, None);
        let observed = detector.observe(&screen).unwrap();
        assert_eq!(observed.kind, PERMISSION);
        let captured = replay_as_captured(APPROVAL, |_| {}, None);
        assert!(observed.fingerprint == detector.observe(&captured).unwrap().fingerprint);
    }

    #[test]
    fn codex_refuses_a_primary_copy_or_a_persistent_only_choice() {
        let approval = bundled_fixture_value(APPROVAL);
        let primary = replay_fixture_value(approval, |_| {}, false, None);
        let persistent = replay_as_captured(
            APPROVAL,
            |rows| {
                rows[31].clear();
                rows[33].clear();
            },
            None,
        );
        let detector = Detector::new(CodingAgent::Codex, None);
        for (case, screen) in [("primary", primary), ("persistent only", persistent)] {
            assert_ne!(
                detector.observe(&screen).unwrap().kind,
                PERMISSION,
                "{case}"
            );
        }
    }

    #[test]
    fn permission_inspection_answer_matches_have_no_debug_or_serialized_representation() {
        assert_not_impl!(AnswerMatch: std::fmt::Debug, serde::Serialize);
    }

    #[test]
    fn semantic_fingerprint_supports_comparison_without_debug_or_serialization() {
        fn comparable<T: Clone + Eq>() {}
        comparable::<SemanticFingerprint>();
        assert_not_impl!(SemanticFingerprint: std::fmt::Debug, serde::Serialize);
    }

    #[test]
    fn panel_clipping_requires_a_shared_column_and_a_background_change() {
        for (case, column, style, clipped) in [
            ("aligned", 45, "\x1b[48;5;235m", true),
            ("misaligned", 46, "\x1b[48;5;235m", false),
            ("same background", 45, "\x1b[2m", false),
        ] {
            let bytes = format!("\x1b[1;45H{style}│ panel\x1b[0m\x1b[2;{column}H{style}│ panel");
            let screen = screen_of(bytes.as_bytes());
            let clips = panel_clips(&screen, '│');
            let rows = clipped_logical_lines(&screen, &clips).unwrap();
            assert_eq!(rows[0].text.contains("panel"), !clipped, "{case}");
            assert_eq!(rows[1].text.contains("panel"), !clipped, "{case}");
        }
    }

    fn allow_match(backend: CodingAgent, screen: &ScreenSnapshot) -> AnswerMatch {
        let detector = Detector::new(backend, None);
        let observation = detector.observe(screen).unwrap();
        let plan = detector
            .answer_plans(&observation.rule_id)
            .into_iter()
            .find(|plan| plan.choice_id() == "allow-once")
            .unwrap();
        detector.match_answer(screen, &plan).unwrap().unwrap()
    }

    fn assert_focus_move(old: AnswerMatch, new: AnswerMatch) {
        assert_ne!(old.focused_choice_id(), new.focused_choice_id());
        assert_eq!(old.focus_capture(), new.focus_capture());
        assert_ne!(old.focus(), new.focus());
        assert!(old.semantic() == new.semantic());
        assert_eq!(old.choices(), new.choices());
        assert!(!old.same_request(&new));
    }

    #[test]
    fn claude_marker_move_changes_the_request_but_preserves_its_semantics() {
        let [no, yes] = [
            "claude-2.1.346-auto-check-no-tmux-130",
            "claude-2.1.346-auto-check-yes-tmux-130",
        ]
        .map(|id| allow_match(CodingAgent::Claude, &replay_as_captured(id, |_| {}, None)));
        assert_eq!(no.focused_choice_id(), Some("deny-once"));
        assert_eq!(yes.focused_choice_id(), Some("allow-once"));
        assert_focus_move(no, yes);
    }

    fn opencode_focus(highlights: &[(usize, usize)]) -> AnswerMatch {
        let mut screen = bundled_fixture_value("opencode-2.1.4-allow-pre-stage-1").clone();
        let backgrounds = screen["cell_backgrounds"].as_array_mut().unwrap();
        backgrounds.retain(|run| run["row"] != 21);
        for &(start, end) in highlights {
            backgrounds.push(json!({
                "row": 21, "start_col": start, "end_col": end,
                "bg": {"kind": "indexed", "index": 235}
            }));
        }
        allow_match(CodingAgent::Opencode, &replay_captured_value(&screen))
    }

    #[test]
    fn opencode_focus_requires_a_single_full_label_and_a_majority_background() {
        for (name, highlights) in [
            ("none", &[][..]),
            ("partial", &[(3, 8)]),
            ("both", &[(3, 13), (31, 37)]),
            ("unlisted", &[(16, 28)]),
            ("tied backgrounds", &[(3, 13), (70, 120)]),
        ] {
            assert_eq!(
                opencode_focus(highlights).focused_choice_id(),
                None,
                "{name}"
            );
        }
    }

    #[test]
    fn moving_only_the_background_invalidates_the_previous_request() {
        let allow = opencode_focus(&[(3, 13)]);
        let deny = opencode_focus(&[(31, 37)]);
        assert_eq!(allow.focused_choice_id(), Some("allow-once"));
        assert_eq!(deny.focused_choice_id(), Some("deny-once"));
        assert!(allow.same_request(&opencode_focus(&[(3, 13)])));
        assert_focus_move(allow, deny);
    }

    #[test]
    fn only_equal_priority_conflicting_operations_suppress_actionable_evidence() {
        let detector = Detector::new(CodingAgent::Codex, None);
        let candidate = |id, operation, priority| ObservationMatch {
            id,
            priority,
            operation: Some(operation),
            kind: PERMISSION,
            region: ScreenRegion {
                top: 10,
                bottom: 12,
            },
            excerpt: "request",
            choices: vec!["Allow".into()],
            verified: false,
            continues: None,
        };
        let observe = |priority| {
            detector.reduce_observation(
                &screen_of(b""),
                vec![
                    candidate("first", "other", priority),
                    candidate("second", "write", 100),
                ],
            )
        };
        let conflict = observe(100);
        assert_eq!(
            conflict.kind,
            ObservationKind::Interaction(InteractionClass::UnknownInteraction)
        );
        assert_eq!(conflict.match_evidence, MatchEvidence::Conflicting);
        assert!(conflict.raw_evidence["operation"].is_null());
        assert!(conflict.raw_evidence["choices"].is_null());
        let winner = observe(99);
        assert_eq!(winner.kind, PERMISSION);
        assert_eq!(winner.match_evidence, MatchEvidence::Complete);
        assert_eq!(winner.raw_evidence["operation"], "write");
    }

    #[test]
    fn opencode_clipped_second_command_row_invalidates_the_request() {
        let detector = Detector::new(CodingAgent::Opencode, None);
        for (id, row) in [
            ("opencode-2.1.4-narrow-permission-057-1", 28usize),
            ("opencode-2.1.4-narrow-permission-min-1", 25),
        ] {
            let screen = replay_as_captured(
                id,
                |rows| {
                    assert!(rows[row].contains('█'), "{id}");
                    rows[row] = rows[row].replace('█', "▀");
                },
                None,
            );
            let result = detector.observe(&screen).unwrap();
            assert_ne!(result.kind, PERMISSION, "{id}");
            assert!(result.fingerprint.is_none(), "{id}");
        }
    }

    #[test]
    fn opencode_reject_dialog_with_a_typed_reason_cannot_continue() {
        let detector = Detector::new(CodingAgent::Opencode, None);
        for id in [
            "opencode-2.1.4-narrow-deny-pre-stage-3-057-1",
            "opencode-2.1.4-narrow-deny-pre-stage-3-min-1",
        ] {
            let screen = replay_as_captured(
                id,
                |rows| {
                    let line = rows
                        .iter_mut()
                        .rfind(|line| line.contains("Tell OpenCode"))
                        .unwrap();
                    *line = line.replace("Tell OpenCode what to do differently", "typed reason");
                },
                None,
            );
            let result = detector.observe(&screen).unwrap();
            assert_ne!(result.kind, ObservationKind::PermissionContinuation, "{id}");
            assert!(result.continues_rule_id.is_none(), "{id}");
        }
    }

    #[test]
    fn cursor_free_permission_requires_a_unique_form() {
        let detector = Detector::new(CodingAgent::Codex, Some(SYNTHETIC_VERSION))
            .with_test_behavior(BehaviorOverride::permission(
                PermissionScenario::RequestOnly,
            ));
        let form = lines("write file");
        for copies in [1, 2] {
            let mut rows = Vec::new();
            for _ in 0..copies {
                rows.extend_from_slice(&form);
            }
            let mut screen = terminal(&rows, 80, false).snapshot();
            screen.cursor = None;
            screen.alternate_screen = None;
            assert_eq!(
                detector.observe(&screen).unwrap().rule_id == RULE,
                copies == 1,
                "{copies}"
            );
        }
    }
}
