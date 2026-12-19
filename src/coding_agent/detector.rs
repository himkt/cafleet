use crate::broker::runtime::InteractionClass;
use crate::coding_agent::AnswerPlan;
use crate::coding_agent::CodingAgent;
use crate::coding_agent::catalog::Capture;
use crate::coding_agent::catalog::CompareOutcome;
use crate::coding_agent::catalog::ComposerMode;
use crate::coding_agent::catalog::ComposerOperation;
#[cfg(test)]
use crate::coding_agent::catalog::ComposerText;
use crate::coding_agent::catalog::ComposerTextSpec;
use crate::coding_agent::catalog::CursorRule;
use crate::coding_agent::catalog::DirectorComposerLocator;
use crate::coding_agent::catalog::DirectorPty;
use crate::coding_agent::catalog::EditorTextEvidence;
use crate::coding_agent::catalog::FocusStyle;
use crate::coding_agent::catalog::LiteralFraming;
use crate::coding_agent::catalog::MarginRows;
use crate::coding_agent::catalog::MatcherScope;
use crate::coding_agent::catalog::NotificationDraft;
use crate::coding_agent::catalog::NotificationRows;
use crate::coding_agent::catalog::Profile;
use crate::coding_agent::catalog::ProfileCatalog;
use crate::coding_agent::catalog::Region;
use crate::coding_agent::catalog::Rule;
use crate::coding_agent::catalog::ScreenSelector;
use crate::coding_agent::catalog::SuggestionStyle;
use crate::coding_agent::geometry::Headroom;
use crate::coding_agent::geometry::LiveComposer;
use crate::error::CafleetError;
use crate::error::Result;
use crate::runtime::ScreenSnapshot;
use cafleet_terminal::screen::{Cell, Color};
use serde_json::Value;
use serde_json::json;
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
    pub(super) fn parse(value: &str) -> Result<Self> {
        if let Ok(class) = InteractionClass::try_from(value) {
            return Ok(Self::Interaction(class));
        }
        Ok(match value {
            "permission_continuation" => Self::PermissionContinuation,
            "composer_empty" => Self::ComposerEmpty,
            "composer_text" => Self::ComposerText,
            "unknown" => Self::Unknown,
            _ => return Err(CafleetError::Usage("invalid profile observation".into())),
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
    notification_rows_cap: Option<usize>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct NotificationText {
    pub(crate) text: String,
    pub(crate) complete: bool,
    pub(crate) caret: Option<usize>,
    pub(crate) admission: bool,
    extent: Option<NotificationExtent>,
    rows: Option<NotificationRows>,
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
            rows: None,
        }
    }
}

impl ComposerInspection {
    pub(crate) fn notification(&self) -> Option<&NotificationText> {
        self.notification.as_ref()
    }

    pub(crate) fn insertion(&self, literal: &str, framing: LiteralFraming) -> Option<String> {
        let draft = self.notification().filter(|draft| draft.admission)?;
        let (before, after) = draft
            .text
            .split_at(draft.caret.expect("admission certifies a caret"));
        let leading = if before.is_empty() || before.ends_with('\n') {
            ""
        } else {
            " "
        };
        let trailing = if after.is_empty() || after.starts_with('\n') {
            ""
        } else {
            " "
        };
        let insertion = [leading, literal, trailing].concat();
        let combined = [before, &insertion, after].concat();
        self.live_composer()?
            .fits_visible_insertion(
                &insertion,
                &combined,
                framing,
                Headroom::Zero,
                self.notification_rows_cap,
            )
            .then_some(insertion)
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
    pub(crate) raw_evidence: Value,
    pub(crate) fingerprint: Option<SemanticFingerprint>,
    pub(crate) verified_noninteraction: bool,
    pub(crate) output_seq: u64,
    pub(crate) continues_rule_id: Option<String>,
}
pub(crate) struct Detector {
    backend: CodingAgent,
    version: Option<String>,
    profile: Option<Profile>,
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
struct LogicalLine {
    text: String,
    start: u16,
    end: u16,
    boundaries: Vec<(u16, u16)>,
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
fn clipped_logical_lines(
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
fn panel_clips(screen: &ScreenSnapshot, separator: char) -> BTreeMap<u16, u16> {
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
struct ScreenLines<'a> {
    profile: &'a Profile,
    full: Vec<LogicalLine>,
    clipped: BTreeMap<char, Option<Vec<LogicalLine>>>,
}
impl<'a> ScreenLines<'a> {
    fn new(screen: &ScreenSnapshot, profile: &'a Profile) -> Result<Self> {
        let mut clipped = BTreeMap::new();
        for separator in profile
            .rules
            .iter()
            .filter_map(|rule| rule.region.panel_separator)
        {
            if let std::collections::btree_map::Entry::Vacant(entry) = clipped.entry(separator) {
                let clips = panel_clips(screen, separator);
                entry.insert(if clips.is_empty() {
                    None
                } else {
                    Some(clipped_logical_lines(screen, &clips)?)
                });
            }
        }
        Ok(Self {
            profile,
            full: clipped_logical_lines(screen, &BTreeMap::new())?,
            clipped,
        })
    }
    fn of(&self, rule: &Rule) -> &[LogicalLine] {
        rule.region
            .panel_separator
            .and_then(|separator| self.clipped[&separator].as_deref())
            .unwrap_or(&self.full)
    }
}
struct Matched<'a> {
    rule: &'a Rule,
    region: ScreenRegion,
    operation: Option<String>,
    choices: Vec<String>,
    excerpt: String,
    focuses: BTreeMap<String, String>,
    matcher_lines: BTreeMap<String, usize>,
    label_cells: Vec<(String, Vec<(u16, u16)>)>,
}
fn captured(
    reference: &Capture,
    values: &BTreeMap<String, BTreeMap<String, String>>,
) -> Option<String> {
    values
        .get(&reference.matcher)?
        .get(&reference.name)
        .filter(|s| !s.is_empty())
        .cloned()
}
type Candidate = (usize, usize, ScreenRegion);

/// The profile's `composer.text` rules, in declaration order.
fn composer_text_rules<'a>(profile: &'a Profile, spec: &ComposerTextSpec) -> Vec<&'a Rule> {
    spec.rule_ids
        .iter()
        .map(|id| {
            profile
                .rules
                .iter()
                .find(|rule| &rule.id == id)
                .expect("validated composer text rule")
        })
        .collect()
}

/// The one rule of `rules` matching `screen`, with its region; `None` when no rule or several
/// rules match.
#[cfg(test)]
fn selected_composer_rule<'a>(
    profile: &Profile,
    rules: &[&'a Rule],
    screen: &ScreenSnapshot,
) -> Result<Option<(&'a Rule, ScreenRegion)>> {
    let lines = ScreenLines::new(screen, profile)?;
    let mut regions = rules
        .iter()
        .filter_map(|rule| match_rule(rule, screen, lines.of(rule)).map(|m| (*rule, m.region)));
    Ok(match (regions.next(), regions.next()) {
        (Some(selected), None) => Some(selected),
        _ => None,
    })
}

/// The row after a composer region's last composer row: a `composer_text` region's end-pattern
/// row is not composer text.
fn composer_bottom(rule: &Rule, region: ScreenRegion, screen: &ScreenSnapshot) -> Result<u16> {
    let last_row = typed_row(screen, region.bottom - 1, &[])?;
    Ok(
        if rule.kind == ObservationKind::ComposerText && rule.region.end.is_match(&last_row) {
            region.bottom - 1
        } else {
            region.bottom
        },
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DirectorEditor {
    editable: ScreenRegion,
    clipped: bool,
    layout: ComposerLayout,
    mode: ComposerMode,
}

fn prompt_mode(cell: Cell<'_>) -> ComposerMode {
    if cell.contents() == "!" {
        ComposerMode::Shell
    } else {
        ComposerMode::Chat
    }
}

fn codex_visible_rows_cap(rows: u16) -> u16 {
    // The native cap includes the textarea's two insets.
    let composer_rows = ((u32::from(rows) * 2 / 3) as u16).max(8).min(rows);
    composer_rows.saturating_sub(2)
}

const CODEX_MODAL_TAIL_ROWS: u16 = 24;

struct DirectorRows<'a> {
    screen: &'a ScreenSnapshot,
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

    fn at(&self, row: u16) -> &str {
        &self.text[usize::from(row - self.screen.covered_rows.start)]
    }

    fn range(&self) -> std::ops::Range<u16> {
        self.screen.covered_rows.clone()
    }

    fn whole(&self) -> bool {
        self.range() == (0..self.screen.rows)
    }

    fn cell(&self, row: u16, col: u16) -> Cell<'_> {
        self.screen
            .view()
            .cell(row, col)
            .expect("Director frame coordinates are inside the replay")
    }

    fn cell_at_text(&self, row: u16, needle: &str) -> Option<Cell<'_>> {
        let (before, _) = self.at(row).split_once(needle)?;
        let column = unicode_width::UnicodeWidthStr::width(before);
        self.screen.view().cell(row, u16::try_from(column).ok()?)
    }

    fn text_cells(&self, row: u16, before: &str, text: &str) -> impl Iterator<Item = Cell<'_>> {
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

    fn has_foreground(&self, row: u16, before: &str, text: &str, color: Color) -> bool {
        self.text_cells(row, before, text)
            .all(|cell| cell.fgcolor() == color)
    }

    fn cursor_inside(&self, editable: ScreenRegion) -> bool {
        self.screen.cursor.is_none_or(|(row, col)| {
            (editable.top..editable.bottom).contains(&row) && (2..=self.screen.cols).contains(&col)
        })
    }

    #[cfg(test)]
    fn synthetic_editors(&self, max_rows: u16, box_editor: bool) -> Vec<DirectorEditor> {
        if !self.whole() {
            return Vec::new();
        }
        let (state_line, prefix, footer) = if box_editor {
            (">", "> ", "-- footer")
        } else {
            ("Synthetic state", "Synthetic input: ", "State end")
        };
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

    fn scroll_gutter(&self, row: u16) -> bool {
        self.scroll_arrow(row).is_some()
    }

    fn scroll_arrow(&self, row: u16) -> Option<&str> {
        self.screen
            .painted_cols
            .checked_sub(1)
            .and_then(|col| self.screen.view().cell(row, col))
            .filter(|cell| cell.dim() && matches!(cell.contents(), "↑" | "↓"))
            .map(Cell::contents)
    }

    fn claude_border(&self, row: u16, marker: bool) -> bool {
        let text = self.at(row);
        let width = unicode_width::UnicodeWidthStr::width(text);
        let color = self.cell(row, 0).fgcolor();
        text.starts_with('─')
            && self.claude_border_width(width, color)
            && if marker {
                text.split_once(" ↑ ")
                    .and_then(|(_, rest)| rest.split_once(" more "))
                    .is_some_and(|(count, tail)| {
                        !count.is_empty()
                            && count.bytes().all(|byte| byte.is_ascii_digit())
                            && tail.starts_with('─')
                    })
            } else {
                text.chars().all(|ch| ch == '─')
                    && (0..width as u16).all(|col| self.cell(row, col).fgcolor() == color)
            }
    }

    fn claude_border_width(&self, width: usize, color: Color) -> bool {
        let screen_width = usize::from(self.screen.painted_cols);
        if color == Color::Default {
            width == screen_width
        } else {
            (screen_width.saturating_sub(2)..=screen_width).contains(&width)
        }
    }

    fn claude_opening_border(&self, row: u16) -> bool {
        if self.claude_border(row, false) {
            return true;
        }
        let text = self.at(row);
        let Some((rule, name)) = text
            .strip_suffix(" ─")
            .and_then(|border| border.split_once(' '))
        else {
            return false;
        };
        let color = self.cell(row, 0).fgcolor();
        let width = unicode_width::UnicodeWidthStr::width(text);
        rule.starts_with("──")
            && rule.chars().all(|glyph| glyph == '─')
            && !name.is_empty()
            && name.trim() == name
            && !name.chars().all(|glyph| glyph == '─')
            && self.claude_border_width(width, color)
            && self.has_foreground(row, "", text, color)
    }

    fn claude_prompt(&self, row: u16) -> bool {
        matches!(self.cell(row, 0).contents(), "❯" | "!")
            && self.cell(row, 1).contents() == "\u{a0}"
    }

    fn claude_editors(&self, max_rows: u16) -> Vec<DirectorEditor> {
        let range = self.range();
        range
            .clone()
            .filter_map(|top| {
                let clipped = self.claude_border(top, true);
                if !clipped
                    && !(top > range.start
                        && self.claude_prompt(top)
                        && self.claude_opening_border(top - 1))
                {
                    return None;
                }
                let bottom = (top + 1..range.end.min(top.saturating_add(max_rows)))
                    .find(|&row| self.claude_border(row, false))?;
                if (top + 1..bottom).any(|row| !self.edit_continuation(row)) {
                    return None;
                }
                let opening = if clipped { top } else { top - 1 };
                let border = self.cell(opening, 0).fgcolor();
                if self.cell(bottom, 0).fgcolor() != border
                    || unicode_width::UnicodeWidthStr::width(self.at(opening))
                        != unicode_width::UnicodeWidthStr::width(self.at(bottom))
                    || (border == Color::Default && !self.has_claude_mode_footer(bottom))
                {
                    return None;
                }
                let first_edit = top + u16::from(clipped);
                (first_edit < bottom).then(|| DirectorEditor {
                    editable: ScreenRegion {
                        top: first_edit,
                        bottom,
                    },
                    clipped,
                    layout: ComposerLayout::ClaudeFrame,
                    mode: prompt_mode(self.cell(first_edit, 0)),
                })
            })
            .collect()
    }

    fn has_claude_mode_footer(&self, closure: u16) -> bool {
        let mut hints = (closure + 1..self.range().end).filter(|&row| {
            let line = self.at(row);
            let tail = line
                .strip_prefix("  ⏵⏵ auto mode on (shift+tab to cycle)")
                .or_else(|| line.strip_prefix("  ⏸ manual mode on"))
                .map(|tail| {
                    tail.strip_prefix(" · gh auth login for PR status")
                        .unwrap_or(tail)
                });
            matches!(
                tail,
                Some(
                    "" | " · ← for agents"
                        | " · esc to interrupt"
                        | " · esc to interrupt · ← for agents"
                        | " · ? for shortcuts"
                        | " · ? for shortcuts · ← for agents"
                )
            )
        });
        hints.next().is_some_and(|row| {
            hints.next().is_none()
                && (row + 1..self.range().end).all(|row| {
                    matches!(self.at(row).trim_start_matches(' '), ""
                        | "Update available! Run: mise upgrade claude"
                        | "tmux focus-events off · add 'set -g focus-events on' to ~/.tmux.conf and reattach for focus tracking")
                })
        })
    }

    fn claude_reserved_rows_for(&self, editable: ScreenRegion, source: ComposerSource<'_>) -> u16 {
        let end = match source {
            ComposerSource::Director(_) => self.screen.rows,
            ComposerSource::Member => (editable.bottom + 1..self.range().end)
                .rev()
                .find(|&row| !self.at(row).is_empty())
                .map_or(editable.bottom + 1, |row| row + 1),
        };
        1 + (end - editable.bottom)
    }

    /// A bare Claude Director editor is empty by its prompt glyph's style: always at idle, where
    /// the glyph keeps the default colour and no native signal separates a spaces-only draft, and
    /// during a running turn, where the glyph takes the theme's secondary colour, only while the
    /// native footer row carries the interrupt hint in that same colour, which Claude hides for
    /// any draft.
    pub(crate) fn claude_bare_editor_empty(
        &self,
        editor_row: u16,
        footer_rows: std::ops::Range<u16>,
    ) -> bool {
        let glyph = self.cell(editor_row, 0).fgcolor();
        glyph == Color::Default
            || footer_rows
                .rev()
                .find(|&row| self.claude_native_mode_line(row))
                .is_some_and(|row| self.claude_interrupt_hint(row, glyph))
    }

    fn claude_native_mode_line(&self, row: u16) -> bool {
        let Some(mode) = self.at(row).split(" · ").next() else {
            return false;
        };
        let mode = mode.strip_suffix(" (shift+tab to cycle)").unwrap_or(mode);
        (mode.starts_with("  ⏵⏵ ") || mode.starts_with("  ⏸ ")) && mode.ends_with(" mode on")
    }

    fn claude_interrupt_hint(&self, row: u16, secondary: Color) -> bool {
        const HINT: &str = " · esc to interrupt";
        let text = self.at(row);
        text.match_indices(HINT)
            .find(|(at, _)| {
                let rest = &text[at + HINT.len()..];
                rest.is_empty() || rest.starts_with(" · ")
            })
            .is_some_and(|(at, _)| self.has_foreground(row, &text[..at], HINT, secondary))
    }

    /// The single foreground shared by every cell of `text`, when it is a theme colour.
    fn uniform_foreground(&self, row: u16, before: &str, text: &str) -> Option<Color> {
        let mut cells = self.text_cells(row, before, text);
        let color = cells.next()?.fgcolor();
        (color != Color::Default && cells.all(|cell| cell.fgcolor() == color)).then_some(color)
    }

    fn claude_competing_prompt(&self, edit: ScreenRegion, clipped: bool) -> bool {
        let opening = edit.top - u16::from(clipped);
        self.range().any(|row| {
            !(opening..edit.bottom).contains(&row)
                && (self.claude_prompt(row) || self.claude_border(row, true))
        })
    }

    fn edit_continuation(&self, row: u16) -> bool {
        self.at(row).is_empty() || self.at(row).starts_with("  ")
    }

    fn codex_shortcuts(&self, row: u16) -> bool {
        self.at(row).starts_with("  ← for agents · ? for shortcuts")
            && ["←", "?"]
                .iter()
                .all(|key| self.cell_at_text(row, key).is_some_and(Cell::bold))
    }

    fn codex_warning_footer(&self, row: u16) -> bool {
        self.at(row).contains("⚠ ")
            && self.at(row).contains(" warning")
            && self.at(row).contains("f2 to")
            && self.cell_at_text(row, "f2").is_some_and(Cell::bold)
    }

    fn codex_queue_hint(&self, row: u16) -> Option<bool> {
        let text = self.at(row);
        let key = text.trim_start_matches(' ').split(' ').next();
        if !matches!(key, Some("t" | "ta" | "tab")) {
            return None;
        }
        let tail = text
            .strip_prefix("  tab to queue message")
            .or_else(|| text.strip_prefix("  tab to queue"));
        Some(tail.is_some_and(|tail| {
            let label = tail.trim_start_matches(' ');
            (2..5).all(|col| {
                let key = self.cell(row, col);
                key.bold() && !key.dim() && !key.inverse()
            }) && (tail.is_empty()
                || (label.len() < tail.len()
                    && (label.starts_with("⚠ ") && self.codex_warning_footer(row)
                        || self.codex_right_slot(row, text, label))))
        }))
    }

    fn codex_right_slot(&self, row: u16, text: &str, label: &str) -> bool {
        use unicode_width::UnicodeWidthStr;

        const TOKENS: &str = r"(?:[0-9]+|[0-9]+(?:\.[0-9]{1,2})?[KMBT])";
        static LABEL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            let time = r"(?:[0-9]+[sm]|[0-9]+h(?: [0-9]+m)?|[0-9]+d [0-9]+h [0-9]+m)";
            regex::Regex::new(&format!(
                r"\A(?:Pursuing goal(?: \((?:{time}|{TOKENS} / {TOKENS})\))?|Goal achieved(?: \((?:{time}|{TOKENS} tokens)\))?)\z"
            ))
            .expect("valid Codex goal label grammar")
        });
        static CONTEXT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(&format!(
                r"\A(?:(?:0|[1-9][0-9]?|100)% context left|{TOKENS} used)\z"
            ))
            .expect("valid Codex context usage grammar")
        });
        let Some(inset @ 0..=2) = usize::from(self.screen.painted_cols).checked_sub(text.width())
        else {
            return false;
        };
        let context_inset =
            inset <= 1 || (self.screen.cursor.is_none() && self.screen.alternate_screen.is_none());
        let secondary = self.cell(row, 5).fgcolor();
        let has_style = |before, field, foreground| {
            self.text_cells(row, before, field).all(|cell| {
                cell.fgcolor() == foreground
                    && cell.bgcolor() == Color::Default
                    && !cell.bold()
                    && !cell.dim()
                    && !cell.inverse()
            })
        };
        let slot_start = text.len() - label.len();
        if CONTEXT.is_match(label) {
            return context_inset && has_style(&text[..slot_start], label, secondary);
        }
        let goal = if let Some((goal, context)) = label.split_once(" · ") {
            if !context_inset
                || !CONTEXT.is_match(context)
                || !has_style(
                    &text[..slot_start + goal.len()],
                    &label[goal.len()..],
                    secondary,
                )
            {
                return false;
            }
            goal
        } else {
            if inset > 1 {
                return false;
            }
            label
        };
        LABEL.is_match(goal)
            && self
                .text_cells(row, &text[..slot_start], goal)
                .next()
                .is_some_and(|lead| has_style(&text[..slot_start], goal, lead.fgcolor()))
    }

    fn codex_status_items(&self, row: u16) -> bool {
        self.at(row)
            .strip_prefix("  ")
            .is_some_and(|text| text.split(" · ").any(Self::codex_status_item))
            || self.at(row).contains("% context left")
    }

    fn codex_status_item(item: &str) -> bool {
        item.starts_with("GPT-")
            || item.starts_with("gpt-")
            || item.starts_with("Context ")
            || item.starts_with('/')
            || item.starts_with("~/")
            || item.contains("% context left")
            || item.contains("% used")
            || item.contains(" tokens")
    }

    fn codex_status_continuation(&self, row: u16) -> bool {
        let Some(continued) = self.at(row).strip_prefix("  ") else {
            return false;
        };
        self.at(row - 1).ends_with('·')
            || self.at(row - 1).ends_with('-')
                && continued
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
    }

    fn codex_footer_anchor(&self, row: u16) -> Option<bool> {
        self.codex_queue_hint(row).or_else(|| {
            (self.codex_shortcuts(row) || self.codex_warning_footer(row)).then_some(true)
        })
    }

    fn codex_wrapped_status_title(&self, row: u16) -> bool {
        const SEPARATOR: &str = " · ";
        let next = row + 1;
        if !self.range().contains(&next) || self.codex_footer_anchor(next) != Some(true) {
            return false;
        }
        let previous_row = row - 1;
        let previous = self.at(previous_row);
        let Some((model, remainder)) = previous
            .strip_prefix("  ")
            .and_then(|status| status.split_once(SEPARATOR))
        else {
            return false;
        };
        let Some((path, title)) = remainder.split_once(SEPARATOR) else {
            return false;
        };
        let Some(continued) = self
            .at(row)
            .strip_prefix("  ")
            .filter(|title| !title.is_empty() && !title.starts_with(char::is_whitespace))
        else {
            return false;
        };
        if !(model.starts_with("gpt-") || model.starts_with("GPT-"))
            || !(path.starts_with('/') || path.starts_with("~/"))
            || title.is_empty()
            || Self::codex_status_item(title)
        {
            return false;
        }
        let title_prefix = &previous[..previous.len() - title.len()];
        let status = title_prefix
            .strip_suffix(SEPARATOR)
            .expect("title follows its separator");
        let Some(foreground) = self.uniform_foreground(previous_row, title_prefix, title) else {
            return false;
        };
        self.text_cells(previous_row, status, SEPARATOR)
            .all(|cell| cell.fgcolor() != foreground)
            && self
                .text_cells(previous_row, title_prefix, title)
                .chain(self.text_cells(row, "  ", continued))
                .all(|cell| {
                    cell.fgcolor() == foreground
                        && cell.bgcolor() == Color::Default
                        && !cell.bold()
                        && !cell.dim()
                        && !cell.inverse()
                        && !cell.italic()
                        && !cell.underline()
                })
    }

    fn codex_footer(&self, first: u16, shell_prompt: Option<Cell<'_>>) -> bool {
        let mut items = false;
        let mut anchor = false;
        for row in first..self.range().end {
            if self.at(row).trim_start_matches(' ') == "Shell mode" {
                return items
                    && !anchor
                    && row + 1 == self.range().end
                    && shell_prompt.is_some_and(|prompt| self.codex_shell_footer(row, prompt));
            }
            if items && !anchor && row + 1 == self.range().end && self.at(row).is_empty() {
                break;
            }
            if let Some(verified) = self.codex_footer_anchor(row) {
                if !verified {
                    return false;
                }
                anchor = true;
            } else if !anchor && self.codex_status_items(row) {
                items = true;
            } else if anchor
                || !items
                || row == first
                || !(self.codex_status_continuation(row) || self.codex_wrapped_status_title(row))
            {
                return false;
            }
        }
        shell_prompt.is_none() && (anchor || items)
    }

    fn codex_shell_footer(&self, row: u16, prompt: Cell<'_>) -> bool {
        const LABEL: &str = "Shell mode";
        let text = self.at(row);
        let Some(prefix) = text.strip_suffix(LABEL) else {
            return false;
        };
        let accent = prompt.fgcolor();
        text.len() + 1 == usize::from(self.screen.painted_cols)
            && accent != Color::Default
            && self.text_cells(row, prefix, LABEL).all(|cell| {
                cell.fgcolor() == accent
                    && cell.bgcolor() == Color::Default
                    && !cell.bold()
                    && !cell.dim()
                    && !cell.inverse()
            })
    }

    fn codex_prompt(&self, row: u16) -> bool {
        let prompt = self.cell(row, 0);
        matches!(prompt.contents(), "›" | "!")
            && prompt.bold()
            && !prompt.dim()
            && !prompt.inverse()
            && self.cell(row, 1).contents().trim().is_empty()
    }

    fn codex_editors(&self, rule: &Region, styles: &[SuggestionStyle]) -> Vec<DirectorEditor> {
        if matches!(
            (rule.screen, self.screen.alternate_screen),
            (ScreenSelector::Alternate, Some(false)) | (ScreenSelector::Primary, Some(true))
        ) {
            return Vec::new();
        }
        let range = self.range();
        if range.len() < 3 {
            return Vec::new();
        }
        let shortcuts = range.end - 1;
        let mut closures = (range.start + 1..range.end.saturating_sub(1))
            .filter(|&row| self.at(row).is_empty() && self.codex_footer(row + 1, None))
            .map(|row| (row, false, false))
            .collect::<Vec<_>>();
        if range.len() >= 4 {
            let inset = shortcuts - 2;
            if self.codex_shortcuts(shortcuts)
                && self.at(inset).is_empty()
                && self.at(inset + 1).is_empty()
            {
                closures.push((inset, false, true));
            }
        }
        if self.whole() && self.at(range.end - 1).is_empty() {
            closures.push((range.end - 1, true, false));
        }
        let mut editors = (range.start + 1..range.end)
            .filter(|&top| {
                self.at(top - 1).is_empty()
                    && (self.codex_prompt(top)
                        || (self.scroll_gutter(top)
                            && (self.edit_continuation(top) || self.at(top).starts_with("› "))))
            })
            .flat_map(|top| {
                closures
                    .iter()
                    .copied()
                    .filter_map(move |(bottom, at_edge, blank_status)| {
                        if bottom <= top
                            || bottom - top > rule.max_rows
                            || !(top + 1..bottom).all(|row| self.edit_continuation(row))
                            || (blank_status && self.codex_edit_blank(bottom))
                            || (!blank_status
                                && bottom == top + 2
                                && bottom + 1 == shortcuts
                                && self.codex_shortcuts(shortcuts)
                                && self.at(top + 1).is_empty()
                                && !self.has_distinct_trailing_spaces(
                                    top,
                                    DirectorComposerLocator::CodexEditor,
                                )
                                && self.empty_placeholder(top, styles))
                            || (at_edge
                                && (bottom - top != codex_visible_rows_cap(self.screen.rows)
                                    || !(top..bottom).any(|row| self.scroll_gutter(row))))
                        {
                            return None;
                        }
                        Some(DirectorEditor {
                            editable: ScreenRegion { top, bottom },
                            clipped: at_edge || !self.codex_prompt(top),
                            layout: ComposerLayout::CodexBlankInsets,
                            mode: prompt_mode(self.cell(top, 0)),
                        })
                    })
            })
            .collect::<Vec<_>>();
        for top in range.start + 1..range.end - 1 {
            let Some(opening) = self.codex_rule_color(top - 1) else {
                continue;
            };
            let prompt = self.codex_prompt(top);
            if !prompt && !(self.scroll_gutter(top) && self.edit_continuation(top)) {
                continue;
            }
            let Some(bottom) = (top + 1
                ..range
                    .end
                    .min(top.saturating_add(rule.max_rows).saturating_add(1)))
                .find(|&row| !self.edit_continuation(row))
            else {
                continue;
            };
            let mode = prompt_mode(self.cell(top, 0));
            let shell = (mode == ComposerMode::Shell).then(|| self.cell(top, 0));
            if self.codex_rule_color(bottom) == Some(opening)
                && self.codex_footer(bottom + 1, shell)
            {
                editors.push(DirectorEditor {
                    editable: ScreenRegion { top, bottom },
                    clipped: !prompt,
                    layout: ComposerLayout::CodexHorizontalRules,
                    mode,
                });
            }
        }
        editors
    }

    fn codex_edit_blank(&self, row: u16) -> bool {
        self.scroll_gutter(row) || self.screen.view().row_wrapped(row)
    }

    fn codex_rule_color(&self, row: u16) -> Option<Color> {
        let width = self.screen.painted_cols;
        let first = self.cell(row, 0);
        (width > 0
            && (0..width).all(|col| {
                let cell = self.cell(row, col);
                cell.contents() == "─"
                    && cell.fgcolor() == first.fgcolor()
                    && cell.bgcolor() == first.bgcolor()
                    && cell.bold() == first.bold()
                    && cell.dim() == first.dim()
                    && cell.inverse() == first.inverse()
                    && cell.italic() == first.italic()
                    && cell.underline() == first.underline()
            }))
        .then(|| first.fgcolor())
    }

    fn opencode_editors(&self, max_rows: u16, idle: &Region) -> Vec<DirectorEditor> {
        if !self.whole() || self.screen.alternate_screen == Some(true) {
            return Vec::new();
        }
        let edit = |row| self.at(row) == "┃" || self.at(row).starts_with("┃ ");
        (1..self.range().end.saturating_sub(2))
            .filter(|&top| edit(top) && self.at(top - 1).is_empty())
            .filter_map(|top| {
                let bottom = (top + 1..self.range().end).find(|&row| !edit(row))?;
                let footer = bottom + 1;
                let gutter = self.cell(top, 0).fgcolor();
                if bottom - top > max_rows
                    || !self.range().contains(&footer)
                    || !self.at(bottom).is_empty()
                    || gutter == Color::Default
                    || footer - (bottom - 1) >= idle.max_rows
                    || (top..bottom).any(|row| self.cell(row, 0).fgcolor() != gutter)
                {
                    return None;
                }
                let mode = if self.opencode_mode_line(footer, &idle.end, gutter) {
                    ComposerMode::Chat
                } else if self.opencode_shell_mode(footer) {
                    ComposerMode::Shell
                } else {
                    return None;
                };
                Some(DirectorEditor {
                    editable: ScreenRegion { top, bottom },
                    clipped: false,
                    layout: ComposerLayout::OpencodeMini,
                    mode,
                })
            })
            .collect()
    }

    fn opencode_shell_mode(&self, row: u16) -> bool {
        let text = self.at(row);
        let prefix = if let Some((spinner, after_spinner)) = text.split_once(' ')
            && spinner.chars().count() == 1
            && after_spinner.starts_with("esc interrupt · ")
        {
            &text[..spinner.len() + " esc interrupt · ".len()]
        } else if text.starts_with("Shell · ") {
            "Shell · "
        } else {
            return false;
        };
        let Some(tail) = text[prefix.len()..].strip_prefix("esc normal") else {
            return false;
        };
        if !(tail.is_empty() || tail.starts_with(" · ")) {
            return false;
        }
        let Some(key) = self.uniform_foreground(row, prefix, "esc") else {
            return false;
        };
        self.uniform_foreground(row, &text[..prefix.len() + 3], " normal")
            .is_some_and(|hint| hint != key)
            && (prefix == "Shell · "
                || self.has_foreground(
                    row,
                    &prefix[..prefix.find(' ').expect("spinner separator") + 1],
                    "esc",
                    key,
                ))
    }

    /// Reads the footer through the theme's relative styling, so a palette change
    /// keeps it recognizable: the mode name shares the editor gutter's colour,
    /// every separator and hint shares one secondary colour, and each key
    /// differs from that secondary colour.
    fn opencode_mode_line(&self, row: u16, mode: &regex::Regex, gutter: Color) -> bool {
        const SEPARATOR: &str = " · ";
        const MENU: &str = " · ctrl+p menu";

        let text = self.at(row);
        if !mode.is_match(text) {
            return false;
        }
        let Some((first, _)) = text.split_once(SEPARATOR) else {
            return false;
        };
        let Some(secondary) = self
            .text_cells(row, first, SEPARATOR)
            .next()
            .map(Cell::fgcolor)
        else {
            return false;
        };
        let key = |before: &str, key: &str| {
            let mut cells = self.text_cells(row, before, key);
            cells.next().is_some_and(|lead| {
                let color = lead.fgcolor();
                color != secondary && cells.all(|cell| cell.fgcolor() == color)
            })
        };

        let mut prefix = 0;
        let busy = first.split_once(' ').filter(|(spinner, control)| {
            spinner.chars().count() == 1 && matches!(*control, "esc interrupt" | "esc stop")
        });
        if let Some((spinner, control)) = busy {
            if !key(&text[..spinner.len() + 1], control) {
                return false;
            }
            prefix = first.len() + SEPARATOR.len();
        } else if !text.ends_with(MENU)
            && !self.opencode_compact_idle_footer(row, first, secondary, gutter)
        {
            return false;
        }
        if let Some(pending) = text[prefix..].strip_prefix("ctrl+x q ") {
            let Some((count, _)) = pending.split_once(" pending · ") else {
                return false;
            };
            let hint_start = prefix + "ctrl+x q".len();
            let hint_end = hint_start + 1 + count.len() + " pending · ".len();
            if count.is_empty()
                || count.starts_with('0')
                || !count.bytes().all(|byte| byte.is_ascii_digit())
                || !key(&text[..prefix], "ctrl+x q")
                || !self.has_foreground(
                    row,
                    &text[..hint_start],
                    &text[hint_start..hint_end],
                    secondary,
                )
            {
                return false;
            }
            prefix = hint_end;
        }
        let tail = &text[prefix..];
        let Some((agent, _)) = tail.split_once(SEPARATOR) else {
            return false;
        };
        mode.is_match(tail)
            && gutter != secondary
            && self.has_foreground(row, &text[..prefix], agent, gutter)
            && self.has_foreground(row, &text[..prefix + agent.len()], SEPARATOR, secondary)
            && (!text.ends_with(MENU)
                || (key(&text[..text.len() - "ctrl+p menu".len()], "ctrl+p")
                    && self.has_foreground(
                        row,
                        &text[..text.len() - " menu".len()],
                        " menu",
                        secondary,
                    )))
    }

    fn opencode_compact_idle_footer(
        &self,
        row: u16,
        agent: &str,
        secondary: Color,
        gutter: Color,
    ) -> bool {
        const SEPARATOR: &str = " · ";
        const MEASURED_COMPACT_COLUMNS: u16 = 57;
        static USAGE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"\A[0-9]+(?:\.[0-9]+)?[KMB]? \([0-9]+%\)\z")
                .expect("valid OpenCode usage format")
        });
        if self.screen.painted_cols > MEASURED_COMPACT_COLUMNS {
            return false;
        }
        let text = self.at(row);
        let model_start = agent.len() + SEPARATOR.len();
        let mut fields = text[model_start..].split(SEPARATOR);
        let (Some(model), Some(usage), Some(provider), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return false;
        };
        !model.is_empty()
            && !provider.is_empty()
            && USAGE.is_match(usage)
            && self
                .uniform_foreground(row, &text[..model_start], model)
                .is_some_and(|color| color != secondary && color != gutter)
            && self.has_foreground(
                row,
                &text[..model_start + model.len()],
                &text[model_start + model.len()..],
                secondary,
            )
    }

    fn codex_partial_approval(&self, mut rows: std::ops::Range<u16>) -> bool {
        let bounds = rows.clone();
        rows.any(|choice| {
            let Some(label) = self.at(choice).strip_prefix("› ") else {
                return false;
            };
            if !(label.starts_with("1. Yes, proceed")
                || label.starts_with("2. Yes, and don't ask again")
                || label.starts_with("3. No, and tell Codex what to do differently"))
            {
                return false;
            }
            let focus = self.cell(choice, 0);
            if !focus.inverse() && (!focus.bold() || focus.dim()) {
                return false;
            }
            let first = bounds
                .start
                .max(choice.saturating_sub(CODEX_MODAL_TAIL_ROWS - 1));
            let end = bounds.end.min(choice.saturating_add(CODEX_MODAL_TAIL_ROWS));
            (first..choice)
                .any(|row| self.at(row) == "  Would you like to run the following command?")
                || (choice + 1..end)
                    .any(|row| self.at(row) == "  Press enter to confirm or esc to cancel")
        })
    }

    fn native_menu(&self, locator: DirectorComposerLocator, check_partial_approval: bool) -> bool {
        let mut rows = self.range();
        match locator {
            DirectorComposerLocator::ClaudeFrame => rows.any(|row| {
                self.at(row).starts_with("  ←/→ to adjust · ")
                    && self.at(row).ends_with("Enter to save · Esc to cancel")
            }),
            DirectorComposerLocator::CodexEditor => {
                let bottom_controls = rows.end.saturating_sub(CODEX_MODAL_TAIL_ROWS);
                let first = self.screen.cursor.map_or(rows.start, |(cursor, _)| {
                    bottom_controls.min(cursor.saturating_sub(CODEX_MODAL_TAIL_ROWS - 1))
                });
                let mut controls = rows.start.max(first)..rows.end;
                (check_partial_approval && self.codex_partial_approval(controls.clone()))
                    || controls.any(|row| {
                        let text = self.at(row).trim_start();
                        ((text == "Select Model and Effort"
                            || text.starts_with("Select Reasoning Effort"))
                            && self.cell_at_text(row, "Select").is_some_and(Cell::bold))
                            || (text.starts_with("enter select · esc back")
                                && self.cell_at_text(row, "enter").is_some_and(Cell::bold))
                    })
            }
            DirectorComposerLocator::OpencodeMini => rows.any(|row| {
                matches!(self.at(row).trim(), "Commands" | "Select model")
                    && self
                        .cell_at_text(row, self.at(row).trim())
                        .is_some_and(|cell| cell.bold() && cell.bgcolor() != Color::Default)
            }),
        }
    }

    fn empty_placeholder(&self, row: u16, styles: &[SuggestionStyle]) -> bool {
        (2..self.screen.cols).any(|col| !self.cell(row, col).contents().trim().is_empty())
            && styles
                .iter()
                .any(|&style| suggestion_only(self.screen, row, 2, style))
    }

    /// OpenCode draws its placeholder in the secondary colour of the footer's separators, which
    /// typed text never takes.
    fn opencode_placeholder(&self, row: u16, footer: u16) -> bool {
        let Some((first, _)) = self.at(footer).split_once(" · ") else {
            return false;
        };
        let secondary = self
            .text_cells(footer, first, " · ")
            .next()
            .expect("the footer separator has painted cells")
            .fgcolor();
        let Some(placeholder) = self
            .at(row)
            .strip_prefix("┃ ")
            .filter(|text| !text.trim().is_empty())
        else {
            return false;
        };
        self.has_foreground(row, "┃ ", placeholder, secondary)
    }

    fn opencode_empty_padding(&self, row: u16) -> bool {
        let margin = self.cell(row, 1).fgcolor();
        let mut padding = 2..self.screen.painted_cols;
        !padding.is_empty()
            && padding.all(|column| {
                let cell = self.cell(row, column);
                cell.contents().trim().is_empty() && cell.fgcolor() == margin
            })
    }

    fn has_distinct_trailing_spaces(&self, row: u16, locator: DirectorComposerLocator) -> bool {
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
            crate::coding_agent::catalog::claude_block_cursor(self.screen, row)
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

#[cfg(test)]
fn claude_reserved_rows(
    rule: &Rule,
    region: ScreenRegion,
    screen: &ScreenSnapshot,
) -> Result<Option<u16>> {
    if composer_bottom(rule, region, screen)? == region.bottom {
        return Ok(None);
    }
    for row in (region.bottom..screen.rows).rev() {
        if !typed_row(screen, row, &[])?.is_empty() {
            return Ok(Some(2 + (row + 1 - region.bottom)));
        }
    }
    Ok(Some(2))
}
/// Without a cursor, the live composer is the composer region whose composer rows end lowest on
/// the screen; a composer-shaped region above it belongs to the transcript.
fn retain_live_composer(matched: &mut Vec<Matched<'_>>, screen: &ScreenSnapshot) -> Result<()> {
    let composer = |m: &Matched<'_>| {
        matches!(
            m.rule.kind,
            ObservationKind::ComposerEmpty | ObservationKind::ComposerText
        )
    };
    let bottoms = matched
        .iter()
        .map(|m| {
            composer(m)
                .then(|| composer_bottom(m.rule, m.region, screen))
                .transpose()
        })
        .collect::<Result<Vec<_>>>()?;
    let Some(lowest) = bottoms.iter().flatten().max().copied() else {
        return Ok(());
    };
    let mut bottoms = bottoms.into_iter();
    matched.retain(|_| {
        bottoms
            .next()
            .flatten()
            .is_none_or(|bottom| bottom == lowest)
    });
    Ok(())
}
fn match_rule<'a>(
    rule: &'a Rule,
    screen: &ScreenSnapshot,
    lines: &[LogicalLine],
) -> Option<Matched<'a>> {
    if rule.frame.is_some() && !frame_guard_holds(rule, lines) {
        return None;
    }
    let candidates = qualifying_regions(rule, screen, lines);
    if rule.kind == ObservationKind::ComposerText
        || (rule.kind == ObservationKind::ComposerEmpty && cursor_free(screen))
    {
        return candidates
            .into_iter()
            .rev()
            .find_map(|candidate| extract(rule, lines, candidate));
    }
    if cursor_free(screen) {
        let mut matched = candidates
            .into_iter()
            .filter_map(|candidate| extract(rule, lines, candidate));
        return match (matched.next(), matched.next()) {
            (Some(only), None) => Some(only),
            _ => None,
        };
    }
    match candidates.as_slice() {
        [candidate] => extract(rule, lines, *candidate),
        _ => None,
    }
}
/// A capture without cursor or screen-mode data: cursor conditions read as `any`, the screen
/// selector is ignored and exactly one candidate must satisfy the region matchers.
fn cursor_free(screen: &ScreenSnapshot) -> bool {
    screen.cursor.is_none() || screen.alternate_screen.is_none()
}
fn frame_guard_holds(rule: &Rule, lines: &[LogicalLine]) -> bool {
    let frame = rule.frame.as_ref().expect("guarded rules declare a frame");
    frame
        .require
        .iter()
        .all(|pattern| lines.iter().any(|line| pattern.is_match(&line.text)))
        && !frame
            .reject
            .iter()
            .any(|pattern| lines.iter().any(|line| pattern.is_match(&line.text)))
}
fn qualifying_regions(
    rule: &Rule,
    screen: &ScreenSnapshot,
    lines: &[LogicalLine],
) -> Vec<Candidate> {
    region_candidates(
        &rule.region,
        rule.suggestion,
        rule.kind == ObservationKind::ComposerText,
        screen,
        lines,
    )
}
/// With `first_later_end`, each start row's only candidate ends at the first later row that
/// matches `end_pattern`, as a `composer_text` region does.
fn region_candidates(
    region_rule: &Region,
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
    region_rule: &Region,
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
fn typed_row(screen: &ScreenSnapshot, row: u16, styles: &[SuggestionStyle]) -> Result<String> {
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
/// Removes the trailer, then the margin from the rows `margin_rows` selects, then trailing
/// whitespace; trimming last keeps a whitespace-only margined row a match.
fn displayed_rows(value: &str, capture: &Capture) -> Option<String> {
    value
        .split('\n')
        .enumerate()
        .map(|(index, row)| {
            let row = match &capture.row_trailer {
                Some(trailer) => row
                    .trim_end()
                    .strip_suffix(trailer.as_str())
                    .map_or(row, str::trim_end),
                None => row,
            };
            let margined = index > 0 || capture.margin_rows == MarginRows::All;
            let row = match capture.row_margin.as_deref().filter(|_| margined) {
                Some(margin) => row.strip_prefix(margin)?,
                None => row,
            };
            Some(row.trim_end())
        })
        .collect::<Option<Vec<_>>>()
        .map(|rows| rows.join("\n"))
}
fn extract<'a>(
    rule: &'a Rule,
    lines: &[LogicalLine],
    (start, end, region): Candidate,
) -> Option<Matched<'a>> {
    let selected = &lines[start..=end];
    let line_texts: Vec<_> = selected.iter().map(|line| line.text.as_str()).collect();
    let region_text = line_texts.join("\n");
    let joined = [region_text.as_str()];
    let mut values = BTreeMap::new();
    let mut focuses = BTreeMap::new();
    let mut matcher_lines = BTreeMap::new();
    let mut spans = BTreeMap::new();
    for matcher in &rule.matchers {
        let texts = match matcher.scope {
            MatcherScope::Line => line_texts.as_slice(),
            MatcherScope::Region => &joined,
        };
        let mut matches = texts.iter().enumerate().flat_map(|(line, text)| {
            matcher
                .regex
                .captures_iter(text)
                .map(move |caps| (line, caps))
        });
        let (line_index, captures) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let mut named = BTreeMap::new();
        let mut located = BTreeMap::new();
        for name in matcher.regex.capture_names().flatten() {
            if let Some(value) = captures.name(name) {
                located.insert(name.to_owned(), (line_index, value.start(), value.end()));
                named.insert(name.to_owned(), value.as_str().to_owned());
            }
        }
        let full = &captures[0];
        focuses.insert(
            matcher.id.clone(),
            serde_json::to_string(&(&matcher.id, full, &named)).expect("focus strings serialize"),
        );
        if matcher.scope == MatcherScope::Line {
            spans.insert(matcher.id.clone(), located);
            matcher_lines.insert(matcher.id.clone(), line_index);
        }
        values.insert(matcher.id.clone(), named);
    }
    let label_cells = rule
        .choices
        .iter()
        .filter_map(|choice| {
            let &(line, start, end) = spans.get(&choice.label.matcher)?.get(&choice.label.name)?;
            let boundaries = &selected[line].boundaries;
            let mut cells = boundaries[start..end].to_vec();
            cells.dedup();
            Some((choice.id.clone(), cells))
        })
        .collect();
    let operation = match &rule.operation {
        Some(reference) => {
            let value = captured(reference, &values)?;
            let plain = reference.row_margin.is_none() && reference.row_trailer.is_none();
            Some(if plain {
                value
            } else {
                displayed_rows(&value, reference)?
            })
        }
        None => None,
    };
    let choices = rule
        .choices
        .iter()
        .map(|choice| captured(&choice.label, &values))
        .collect::<Option<Vec<_>>>()?;
    Some(Matched {
        rule,
        region,
        operation,
        choices,
        excerpt: region_text,
        focuses,
        matcher_lines,
        label_cells,
    })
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
fn background_focus(screen: &ScreenSnapshot, matched: &Matched) -> Option<String> {
    let mut focused = Vec::new();
    for (choice, cells) in &matched.label_cells {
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
        [choice] => Some((*choice).clone()),
        _ => None,
    }
}
/// The line of each choice label: the marker moves between these lines, so they stay equal while
/// only the focus moves and change when the choice rows' layout does.
fn marker_layout(rule: &Rule, matched: &Matched) -> String {
    let lines = rule
        .choices
        .iter()
        .map(|choice| (&choice.id, matched.matcher_lines.get(&choice.label.matcher)))
        .collect::<Vec<_>>();
    serde_json::to_string(&lines).expect("focus strings serialize")
}
/// The focused choice is the one choice whose label matcher matched the focus matcher's row.
fn marker_focus(rule: &Rule, matched: &Matched, focus_matcher: &str) -> Option<String> {
    let focus_line = matched.matcher_lines.get(focus_matcher)?;
    let focused = rule
        .choices
        .iter()
        .filter(|choice| matched.matcher_lines.get(&choice.label.matcher) == Some(focus_line))
        .collect::<Vec<_>>();
    match focused.as_slice() {
        [choice] => Some(choice.id.clone()),
        _ => None,
    }
}
fn answer_match(
    screen: &ScreenSnapshot,
    observed: &ScreenObservation,
    rule: &Rule,
    matched: &Matched<'_>,
    plan: &AnswerPlan,
) -> AnswerMatch {
    let style = rule
        .matchers
        .iter()
        .find(|matcher| matcher.id == plan.focus_matcher_id())
        .expect("validated focus matcher")
        .focus_style;
    let capture = match style {
        Some(FocusStyle::Marker) => marker_layout(rule, matched),
        _ => matched
            .focuses
            .get(plan.focus_matcher_id())
            .expect("validated focus matcher")
            .clone(),
    };
    let focused_choice = match style {
        Some(FocusStyle::Background) => background_focus(screen, matched),
        Some(FocusStyle::Marker) => marker_focus(rule, matched, plan.focus_matcher_id()),
        None => None,
    };
    let focus = if style.is_some() {
        serde_json::to_string(&(&capture, &focused_choice)).expect("focus strings serialize")
    } else {
        capture.clone()
    };
    let choice_index = rule
        .choices
        .iter()
        .position(|choice| choice.id == plan.choice_id())
        .expect("validated answer choice");
    AnswerMatch {
        choice_label: matched.choices[choice_index].clone(),
        plan: plan.clone(),
        semantic: observed
            .fingerprint
            .clone()
            .expect("complete interaction fingerprint"),
        choices: matched.choices.clone(),
        focus,
        focus_capture: capture,
        focused_choice,
        output_seq: screen.screen_seq,
    }
}
/// `base` with the fields every matched rule records: its id, operation and excerpt.
fn evidence(base: &Value, rule: &Rule, operation: Option<&str>, excerpt: &str) -> Value {
    let mut evidence = base.clone();
    evidence["rule_id"] = json!(rule.id);
    evidence["operation"] = json!(operation);
    evidence["operation_rows"] = json!(operation.map(|text| text.split('\n').count()));
    evidence["excerpt"] = json!(excerpt);
    evidence
}
impl Detector {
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
        let lines = self.screen_lines(screen)?;
        let locator = match context.source {
            ComposerSource::Member => match self.backend {
                CodingAgent::Claude => DirectorComposerLocator::ClaudeFrame,
                CodingAgent::Codex => DirectorComposerLocator::CodexEditor,
                CodingAgent::Opencode => DirectorComposerLocator::OpencodeMini,
            },
            ComposerSource::Director(delivery) => delivery.composer_locator(),
        };
        let mut inspection = ComposerInspection {
            observation: self.observe_lines(screen, lines.as_ref(), |_, rule| {
                rule.continuation.is_some() || matches!(rule.kind, ObservationKind::Interaction(_))
            })?,
            editor: None,
            occupancy: ComposerOccupancy::Unknown,
            guard: ComposerGuard::Clear,
            comparison: CompareOutcome::Unreadable,
            reason: Some(ComposerReason::UnsupportedLayout),
            cursor_known: screen.cursor.is_some(),
            structural_bare_clear: false,
            notification: None,
            notification_rows_cap: None,
        };
        if inspection.observation.kind != ObservationKind::Unknown
            || inspection.observation.match_evidence == MatchEvidence::Conflicting
        {
            inspection.guard = ComposerGuard::Interaction;
            inspection.reason = None;
        }
        let Some(lines) = &lines else {
            return Ok(inspection);
        };
        let profile = lines.profile;
        let Some(spec) = &profile.composer_text else {
            return Ok(inspection);
        };
        if screen.painted_cols < 2 || screen.covered_rows.is_empty() {
            return Ok(inspection);
        }
        let selected = |rule: &Rule| match context.source {
            ComposerSource::Member => true,
            ComposerSource::Director(delivery) => delivery.rule_ids().contains(&rule.id),
        };
        let rules = composer_text_rules(profile, spec);
        let text_rules = rules
            .into_iter()
            .filter(|rule| rule.kind == ObservationKind::ComposerText && selected(rule))
            .collect::<Vec<_>>();
        let [rule] = text_rules.as_slice() else {
            return Ok(inspection);
        };
        let idle_selected = |rule: &Rule| {
            rule.kind == ObservationKind::ComposerEmpty
                && match context.source {
                    ComposerSource::Member => profile
                        .composer
                        .as_ref()
                        .is_some_and(|composer| composer.rules.contains(&rule.id)),
                    ComposerSource::Director(_) => selected(rule),
                }
        };
        let styles = profile
            .rules
            .iter()
            .filter(|rule| idle_selected(rule))
            .filter_map(|rule| rule.suggestion)
            .collect::<Vec<_>>();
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
            DirectorComposerLocator::ClaudeFrame => rows.claude_editors(rule.region.max_rows),
            DirectorComposerLocator::CodexEditor => rows.codex_editors(&rule.region, &styles),
            DirectorComposerLocator::OpencodeMini => profile
                .rules
                .iter()
                .find(|rule| idle_selected(rule))
                .map(|idle| rows.opencode_editors(rule.region.max_rows, &idle.region))
                .unwrap_or_default(),
        };
        #[cfg(test)]
        let candidates = match (context.source, rule.id.as_str()) {
            (
                ComposerSource::Member,
                crate::coding_agent::catalog::test_support::SYNTHETIC_TEXT_RULE,
            ) => rows.synthetic_editors(rule.region.max_rows, false),
            (ComposerSource::Member, "box-text")
                if profile
                    .rules
                    .iter()
                    .any(|rule| rule.id == "box-empty" && idle_selected(rule)) =>
            {
                rows.synthetic_editors(rule.region.max_rows, true)
            }
            _ => candidates,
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
            && (rows.empty_placeholder(editable.top, &styles)
                || (locator == DirectorComposerLocator::OpencodeMini
                    && rows.opencode_placeholder(editable.top, editable.bottom + 1)));
        let suggestion = clear_can_be_observed
            && (native_suggestion
                || (layout.is_synthetic()
                    && matches!(rows.at(editable.top), "Synthetic state" | ">")));
        let idle = (bare_clear || suggestion)
            .then(|| self.observe_lines(screen, Some(lines), |_, rule| idle_selected(rule)))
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

        let live = profile
            .composer_geometry(&rule.id)
            .map(|geometry| LiveComposer {
                rows: screen.rows,
                cols: context.fit_cols,
                geometry,
                wrap: spec.wrap_of(rule),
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
            rule_id: rule.id.clone(),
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
            && screen.cursor.is_some()
            && rows.cursor_inside(editable);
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
                rows: None,
            });
        }
        if let Some(live) = &editor.live
            && inspection.occupancy == ComposerOccupancy::Draft
            && (editor.mode == ComposerMode::Chat || comparing_shell)
            && let Some(text) = spec.read_editor(
                rule,
                screen,
                editor.editable,
                &live.geometry,
                EditorTextEvidence {
                    clipped: editor.clipped,
                    scrolled: editor.scrolled,
                    mode: editor.mode,
                    layout: editor.layout,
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
                    text,
                    complete,
                    caret,
                    rows,
                }) = text.into_notification_draft()
                && match text.chars().find(|ch| !ch.is_whitespace()) {
                    Some('/' | '!') => false,
                    Some(_) => true,
                    None => complete && !text.is_empty(),
                }
            {
                inspection.notification = Some(NotificationText {
                    text,
                    complete,
                    caret,
                    admission: !queue_hint && complete && caret.is_some(),
                    extent: Some(extent),
                    rows: Some(rows),
                });
            }
        }

        if inspection.guard == ComposerGuard::Clear {
            match inspection.occupancy {
                ComposerOccupancy::Empty | ComposerOccupancy::Suggestion => {
                    if let Some(idle) = idle {
                        inspection.observation = idle;
                    } else {
                        inspection.observation.rule_id = editor.rule_id.clone();
                        inspection.observation.raw_evidence["rule_id"] = json!(editor.rule_id);
                    }
                    inspection.observation.kind = ObservationKind::ComposerEmpty;
                    inspection.observation.match_evidence = MatchEvidence::Complete;
                    inspection.observation.matched_region = Some(editable);
                    inspection.observation.verified_noninteraction = true;
                }
                ComposerOccupancy::Draft => {
                    inspection.observation.kind = ObservationKind::ComposerText;
                    inspection.observation.rule_id = editor.rule_id.clone();
                    inspection.observation.raw_evidence["rule_id"] = json!(editor.rule_id);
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
        self.profile
            .as_ref()
            .expect("a matched request has a selected profile")
            .answer_plans(request)
    }

    pub(crate) fn composer_minimum(&self) -> Option<(u16, u16)> {
        let geometry = self.profile.as_ref()?.composer_geometry.as_ref()?;
        Some((geometry.min_rows, geometry.min_columns))
    }

    /// Matches every plan whose request `observed` (this detector's observation of `screen`)
    /// completes, building the screen's lines and the matched request rule once.
    pub(crate) fn match_answers(
        &self,
        screen: &ScreenSnapshot,
        observed: &ScreenObservation,
        plans: &[AnswerPlan],
    ) -> Result<Vec<AnswerMatch>> {
        let Some(profile) = &self.profile else {
            return Ok(Vec::new());
        };
        let applies = |plan: &AnswerPlan| {
            let capability = plan.capability();
            debug_assert!(
                capability.backend() == self.backend
                    && observed.rule_id == capability.request_rule_id(),
                "answer plans come from the observed request rule of this detector's profile"
            );
            observed.match_evidence == MatchEvidence::Complete
        };
        let applicable = plans
            .iter()
            .filter(|plan| applies(plan))
            .collect::<Vec<_>>();
        if applicable.is_empty() {
            return Ok(Vec::new());
        }
        let rule = profile
            .rules
            .iter()
            .find(|r| r.id == observed.rule_id)
            .expect("selected compiled request rule");
        let lines = ScreenLines::new(screen, profile)?;
        let Some(matched) = match_rule(rule, screen, lines.of(rule)) else {
            return Ok(Vec::new());
        };
        Ok(applicable
            .into_iter()
            .map(|plan| answer_match(screen, observed, rule, &matched, plan))
            .collect())
    }
    pub(crate) fn new(
        catalog: &ProfileCatalog,
        backend: CodingAgent,
        version: Option<&str>,
    ) -> Self {
        Self {
            backend,
            version: version.map(str::to_owned),
            profile: catalog.profile(backend).cloned(),
        }
    }
    /// The composer text of `screen`: the one `composer.text` rule matching the screen bounds
    /// the rows, read with the profile's prefixes after dropping suggestion-styled cells; `None`
    /// when no rule or several rules match, or the first row lacks the first prefix.
    #[cfg(test)]
    pub(crate) fn composer_text(&self, screen: &ScreenSnapshot) -> Result<Option<ComposerText>> {
        let Some(profile) = &self.profile else {
            return Ok(None);
        };
        let Some(spec) = &profile.composer_text else {
            return Ok(None);
        };
        let rules = composer_text_rules(profile, spec);
        let Some((rule, region)) = selected_composer_rule(profile, &rules, screen)? else {
            return Ok(None);
        };
        let text_bottom = composer_bottom(rule, region, screen)?;
        let styles = rules
            .iter()
            .filter_map(|rule| rule.suggestion)
            .collect::<Vec<_>>();
        let rows = (region.top..text_bottom)
            .map(|row| typed_row(screen, row, &styles))
            .collect::<Result<Vec<_>>>()?;
        let window = profile
            .composer_geometry(&rule.id)
            .map(|geometry| geometry.visible_text_rows(screen.rows, Headroom::Zero));
        let codex = self.backend == CodingAgent::Codex && rule.id == "codex-composer-text";
        let can_mark_scroll = |index| {
            if !codex {
                return true;
            }
            let row = region.top + u16::try_from(index).expect("text rows fit in u16");
            screen
                .painted_cols
                .checked_sub(1)
                .and_then(|column| screen.view().cell(row, column))
                .is_some_and(|cell| cell.dim() && matches!(cell.contents(), "↑" | "↓"))
        };
        Ok(spec.read(
            rule,
            region,
            &rows,
            text_bottom == screen.rows,
            window,
            can_mark_scroll,
        ))
    }
    /// The live size of `screen` and the effective geometry of the one `composer.text` rule
    /// matching it; `None` when the profile reads no composer text or declares no geometry, or
    /// when no rule or several rules match.
    #[cfg(test)]
    pub(crate) fn composer_geometry(
        &self,
        screen: &ScreenSnapshot,
    ) -> Result<Option<LiveComposer>> {
        let Some(profile) = &self.profile else {
            return Ok(None);
        };
        let Some(spec) = &profile.composer_text else {
            return Ok(None);
        };
        let rules = composer_text_rules(profile, spec);
        let Some((rule, region)) = selected_composer_rule(profile, &rules, screen)? else {
            return Ok(None);
        };
        let Some(geometry) = profile.composer_geometry(&rule.id) else {
            return Ok(None);
        };
        let measured_reserved_rows = match self.backend {
            CodingAgent::Claude => claude_reserved_rows(rule, region, screen)?,
            _ => None,
        };
        Ok(Some(LiveComposer {
            rows: screen.rows,
            cols: screen.cols,
            geometry,
            wrap: spec.wrap_of(rule),
            measured_reserved_rows,
            // Claude can wrap an ellipsis that lands in the last measured text column.
            wrap_margin_columns: u16::from(self.backend == CodingAgent::Claude),
            visible_rows_cap: (self.backend == CodingAgent::Codex
                && rule.id == "codex-composer-text")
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
        let mut inspection = self.inspect_composer(
            screen,
            ComposerContext {
                source: ComposerSource::Member,
                phase: ComposerPhase::Admission,
                operation: ComposerOperation::Prompt,
                fit_cols: screen.cols,
                expected: None,
            },
        )?;
        if self.profile.as_ref().is_some_and(|profile| {
            profile.composer.is_some() && profile.submissions.iter().any(Option::is_some)
        }) || inspection.guard == ComposerGuard::Menu
        {
            return Ok(inspection);
        }
        inspection.observation = self.observe_member_rules(screen)?;
        Ok(inspection)
    }

    fn observe_member_rules(&self, screen: &ScreenSnapshot) -> Result<ScreenObservation> {
        self.observe_where(screen, |profile, rule| {
            rule.continuation.is_some()
                || [profile.detection.as_ref(), profile.composer.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|cap| cap.rules.contains(&rule.id))
        })
    }

    /// Observes a Director screen over `composer_rules` plus every interaction rule.
    #[cfg(test)]
    pub(crate) fn observe_director(
        &self,
        screen: &ScreenSnapshot,
        composer_rules: &[String],
    ) -> Result<ScreenObservation> {
        self.observe_where(screen, |_, rule| {
            rule.continuation.is_some()
                || matches!(rule.kind, ObservationKind::Interaction(_))
                || composer_rules.contains(&rule.id)
        })
    }
    fn screen_lines(&self, screen: &ScreenSnapshot) -> Result<Option<ScreenLines<'_>>> {
        self.profile
            .as_ref()
            .map(|profile| ScreenLines::new(screen, profile))
            .transpose()
    }
    fn observe_where(
        &self,
        screen: &ScreenSnapshot,
        selected: impl Fn(&Profile, &Rule) -> bool,
    ) -> Result<ScreenObservation> {
        self.observe_lines(screen, self.screen_lines(screen)?.as_ref(), selected)
    }
    fn observe_lines(
        &self,
        screen: &ScreenSnapshot,
        lines: Option<&ScreenLines<'_>>,
        selected: impl Fn(&Profile, &Rule) -> bool,
    ) -> Result<ScreenObservation> {
        let mut observation = ScreenObservation {
            kind: ObservationKind::Unknown,
            rule_id: "unmatched-screen".into(),
            match_evidence: MatchEvidence::Absent,
            matched_region: None,
            raw_evidence: json!({"backend":self.backend.name(),"native_version":self.version,"rule_id":"unmatched-screen","screen_seq":screen.screen_seq,"operation":null,"operation_rows":null,"choices":null,"excerpt":null,"truncated":false}),
            fingerprint: None,
            verified_noninteraction: false,
            output_seq: screen.screen_seq,
            continues_rule_id: None,
        };
        let Some(lines) = lines else {
            return Ok(observation);
        };
        let profile = lines.profile;
        let mut matched = profile
            .rules
            .iter()
            .filter(|rule| selected(profile, rule))
            .filter_map(|rule| match_rule(rule, screen, lines.of(rule)))
            .collect::<Vec<_>>();
        if cursor_free(screen) {
            retain_live_composer(&mut matched, screen)?;
        }
        let Some(priority) = matched.iter().map(|m| m.rule.priority).max() else {
            return Ok(observation);
        };
        matched.retain(|m| m.rule.priority == priority);
        matched.sort_by(|a, b| a.rule.id.cmp(&b.rule.id));
        let mut parts = matched
            .iter()
            .map(|m| (m.rule.kind.name(), m.operation.clone(), m.choices.clone()))
            .collect::<Vec<SemanticPart>>();
        parts.sort();
        parts.dedup();
        let conflict = parts.len() > 1;
        let best = &matched[0];
        observation.kind = if conflict {
            if matched
                .iter()
                .any(|m| matches!(m.rule.kind, ObservationKind::Interaction(_)))
            {
                ObservationKind::Interaction(InteractionClass::UnknownInteraction)
            } else {
                ObservationKind::Unknown
            }
        } else {
            best.rule.kind
        };
        observation.rule_id = best.rule.id.clone();
        observation.match_evidence = if conflict {
            MatchEvidence::Conflicting
        } else {
            MatchEvidence::Complete
        };
        observation.matched_region = Some(best.region);
        observation.verified_noninteraction = !conflict && best.rule.verified;
        if observation.kind == ObservationKind::PermissionContinuation {
            observation.continues_rule_id = best
                .rule
                .continuation
                .as_ref()
                .map(|continuation| continuation.rule_id.clone());
        }
        let operation = if conflict {
            None
        } else {
            best.operation.as_deref()
        };
        observation.raw_evidence = evidence(
            &observation.raw_evidence,
            best.rule,
            operation,
            &best.excerpt,
        );
        observation.raw_evidence["choices"] = if conflict {
            Value::Null
        } else {
            json!(best.choices)
        };
        if matches!(
            observation.kind,
            ObservationKind::Interaction(_) | ObservationKind::PermissionContinuation
        ) {
            observation.fingerprint = Some(SemanticFingerprint { parts });
        }
        Ok(observation)
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::coding_agent::catalog::test_support::VERSION;
    use crate::coding_agent::catalog::test_support::bundled_fixture_value;
    use crate::coding_agent::catalog::test_support::simple_definition;
    use crate::coding_agent::catalog::test_support::synthetic_definitions;
    use crate::coding_agent::detector::*;
    use crate::runtime::TerminalSize;
    use crate::runtime::TerminalState;

    impl Detector {
        /// The id of the one `composer.text` rule `screen` selects, or `None` when none or
        /// several match.
        pub(crate) fn selected_composer_text_rule(
            &self,
            screen: &ScreenSnapshot,
        ) -> Result<Option<String>> {
            let Some(profile) = &self.profile else {
                return Ok(None);
            };
            let Some(spec) = &profile.composer_text else {
                return Ok(None);
            };
            let rules = composer_text_rules(profile, spec);
            Ok(selected_composer_rule(profile, &rules, screen)?.map(|(rule, _)| rule.id.clone()))
        }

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
        Detector::new(ProfileCatalog::bundled(), backend, Some(version))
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

    /// Claude rules read either screen, so a primary-screen replay is the same live screen.
    pub(crate) fn assert_primary_matches_alternate(
        case: &str,
        primary: &ScreenObservation,
        alternate: &ScreenObservation,
    ) {
        assert_eq!(primary.kind, alternate.kind, "{case}");
        assert_eq!(primary.rule_id, alternate.rule_id, "{case}");
        assert_eq!(primary.match_evidence, alternate.match_evidence, "{case}");
        assert_eq!(
            primary.verified_noninteraction, alternate.verified_noninteraction,
            "{case}"
        );
        for field in ["operation", "operation_rows", "choices"] {
            assert_eq!(
                primary.raw_evidence[field], alternate.raw_evidence[field],
                "{case}: {field}"
            );
        }
        assert!(primary.fingerprint == alternate.fingerprint, "{case}");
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

    pub(crate) fn observation(definition: &Value, screen: &ScreenSnapshot) -> ScreenObservation {
        let catalog = crate::coding_agent::catalog::test_support::load(definition).unwrap();
        Detector::new(&catalog, CodingAgent::Codex, Some(VERSION))
            .observe_member_rules(screen)
            .unwrap()
    }

    pub(crate) fn permission(operation: &str) -> ScreenObservation {
        observation(
            &synthetic_definitions(),
            &terminal(&lines(operation), 80, false).snapshot(),
        )
    }
    pub(crate) fn state_observation(kind: &str, verified: bool) -> ScreenObservation {
        observation(
            &simple_definition(kind, verified),
            &terminal(&["Synthetic state".into(), "State end".into()], 80, false).snapshot(),
        )
    }
}

#[cfg(test)]
mod tests {
    mod native_conformance {
        use std::collections::{BTreeMap, BTreeSet};
        use std::sync::LazyLock;

        use serde_json::Value;

        use super::super::{
            ComposerContext, ComposerInspection, ComposerPhase, ComposerSource, Detector,
            ExpectedComposer, ObservationKind, ScreenLines, ScreenObservation, match_rule,
        };
        use crate::coding_agent::CodingAgent;
        use crate::coding_agent::catalog::test_support::{
            bundled_files, composer_text_value, expected_observation,
            expected_observation_difference, parse_bundled_text, validate_geometry_fixtures,
            validate_geometry_matrix, validate_pre_submit_fixtures, validate_provenance,
            verify_bundled_screen,
        };
        use crate::coding_agent::catalog::{ComposerOperation, LiteralFraming, ProfileCatalog};
        use crate::coding_agent::detector::test_support::{
            fixture_alternate, fixture_cursor, replay_captured_value, replay_fixture_value,
        };
        use crate::runtime::ScreenSnapshot;

        const SPEC: &str = include_str!("../../SPEC.md");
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

        fn section<'a>(document: &'a str, heading: &str) -> &'a str {
            let start = document
                .lines()
                .find(|line| *line == heading)
                .unwrap_or_else(|| panic!("SPEC section {heading}"));
            let body = document.split_once(start).unwrap().1;
            let level = heading.bytes().take_while(|&byte| byte == b'#').count();
            body.split_inclusive('\n')
                .scan(0, |length, line| {
                    let hashes = line.bytes().take_while(|&byte| byte == b'#').count();
                    if (1..=level).contains(&hashes) && line.as_bytes().get(hashes) == Some(&b' ') {
                        return None;
                    }
                    *length += line.len();
                    Some(*length)
                })
                .last()
                .map(|length| &body[..length])
                .expect("SPEC sections contain a body")
        }

        fn table_rows<'a>(section: &'a str, header: &str) -> Vec<&'a str> {
            section
                .match_indices(header)
                .flat_map(|(index, _)| {
                    section[index..]
                        .lines()
                        .skip(2)
                        .take_while(|line| line.starts_with("| "))
                })
                .collect()
        }

        fn cells(row: &str) -> impl Iterator<Item = &str> {
            row.trim_matches('|').split(" | ").map(str::trim)
        }

        fn code(cell: &str) -> &str {
            cell.split_once('`').unwrap().1.split_once('`').unwrap().0
        }

        fn behavior(backend: CodingAgent) -> &'static str {
            let heading = format!("###### {} observations and answers", backend.name());
            let heading = SPEC
                .lines()
                .find(|line| line.eq_ignore_ascii_case(&heading))
                .expect("each backend has a SPEC observation table");
            section(SPEC, heading)
        }

        fn citation_subjects(backend: CodingAgent) -> BTreeMap<String, bool> {
            let behavior = behavior(backend);
            let mut subjects = BTreeMap::new();
            for row in table_rows(behavior, "| Rule ID | Observation and priority |") {
                let mut cells = cells(row);
                let rule = code(cells.next().unwrap());
                let kind = code(cells.next().unwrap());
                assert!(
                    subjects
                        .insert(format!("rule/{rule}"), kind == "permission_continuation")
                        .is_none(),
                    "duplicate SPEC rule {rule}",
                );
                if matches!(
                    kind,
                    "permission_request" | "permission_continuation" | "question"
                ) {
                    subjects.insert("detection".into(), true);
                }
                if matches!(kind, "composer_empty" | "composer_text") {
                    subjects.insert("composer".into(), true);
                }
            }
            for row in table_rows(behavior, "| Request rule ID | Answer rule ID |") {
                let answer = code(cells(row).nth(1).unwrap());
                assert!(subjects.insert(format!("answer/{answer}"), true).is_none());
            }
            let member_plans =
                table_rows(SPEC, "| Backend | Member framing | Plain prompt limit |");
            if member_plans.iter().any(|row| {
                cells(row)
                    .next()
                    .unwrap()
                    .eq_ignore_ascii_case(backend.name())
            }) {
                subjects.insert("submission/prompt".into(), true);
                subjects.insert("submission/exec".into(), true);
            }
            let frontends = section(SPEC, "##### PTY delivery requirement");
            if table_rows(frontends, "| Backend | Supported Director frontend |")
                .iter()
                .any(|row| code(cells(row).next().unwrap()) == backend.name())
            {
                subjects.insert("director_pty".into(), true);
            }
            assert!(!subjects.is_empty(), "{} has SPEC behavior", backend.name());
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
                    if !subjects.contains_key(subject) {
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

        fn measured_baseline(files: &[(CodingAgent, Value)]) -> Value {
            let mut legacy = bundled_files().clone();
            for (backend, file) in files {
                let entry = &mut legacy[backend.name()];
                entry["screens"] = file["screens"].clone();
                let profile = &mut entry["profile"];
                let citations = &file["citations"];
                for rule in profile["rules"].as_array_mut().unwrap() {
                    let subject = format!("rule/{}", rule["id"].as_str().unwrap());
                    let rule = rule.as_object_mut().unwrap();
                    rule.remove("fixture_ids");
                    if let Some(ids) = citations.get(subject) {
                        rule.insert("fixture_ids".into(), ids.clone());
                    }
                }
                let capabilities = &mut profile["capabilities"];
                for capability in ["detection", "composer", "director_pty"] {
                    if let Some(ids) = citations.get(capability) {
                        capabilities[capability]["fixture_ids"] = ids.clone();
                    }
                }
                for operation in ["prompt", "exec"] {
                    if let Some(ids) = citations.get(format!("submission/{operation}")) {
                        capabilities["composer"]["submission"][operation]["fixture_ids"] =
                            ids.clone();
                    }
                }
                for answer in capabilities["answers"].as_array_mut().unwrap() {
                    let subject = format!("answer/{}", answer["answer_rule_id"].as_str().unwrap());
                    answer["fixture_ids"] = citations[subject].clone();
                }
            }
            legacy
        }

        #[test]
        fn migrated_screens_replay_every_recorded_entry_point() {
            let catalog = ProfileCatalog::bundled();
            for (backend, file) in CORPUS.iter() {
                for (id, screen) in file["screens"].as_object().unwrap() {
                    let context = format!("{} / {id}", backend.name());
                    verify_bundled_screen(screen)
                        .unwrap_or_else(|error| panic!("{context}: {error}"));
                    let actual = expected_observation(catalog, *backend, screen)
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
            validate_citations(&CORPUS).unwrap();
            let baseline = measured_baseline(&CORPUS);
            let catalog = ProfileCatalog::bundled();
            validate_provenance(&baseline).unwrap();
            validate_pre_submit_fixtures(&baseline, catalog).unwrap();
            validate_geometry_fixtures(&baseline, catalog).unwrap();
            validate_geometry_matrix(&baseline, catalog).unwrap();
        }

        #[test]
        fn declared_answers_preserve_staged_bytes_and_cite_each_gate() {
            let catalog = ProfileCatalog::bundled();
            for (backend, file) in CORPUS.iter() {
                let detector = Detector::new(catalog, *backend, None);
                for row in table_rows(behavior(*backend), "| Request rule ID | Answer rule ID |") {
                    let mut cells = cells(row);
                    let request = code(cells.next().unwrap());
                    let answer = code(cells.next().unwrap());
                    let choice = code(cells.next().unwrap());
                    let stages = cells.next().unwrap().split(", ").collect::<Vec<_>>();
                    let plan = detector
                        .answer_plans(request)
                        .into_iter()
                        .find(|plan| plan.capability().answer_rule_id() == answer)
                        .unwrap_or_else(|| panic!("{} / {answer}: missing plan", backend.name()));
                    assert_eq!(plan.choice_id(), choice, "{answer}");
                    assert_eq!(plan.stages().len(), stages.len(), "{answer}");
                    let citations = file["citations"][format!("answer/{answer}")]
                        .as_array()
                        .unwrap();
                    let mut request_focus = Vec::new();
                    let mut continuation_rules = BTreeSet::new();
                    for id in citations {
                        let id = id.as_str().unwrap();
                        let screen = &file["screens"][id];
                        let snapshot = replay_captured_value(screen);
                        let observed = detector.observe(&snapshot).unwrap();
                        if observed.rule_id == request {
                            let matched = detector
                                .match_answers(&snapshot, &observed, std::slice::from_ref(&plan))
                                .unwrap();
                            assert_eq!(matched.len(), 1, "{answer} / {id}");
                            request_focus.push(matched[0].focused_choice_id().map(str::to_owned));
                        } else if observed.kind == ObservationKind::PermissionContinuation {
                            assert_eq!(
                                observed.continues_rule_id.as_deref(),
                                Some(request),
                                "{answer} / {id}"
                            );
                            continuation_rules.insert(observed.rule_id);
                        } else {
                            assert_eq!(
                                observed.kind,
                                ObservationKind::ComposerEmpty,
                                "{answer} / {id}"
                            );
                            assert!(observed.verified_noninteraction, "{answer} / {id}");
                        }
                    }
                    assert!(!request_focus.is_empty(), "{answer}: missing cited request");
                    for (index, (stage, declared)) in plan.stages().iter().zip(stages).enumerate() {
                        let label = format!("{answer}, stage {}", index + 1);
                        let bytes = code(declared);
                        assert_eq!(bytes.len() % 2, 0, "{label}");
                        let expected = (0..bytes.len())
                            .step_by(2)
                            .map(|index| u8::from_str_radix(&bytes[index..index + 2], 16).unwrap())
                            .collect::<Vec<_>>();
                        assert_eq!(stage.bytes(), expected, "{label}");
                        let focus = declared.split_once(" at ").map(|(_, choice)| code(choice));
                        let screen = declared.split_once(" on ").map(|(_, rule)| code(rule));
                        assert_eq!(stage.required_focus_choice_id(), focus, "{label}");
                        assert_eq!(stage.required_screen_rule_id(), screen, "{label}");
                        if let Some(focus) = focus {
                            assert!(
                                request_focus
                                    .iter()
                                    .any(|found| found.as_deref() == Some(focus)),
                                "{label}: missing cited focus {focus}"
                            );
                        }
                        if let Some(screen) = screen {
                            assert!(
                                continuation_rules.remove(screen),
                                "{label}: missing cited continuation {screen}"
                            );
                        }
                    }
                    assert!(
                        continuation_rules.is_empty(),
                        "{answer}: unexpected cited continuations {continuation_rules:?}"
                    );
                }
            }
        }

        #[test]
        fn declared_observation_citations_match_their_raw_rules() {
            let catalog = ProfileCatalog::bundled();
            for (backend, file) in CORPUS.iter() {
                let profile = catalog.profile(*backend).unwrap();
                for (subject, ids) in file["citations"].as_object().unwrap() {
                    let Some(rule_id) = subject.strip_prefix("rule/") else {
                        continue;
                    };
                    let rule = profile
                        .rules
                        .iter()
                        .find(|rule| rule.id == rule_id)
                        .unwrap();
                    for id in ids.as_array().unwrap() {
                        let id = id.as_str().unwrap();
                        let snapshot = replay_captured_value(&file["screens"][id]);
                        let lines = ScreenLines::new(&snapshot, profile).unwrap();
                        assert!(
                            match_rule(rule, &snapshot, lines.of(rule)).is_some(),
                            "{} / {id}: {rule_id}",
                            backend.name()
                        );
                    }
                }
            }
        }

        #[test]
        fn declared_submission_plans_preserve_literal_and_submit_bytes() {
            let catalog = ProfileCatalog::bundled();
            let literal = "echo 日本語";
            for &backend in CodingAgent::all() {
                for (operation, prefix) in [
                    (ComposerOperation::Prompt, ""),
                    (ComposerOperation::Exec, "! "),
                ] {
                    let label = format!("{} / {operation:?}", backend.name());
                    let plan = catalog.composer_plan(backend, operation).unwrap();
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
            let mut files = CORPUS.clone();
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

        fn assert_observation_parity(
            case: &str,
            baseline: &ScreenObservation,
            native: &ScreenObservation,
        ) {
            assert_eq!(baseline.kind, native.kind, "{case}: kind");
            assert_eq!(baseline.rule_id, native.rule_id, "{case}: rule_id");
            assert_eq!(
                baseline.match_evidence, native.match_evidence,
                "{case}: match_evidence"
            );
            assert_eq!(
                baseline.matched_region, native.matched_region,
                "{case}: matched_region"
            );
            assert_eq!(
                baseline.raw_evidence, native.raw_evidence,
                "{case}: raw_evidence"
            );
            assert!(
                baseline.fingerprint == native.fingerprint,
                "{case}: fingerprint"
            );
            assert_eq!(
                baseline.verified_noninteraction, native.verified_noninteraction,
                "{case}: verified_noninteraction"
            );
            assert_eq!(baseline.output_seq, native.output_seq, "{case}: output_seq");
            assert_eq!(
                baseline.continues_rule_id, native.continues_rule_id,
                "{case}: continues_rule_id"
            );
        }

        fn assert_inspection_parity(
            case: &str,
            baseline: &ComposerInspection,
            native: &ComposerInspection,
        ) {
            assert_observation_parity(case, &baseline.observation, &native.observation);
            assert_eq!(baseline.occupancy, native.occupancy, "{case}: occupancy");
            assert_eq!(baseline.guard, native.guard, "{case}: guard");
            assert_eq!(baseline.comparison, native.comparison, "{case}: comparison");
            assert_eq!(baseline.reason, native.reason, "{case}: hold reason");
            assert_eq!(
                baseline.live_composer(),
                native.live_composer(),
                "{case}: live geometry"
            );
            assert!(
                baseline.notification() == native.notification(),
                "{case}: notification draft"
            );
            let editor = |inspection: &ComposerInspection| {
                inspection.editor.as_ref().map(|editor| {
                    (
                        editor.layout,
                        editor.editable,
                        editor.rule_id.clone(),
                        editor.mode,
                        editor.clipped,
                        editor.scrolled,
                        editor.require_visible_literal,
                    )
                })
            };
            assert_eq!(editor(baseline), editor(native), "{case}: editor");
        }

        fn assert_screen_parity(
            backend: CodingAgent,
            version: Option<&str>,
            case: &str,
            screen: &ScreenSnapshot,
        ) {
            let catalog = ProfileCatalog::bundled();
            let baseline = Detector::new(catalog, backend, version);
            let native = Detector::native(backend, version);
            let observed_before = baseline.observe(screen).unwrap();
            let observed_after = native.observe(screen).unwrap();
            assert_observation_parity(case, &observed_before, &observed_after);
            let plans_before = baseline.answer_plans(&observed_before.rule_id);
            let plans_after = native.answer_plans(&observed_after.rule_id);
            assert!(
                plans_before == plans_after,
                "{case}: answer IDs, scope, stages and bytes"
            );
            assert!(
                baseline
                    .match_answers(screen, &observed_before, &plans_before)
                    .unwrap()
                    == native
                        .match_answers(screen, &observed_after, &plans_after)
                        .unwrap(),
                "{case}: bound answers and focus",
            );
            let text = |detector: &Detector| {
                detector
                    .composer_text(screen)
                    .unwrap()
                    .as_ref()
                    .map(composer_text_value)
            };
            assert_eq!(text(&baseline), text(&native), "{case}: composer text");
            let context = ComposerContext {
                source: ComposerSource::Member,
                phase: ComposerPhase::Admission,
                operation: ComposerOperation::Prompt,
                fit_cols: screen.cols,
                expected: None,
            };
            assert_inspection_parity(
                case,
                &baseline.inspect_composer(screen, context).unwrap(),
                &native.inspect_composer(screen, context).unwrap(),
            );
            let pty = section(SPEC, "##### PTY delivery requirement");
            let version = table_rows(pty, "| Backend | Supported Director frontend |")
                .into_iter()
                .find_map(|row| {
                    let mut cells = cells(row);
                    (code(cells.next().unwrap()) == backend.name())
                        .then(|| code(cells.nth(1).unwrap()))
                })
                .expect("a Director version is specified for this backend");
            let baseline_pty = catalog.director_profile(backend).unwrap();
            let native_pty = backend.director_pty(version).unwrap();
            assert_inspection_parity(
                case,
                &baseline
                    .inspect_composer(
                        screen,
                        ComposerContext {
                            source: ComposerSource::Director(baseline_pty),
                            ..context
                        },
                    )
                    .unwrap(),
                &native
                    .inspect_composer(
                        screen,
                        ComposerContext {
                            source: ComposerSource::Director(native_pty),
                            ..context
                        },
                    )
                    .unwrap(),
            );
            let context = ComposerContext {
                phase: ComposerPhase::PreSubmit,
                fit_cols: screen.cols.saturating_sub(4),
                expected: Some(ExpectedComposer {
                    chunks: &["! ", "echo 日本語"],
                    require_visible_literal: true,
                }),
                operation: ComposerOperation::Exec,
                ..context
            };
            assert_inspection_parity(
                case,
                &baseline.inspect_composer(screen, context).unwrap(),
                &native.inspect_composer(screen, context).unwrap(),
            );
        }

        #[test]
        fn native_and_legacy_detectors_agree_on_every_capture() {
            for (backend, file) in CORPUS.iter() {
                for (id, screen) in file["screens"].as_object().unwrap() {
                    assert_screen_parity(
                        *backend,
                        screen["native_version"].as_str(),
                        &format!("{} / {id}", backend.name()),
                        &replay_captured_value(screen),
                    );
                }
            }
        }

        #[test]
        fn native_and_legacy_detectors_agree_on_changed_terminal_frames() {
            for (backend, file) in CORPUS.iter() {
                let permission = file["citations"]["detection"][0].as_str().unwrap();
                let permission = &file["screens"][permission];
                let composer = file["screens"]
                    .as_object()
                    .unwrap()
                    .values()
                    .find(|screen| {
                        screen["expected_observation"]["director"]["kind"] == "composer_text"
                            && fixture_cursor(screen).is_some()
                    })
                    .expect("a cursor-aware native draft capture");
                let baseline = replay_captured_value(permission);
                let footer = baseline
                    .view()
                    .rows(0, baseline.cols)
                    .enumerate()
                    .filter(|(_, row)| !row.trim().is_empty())
                    .map(|(index, _)| index)
                    .last()
                    .unwrap();
                let rows = permission["rows"].as_u64().unwrap() as usize;
                let position = fixture_cursor(permission).unwrap_or((rows as u16 - 1, 0));
                for (case, snapshot) in [
                    (
                        "permission footer replaced",
                        replay_fixture_value(
                            permission,
                            |lines| {
                                lines[footer] = "changed footer".into();
                            },
                            fixture_alternate(permission),
                            None,
                        ),
                    ),
                    (
                        "permission focus restyled",
                        replay_fixture_value(
                            permission,
                            |lines| {
                                for line in lines {
                                    *line = line.replace("❯ ", "  ").replace("› ", "  ");
                                }
                            },
                            fixture_alternate(permission),
                            Some(position),
                        ),
                    ),
                    (
                        "permission mode flipped",
                        replay_fixture_value(
                            permission,
                            |_| {},
                            !fixture_alternate(permission),
                            Some(position),
                        ),
                    ),
                    (
                        "draft cursor moved",
                        replay_fixture_value(
                            composer,
                            |_| {},
                            fixture_alternate(composer),
                            Some((0, 0)),
                        ),
                    ),
                ] {
                    assert_screen_parity(
                        *backend,
                        None,
                        &format!("{} / {case}", backend.name()),
                        &snapshot,
                    );
                }
            }
        }

        #[test]
        fn native_and_legacy_capabilities_agree_at_version_and_payload_boundaries() {
            let catalog = ProfileCatalog::bundled();
            let pty = section(SPEC, "##### PTY delivery requirement");
            for row in table_rows(pty, "| Backend | Supported Director frontend |") {
                let mut cells = cells(row);
                let name = code(cells.next().unwrap());
                let backend = crate::coding_agent::coding_agent(name).unwrap();
                let version = code(cells.nth(1).unwrap());
                assert_eq!(
                    backend.detection_coverage(),
                    catalog.detection_coverage(backend),
                    "{name}"
                );
                assert_eq!(
                    backend.composer_minimum(),
                    catalog.composer_minimum(backend),
                    "{name}"
                );
                for candidate in [
                    version,
                    "1.0.0",
                    "broken",
                    &format!("{version}-beta.1"),
                    &format!("{version}+build.1"),
                ] {
                    let before = catalog.director_pty(backend, candidate);
                    let after = backend.director_pty(candidate);
                    assert_eq!(before.is_some(), after.is_some(), "{name} / {candidate}");
                    if let (Some(before), Some(after)) = (before, after) {
                        assert_eq!(
                            before.composer_locator(),
                            after.composer_locator(),
                            "{name} / {candidate}"
                        );
                        assert_eq!(
                            before.literal_framing(),
                            after.literal_framing(),
                            "{name} / {candidate}"
                        );
                        for length in [0, 379, 380, 381, 455, 456, 457, 4000] {
                            let literal = "é".repeat(length);
                            assert_eq!(
                                before.plain_literal_allowed(&literal),
                                after.plain_literal_allowed(&literal),
                                "{name} / {candidate} / {length}"
                            );
                        }
                    }
                }
                for operation in [ComposerOperation::Prompt, ComposerOperation::Exec] {
                    let before = catalog.composer_plan(backend, operation).unwrap();
                    let after = backend.composer_plan(operation).unwrap();
                    let case = format!("{name} / {operation:?}");
                    assert_eq!(before.literal_framing(), after.literal_framing(), "{case}");
                    for scalar in ["a", "é"] {
                        for length in [
                            0, 378, 379, 380, 381, 454, 455, 456, 457, 998, 999, 1000, 1001, 1023,
                            1024, 1025,
                        ] {
                            let literal = scalar.repeat(length);
                            assert_eq!(
                                before.plain_literal_allowed(&literal),
                                after.plain_literal_allowed(&literal),
                                "{case} / {scalar} × {length}"
                            );
                        }
                    }
                    for framing in [LiteralFraming::Plain, LiteralFraming::BracketedPaste] {
                        let max = before.max_literal_bytes(framing);
                        assert_eq!(
                            max,
                            after.max_literal_bytes(framing),
                            "{case} / {framing:?}"
                        );
                        for size in [7, max, max + 1] {
                            let literal = "x".repeat(size);
                            let result = |plan: &crate::coding_agent::catalog::ComposerPlan| {
                                plan.stages(&literal, framing)
                                    .map_err(|error| error.to_string())
                            };
                            assert_eq!(
                                result(&before),
                                result(&after),
                                "{case} / {framing:?} / {size}"
                            );
                        }
                    }
                }
            }
        }
    }

    mod director_localization {
        use super::super::{Detector, DirectorComposerObservation, ObservationKind, ScreenRegion};
        use super::{codex_form, native_screen};
        use crate::broker::runtime::InteractionClass;
        use crate::coding_agent::CodingAgent;
        use crate::coding_agent::catalog::test_support::bundled_fixture_value;
        use crate::coding_agent::catalog::{CompareOutcome, LiteralFraming, ProfileCatalog};
        use crate::coding_agent::detector::test_support::{
            fixture_alternate, fixture_cursor, fixture_lines, fixture_size, replay_as_captured,
        };
        use crate::coding_agent::geometry::Headroom;
        use crate::multiplexer::ScreenCapture;
        use crate::runtime::{ScreenSnapshot, TerminalSize, TerminalState};

        const CLAUDE_ROWS: u16 = 60;
        const CLAUDE_EDIT: u16 = 43;
        const STARTUP_OPENCODE_TMUX: &str = "opencode-2.3.0-director-idle-empty-tmux-120-1";
        const STARTUP_OPENCODE_HERDR: &str = "opencode-2.3.0-director-idle-empty-herdr-120-1";
        const OPENCODE_CHAT_FOOTER: &str = "\x1b[38;5;75mBuild\x1b[38;5;244m · \
            \x1b[38;5;255mGPT-6 Luna\x1b[38;5;244m · OpenCode Go · \
            \x1b[38;5;255mctrl+p\x1b[38;5;244m menu\x1b[0m";

        fn observe(
            backend: CodingAgent,
            screen: &ScreenSnapshot,
            literal: Option<&str>,
        ) -> DirectorComposerObservation {
            let catalog = ProfileCatalog::bundled();
            let capability = catalog.director_profile(backend).unwrap();
            Detector::new(catalog, backend, None)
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

        fn captured(
            fixture: &str,
            first_row: u16,
            change: impl FnOnce(&mut Vec<String>),
        ) -> ScreenSnapshot {
            let mut lines = fixture_lines(fixture);
            change(&mut lines);
            let size = fixture_size(fixture);
            let value = bundled_fixture_value(fixture);
            let cursor = fixture_cursor(value);
            TerminalState::replay_rows(
                &ScreenCapture {
                    rows: size.rows,
                    cols: size.cols,
                    cursor,
                    alternate_screen: cursor.map(|_| fixture_alternate(value)),
                    body: format!("{}\n", lines[usize::from(first_row)..].join("\n")),
                },
                first_row..size.rows,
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

        fn paint_claude_status_slots(rows: &mut [String], editor: u16) {
            let (_, status) = rows[usize::from(editor + 2)..].split_last_mut().unwrap();
            for (index, row) in status.iter_mut().enumerate() {
                *row = format!("  CFSTATUS {index:02} · ← for agents");
            }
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
        fn claude_bare_editor_fixtures_classify_by_glyph_style_and_interrupt_hint() {
            const VERSION: &str = "2.1.333";
            const CASES: [(&str, bool, bool); 9] = [
                ("idle-empty", true, true),
                ("idle-spaces-end", false, true),
                ("idle-spaces-home", true, true),
                ("running-empty", true, true),
                ("running-spaces-end", false, false),
                ("running-spaces-home", false, false),
                ("running-empty-default-mode", true, true),
                ("running-tool-empty", true, true),
                ("running-tool-spaces-end", false, false),
            ];
            for (state, tmux_empty, herdr_empty) in CASES {
                for (mux, expected) in [("tmux", tmux_empty), ("herdr", herdr_empty)] {
                    let fixture = format!("claude-{VERSION}-bare-{state}-{mux}-120-1");
                    let screen = replay_as_captured(
                        &fixture,
                        |_| {},
                        fixture_cursor(bundled_fixture_value(&fixture)),
                    );
                    let result = observe(CodingAgent::Claude, &screen, None);
                    assert_eq!(
                        result.kind == ObservationKind::ComposerEmpty,
                        expected,
                        "{fixture}: {:?}",
                        result.kind
                    );
                }
            }
        }

        #[test]
        fn claude_painted_cursor_is_not_a_trailing_space() {
            use super::super::{ComposerContext, ComposerPhase, ComposerSource, ExpectedComposer};
            use crate::coding_agent::catalog::{CompareOutcome, ComposerOperation};
            let agent = CodingAgent::Claude;
            let catalog = ProfileCatalog::bundled();
            let detector = Detector::new(catalog, agent, Some("2.1.337"));
            let profile = catalog.director_profile(agent).unwrap();
            let literal = "[cafleet #1]";
            for text in ["", " ", literal, "[cafleet #1] "] {
                let mut screen = TerminalState::new(crate::runtime::TerminalSize {
                    rows: 32,
                    cols: 120,
                })
                .unwrap();
                let border = format!("\x1b[38;5;244m{}\x1b[0m", "─".repeat(120));
                screen.feed(format!("\x1b[?1049h\x1b[?25l\x1b[29;1H{border}\r\n❯\u{a0}{text}\x1b[7m \x1b[0m\r\n{border}\r\n  ⏵⏵ auto mode on (shift+tab to cycle)\x1b[30;{}H",text.len()+3).as_bytes()).unwrap();
                for source in [ComposerSource::Director(profile), ComposerSource::Member] {
                    let result = detector
                        .inspect_composer(
                            &screen.snapshot(),
                            ComposerContext {
                                source,
                                phase: ComposerPhase::PreSubmit,
                                operation: ComposerOperation::Prompt,
                                fit_cols: 120,
                                expected: Some(ExpectedComposer {
                                    chunks: &[literal],
                                    require_visible_literal: true,
                                }),
                            },
                        )
                        .unwrap();
                    assert_eq!(
                        result.notification().map(|draft| draft.text.as_str()),
                        Some(text),
                        "{text:?}"
                    );
                    assert_eq!(
                        result.comparison == CompareOutcome::Complete,
                        text == literal
                    );
                }
            }
        }

        #[test]
        fn claude_idle_bare_editor_counts_as_empty_unless_the_cursor_follows_a_draft() {
            let editor = CLAUDE_EDIT - 1;
            for tmux in [true, false] {
                let mut lines = vec![String::new(); usize::from(CLAUDE_ROWS)];
                paint_claude_status_slots(&mut lines, editor);
                for (name, content, hint, cursor, expected) in [
                    (
                        "styled placeholder",
                        "\x1b[2mTry \"fix a test\"\x1b[0m",
                        "",
                        2,
                        true,
                    ),
                    ("bare prompt", "", "", 2, true),
                    (
                        "bare prompt with agents hint",
                        "",
                        " · ← for agents",
                        2,
                        true,
                    ),
                    ("home on a whitespace draft", "    ", "", 2, true),
                    ("cursor after a whitespace draft", "    ", "", 6, !tmux),
                ] {
                    let mode_style = if tmux { "38;5;220" } else { "38;2;255;193;7" };
                    let hint_style = if tmux { "38;5;246" } else { "38;2;153;153;153" };
                    claude_frame(&mut lines, editor, tmux, content);
                    lines[59] = format!(
                        "  \x1b[{mode_style}m⏵⏵ auto mode on\x1b[{hint_style}m (shift+tab to cycle){hint}\x1b[0m"
                    );
                    let screen = replay(
                        &lines,
                        CLAUDE_ROWS,
                        0,
                        tmux.then_some((editor, cursor)),
                        tmux.then_some(false),
                    );
                    let result = observe(CodingAgent::Claude, &screen, None);
                    assert_eq!(
                        result.kind == ObservationKind::ComposerEmpty,
                        expected,
                        "{name}, tmux={tmux}"
                    );
                }
            }
        }

        #[test]
        fn claude_running_bare_editor_is_empty_only_with_the_footer_interrupt_hint() {
            let editor_row = CLAUDE_EDIT - 1;
            for tmux in [true, false] {
                let mode_style = if tmux { "38;5;220" } else { "38;2;255;193;7" };
                let text_style = if tmux { "38;5;246" } else { "38;2;153;153;153" };
                let mut rows = vec![String::new(); usize::from(CLAUDE_ROWS)];
                claude_frame(&mut rows, editor_row, tmux, "");
                paint_claude_status_slots(&mut rows, editor_row);
                let editor = usize::from(editor_row);
                rows[editor - 2] = format!("\x1b[{text_style}m◐ medium · /effort\x1b[0m");
                let footer = format!(
                    "  \x1b[{mode_style}m⏵⏵ auto mode on\x1b[{text_style}m (shift+tab to cycle)"
                );
                let screen = |rows: &[String]| {
                    replay(
                        rows,
                        CLAUDE_ROWS,
                        0,
                        tmux.then_some((editor_row, 2)),
                        tmux.then_some(true),
                    )
                };
                for (name, content, suffix, expected) in [
                    ("bare editor without the hint", "", "", false),
                    ("bare editor with the hint", "", " · esc to interrupt", true),
                    (
                        "bare editor with the hint before the agents hint",
                        "",
                        " · esc to interrupt · ← for agents",
                        true,
                    ),
                    (
                        "bare editor with an unstyled hint",
                        "",
                        "\x1b[0m · esc to interrupt",
                        false,
                    ),
                    (
                        "styled placeholder without the hint",
                        "\x1b[2mTry \"fix a test\"\x1b[0m",
                        "",
                        true,
                    ),
                ] {
                    rows[editor] = format!("\x1b[{text_style}m❯\u{a0}\x1b[0m{content}");
                    rows[59] = format!("{footer}{suffix}\x1b[0m");
                    let result = observe(CodingAgent::Claude, &screen(&rows), None);
                    assert_eq!(
                        result.region,
                        editable(editor_row, editor_row + 1),
                        "{name}, tmux={tmux}"
                    );
                    assert_eq!(
                        result.kind == ObservationKind::ComposerEmpty,
                        expected,
                        "{name}, tmux={tmux}"
                    );
                }
            }
        }

        fn running_glyph(tmux: bool) -> String {
            let style = if tmux { "38;5;246" } else { "38;2;153;153;153" };
            format!("\x1b[{style}m❯\u{a0}\x1b[0m")
        }

        #[test]
        fn claude_sixteenth_status_slot_cannot_certify_a_running_bare_editor() {
            let empty = [true, false].map(|tmux| {
                let mut rows = vec![String::new(); 40];
                let width = if tmux { 120 } else { 118 };
                rows[20] = format!("{:offset$}◐ medium · /effort", "", offset = width - 20);
                rows[21] = "─".repeat(width);
                rows[22] = running_glyph(tmux);
                rows[23] = rows[21].clone();
                for (index, row) in rows[24..39].iter_mut().enumerate() {
                    *row = format!("  CFSTATUS {index:02} \x1b[38;5;246m· esc to interrupt\x1b[0m");
                }
                rows[39] = "  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents".into();
                let screen = replay(&rows, 40, 0, tmux.then_some((22, 2)), tmux.then_some(true));
                let result = observe(CodingAgent::Claude, &screen, None);
                assert_eq!(result.region, editable(22, 23), "tmux={tmux}");
                result.kind == ObservationKind::ComposerEmpty
            });
            assert_eq!(empty, [false; 2], "tmux and herdr");
        }

        #[test]
        fn claude_custom_status_slots_cannot_certify_a_running_bare_editor() {
            let empty = [(11, 8), (CLAUDE_ROWS, CLAUDE_EDIT)].map(|(height, editor)| {
                let mut rows = vec![String::new(); usize::from(height)];
                claude_frame(&mut rows, editor, false, "");
                rows[usize::from(editor)] = running_glyph(false);
                let (_, status) = rows[usize::from(editor + 2)..].split_last_mut().unwrap();
                for (index, row) in status.iter_mut().enumerate() {
                    *row = format!(
                        "  CFSTATUS {index:02}\x1b[38;2;153;153;153m · esc to interrupt\x1b[0m"
                    );
                }
                *rows.last_mut().unwrap() = "  \x1b[38;2;255;193;7m⏵⏵ auto mode on\x1b[38;2;153;153;153m (shift+tab to cycle) · ← for agents\x1b[0m".into();
                let screen = replay(&rows, height, 0, None, None);
                observe(CodingAgent::Claude, &screen, None).kind == ObservationKind::ComposerEmpty
            });
            assert_eq!(empty, [false; 2], "first and fifteenth status slots");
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
        fn notification_text_uses_the_active_editor_and_preserves_prefix_boundaries() {
            use super::super::{ComposerContext, ComposerPhase, ComposerSource};
            use crate::coding_agent::catalog::ComposerOperation;
            let backend = CodingAgent::Codex;
            let catalog = ProfileCatalog::bundled();
            let detector = Detector::new(catalog, backend, None);
            let delivery = catalog.director_profile(backend).unwrap();
            for (name, content, expected) in [
                ("draft", "[cafleet #42]", Some("[cafleet #42]")),
                ("whitespace", " [cafleet #42]", Some(" [cafleet #42]")),
                ("quote", "> [cafleet #42]", Some("> [cafleet #42]")),
                (
                    "suggestion",
                    "\x1b[2mAsk Codex to do anything\x1b[0m",
                    Some(""),
                ),
            ] {
                let mut lines = vec![String::new(); 44];
                lines[38] = "[cafleet #1] old transcript".into();
                lines[41] = format!("\x1b[1m›\x1b[0m {content}");
                lines[43] = codex_footer();
                let screen = replay(&lines, 44, 0, Some((41, 2)), Some(true));
                for source in [ComposerSource::Member, ComposerSource::Director(delivery)] {
                    let inspection = detector
                        .inspect_composer(
                            &screen,
                            ComposerContext {
                                source,
                                phase: ComposerPhase::Admission,
                                operation: ComposerOperation::Prompt,
                                fit_cols: screen.cols,
                                expected: None,
                            },
                        )
                        .unwrap();
                    assert_eq!(
                        inspection.notification().map(|draft| draft.text.as_str()),
                        expected,
                        "{name}"
                    );
                }
            }
        }

        #[test]
        fn codex_notification_insertion_obeys_native_caret_and_line_boundaries() {
            use super::super::{ComposerContext, ComposerPhase, ComposerSource};
            use crate::coding_agent::catalog::ComposerOperation;

            let catalog = ProfileCatalog::bundled();
            let detector = Detector::new(catalog, CodingAgent::Codex, Some("0.177.3"));
            let profile = catalog.director_profile(CodingAgent::Codex).unwrap();
            let literal = "[cafleet #42 from #2]";
            let mut rows = vec![String::new(); 44];
            rows[43] = codex_footer();
            for (name, draft, cursor, expected) in [
                ("start", "abc", 2, Some("[cafleet #42 from #2] ")),
                ("middle", "abc", 3, Some(" [cafleet #42 from #2] ")),
                ("end", "abc", 5, Some(" [cafleet #42 from #2]")),
                ("after wide text", "猫", 4, Some(" [cafleet #42 from #2]")),
                ("inside a wide cell", "猫", 3, None),
                (
                    "start of empty chat",
                    "\x1b[2mAsk Codex\x1b[0m",
                    2,
                    Some(literal),
                ),
            ] {
                rows[41] = format!("\x1b[1m›\x1b[0m {draft}");
                let screen = replay(&rows, 44, 0, Some((41, cursor)), Some(true));
                for (role, source) in [
                    ("Director", ComposerSource::Director(profile)),
                    ("member", ComposerSource::Member),
                ] {
                    let inspection = detector
                        .inspect_composer(
                            &screen,
                            ComposerContext {
                                source,
                                phase: ComposerPhase::Admission,
                                operation: ComposerOperation::Prompt,
                                fit_cols: screen.cols,
                                expected: None,
                            },
                        )
                        .unwrap();
                    assert_eq!(
                        inspection
                            .insertion(literal, LiteralFraming::Plain)
                            .as_deref(),
                        expected,
                        "{role}: {name}"
                    );
                }
            }
        }

        #[test]
        fn codex_notification_start_requires_visible_noncommand_chat_evidence() {
            use super::super::{ComposerContext, ComposerPhase, ComposerSource};
            use crate::coding_agent::catalog::ComposerOperation;

            let catalog = ProfileCatalog::bundled();
            let detector = Detector::new(catalog, CodingAgent::Codex, Some("0.177.3"));
            let profile = catalog.director_profile(CodingAgent::Codex).unwrap();
            let mut rows = vec![String::new(); 44];
            rows[43] = codex_footer();
            for (name, prefix, draft, cursor, gutter, expected) in [
                (
                    "clipped tail",
                    "›",
                    "[cafleet #42 from #2] short",
                    29,
                    Some('↓'),
                    Some(false),
                ),
                ("unknown start", " ", "continuation", 14, Some('↑'), None),
                (
                    "whitespace before clipped text",
                    "›",
                    "   ",
                    5,
                    Some('↓'),
                    None,
                ),
                ("slash after spaces", "›", "   /status", 12, None, None),
                ("bang after spaces", "›", "   !echo", 10, None, None),
                (
                    "ordinary chat after spaces",
                    "›",
                    "   ordinary",
                    13,
                    None,
                    Some(true),
                ),
            ] {
                let left = format!("\x1b[1m{prefix}\x1b[0m {draft}");
                rows[41] = if let Some(arrow) = gutter {
                    let padding = 117 - draft.len();
                    format!("{left}{:padding$}\x1b[2m{arrow}\x1b[0m", "")
                } else {
                    left
                };
                let screen = replay(&rows, 44, 0, Some((41, cursor)), Some(true));
                for (role, source) in [
                    ("Director", ComposerSource::Director(profile)),
                    ("member", ComposerSource::Member),
                ] {
                    for phase in [ComposerPhase::Admission, ComposerPhase::PreSubmit] {
                        let inspection = detector
                            .inspect_composer(
                                &screen,
                                ComposerContext {
                                    source,
                                    phase,
                                    operation: ComposerOperation::Prompt,
                                    fit_cols: screen.cols,
                                    expected: None,
                                },
                            )
                            .unwrap();
                        assert_eq!(
                            inspection.notification().map(|draft| draft.complete),
                            expected,
                            "{role}: {name}"
                        );
                        if let Some(notification) = inspection.notification() {
                            assert_eq!(notification.text, draft, "{role}: {name}");
                        }
                        assert_eq!(
                            inspection
                                .insertion("sample", LiteralFraming::Plain)
                                .is_some(),
                            expected == Some(true),
                            "{role}: {name}"
                        );
                    }
                }
            }
        }

        #[test]
        fn codex_event_wraps_preserve_punctuation_without_inventing_spaces() {
            use super::super::{ComposerContext, ComposerPhase, ComposerSource, ExpectedComposer};
            use crate::coding_agent::catalog::{CompareOutcome, ComposerOperation};
            let catalog = ProfileCatalog::bundled();
            let backend = CodingAgent::Codex;
            let detector = Detector::new(catalog, backend, Some("0.177.3"));
            let mut lines = vec![String::new(); 44];
            lines[43] = codex_footer();
            for (left, right, wrap) in [
                ("[cafleet #1] 2026-12-", "18T01:10:51", true),
                ("[cafleet #2] \"evidence\":", "{\"backend\":\"codex\"", true),
                ("[cafleet #3] \"rule_id\":\"runner-", "lifecycle", true),
                ("[cafleet #4] \"rule_id\":\"runner", "lifecycle", false),
            ] {
                for padding in [0, 95] {
                    let right = format!("{right}{}", "x".repeat(padding));
                    let literal = format!("{left}{right}");
                    lines[40] = format!("\x1b[1m›\x1b[0m {left}");
                    lines[41] = format!("  {right}");
                    let screen = replay(
                        &lines,
                        44,
                        0,
                        Some((41, right.len() as u16 + 2)),
                        Some(true),
                    );
                    for source in [
                        ComposerSource::Member,
                        ComposerSource::Director(catalog.director_profile(backend).unwrap()),
                    ] {
                        let result = detector
                            .inspect_composer(
                                &screen,
                                ComposerContext {
                                    source,
                                    phase: ComposerPhase::PreSubmit,
                                    operation: ComposerOperation::Prompt,
                                    fit_cols: 120,
                                    expected: Some(ExpectedComposer {
                                        chunks: &[&literal],
                                        require_visible_literal: true,
                                    }),
                                },
                            )
                            .unwrap();
                        assert_eq!(
                            result.comparison == CompareOutcome::Complete,
                            wrap && padding > 0,
                            "{left}, {padding}"
                        );
                    }
                }
            }
        }

        #[test]
        fn codex_status_off_has_positive_empty_evidence_on_both_multiplexers() {
            for tmux in [true, false] {
                for (name, content, native_footer, expected) in [
                    (
                        "styled placeholder and shortcut footer",
                        "\x1b[2mAsk Codex to do anything\x1b[0m",
                        true,
                        true,
                    ),
                    (
                        "typed copy of placeholder",
                        "Ask Codex to do anything",
                        true,
                        false,
                    ),
                    ("whitespace with cursor at start", "    ", true, false),
                    (
                        "unverified footer",
                        "\x1b[2mAsk Codex to do anything\x1b[0m",
                        false,
                        false,
                    ),
                ] {
                    let mut rows = vec![String::new(); 44];
                    rows[39] = "  \x1b[1m⚠ weekly limit: 10% left · /status\x1b[0m".into();
                    rows[41] = format!("\x1b[1m›\x1b[0m {content}");
                    if native_footer {
                        rows[43] = codex_footer();
                    }
                    let screen =
                        replay(&rows, 44, 0, tmux.then_some((41, 2)), tmux.then_some(true));
                    let result = observe(CodingAgent::Codex, &screen, None);
                    assert_eq!(
                        result.kind == ObservationKind::ComposerEmpty,
                        expected,
                        "{name}, tmux={tmux}"
                    );
                    if expected {
                        assert_eq!(result.region, editable(41, 42), "{name}, tmux={tmux}");
                        assert!(result.live.is_some(), "{name}, tmux={tmux}");
                    }
                }
            }
        }

        #[test]
        fn codex_suggestion_with_a_painted_suffix_cannot_admit_or_confirm_delivery() {
            use super::super::{
                ComposerContext, ComposerOccupancy, ComposerPhase, ComposerSource, ExpectedComposer,
            };
            use crate::coding_agent::catalog::ComposerOperation;

            let backend = CodingAgent::Codex;
            let catalog = ProfileCatalog::bundled();
            let detector = Detector::new(catalog, backend, None);
            let capability = catalog.director_profile(backend).unwrap();
            let mut lines = vec![String::new(); 44];
            lines[43] = codex_footer();
            let expected = ExpectedComposer {
                chunks: &["delivered literal"],
                require_visible_literal: false,
            };
            let suggestion = "Ask Codex to do anything";
            let padding = " ".repeat(120 - 2 - suggestion.len() - 1);
            let plain_edge = format!("{padding} ");
            let inverse_edge = format!("{padding}\x1b[7m \x1b[0m");
            for (name, suffix, empty) in [
                ("suggestion only", "", true),
                ("suggestion with typed paint", "\x1b[7m \x1b[0m", false),
                (
                    "ordinary space before typed paint",
                    " \x1b[7m \x1b[0m",
                    false,
                ),
                ("italic suffix", "\x1b[3m \x1b[0m", false),
                ("underlined suffix", "\x1b[4m \x1b[0m", false),
                (
                    "plain padding through the last cell",
                    plain_edge.as_str(),
                    true,
                ),
                (
                    "inverse space at the last cell",
                    inverse_edge.as_str(),
                    false,
                ),
            ] {
                lines[41] = format!("\x1b[1m›\x1b[0m \x1b[2m{suggestion}\x1b[0m{suffix}");
                for (source_name, source, cursor, mode) in [
                    (
                        "member at the prompt",
                        ComposerSource::Member,
                        Some((41, 2)),
                        Some(true),
                    ),
                    (
                        "cursorless Director",
                        ComposerSource::Director(capability),
                        None,
                        None,
                    ),
                ] {
                    let screen = replay(&lines, 44, 0, cursor, mode);
                    let admission = detector
                        .inspect_composer(
                            &screen,
                            ComposerContext {
                                source,
                                phase: ComposerPhase::Admission,
                                operation: ComposerOperation::Prompt,
                                fit_cols: screen.cols,
                                expected: None,
                            },
                        )
                        .unwrap();
                    assert_eq!(
                        admission.observation.kind == ObservationKind::ComposerEmpty,
                        empty,
                        "{name}: {source_name} admission"
                    );
                    let verification = detector
                        .inspect_composer(
                            &screen,
                            ComposerContext {
                                source,
                                phase: ComposerPhase::Verify,
                                operation: ComposerOperation::Prompt,
                                fit_cols: screen.cols,
                                expected: Some(expected),
                            },
                        )
                        .unwrap();
                    assert_eq!(
                        matches!(
                            verification.occupancy,
                            ComposerOccupancy::Empty | ComposerOccupancy::Suggestion
                        ) || verification.structural_bare_clear(),
                        empty,
                        "{name}: {source_name} verification"
                    );
                }
            }
        }

        #[test]
        fn codex_paired_rules_require_matching_borders_and_native_status() {
            let ruler =
                |color, columns| format!("\x1b[38;5;{color}m{}\x1b[0m", "─".repeat(columns));
            for (name, draft, opening, closing, status, expected) in [
                (
                    "empty suggestion",
                    false,
                    ruler(244, 120),
                    ruler(244, 120),
                    codex_footer(),
                    ObservationKind::ComposerEmpty,
                ),
                (
                    "draft above native status and a final blank",
                    true,
                    ruler(244, 120),
                    ruler(244, 120),
                    "  GPT-6.2-Sol medium · Context 100% left".into(),
                    ObservationKind::ComposerText,
                ),
                (
                    "mismatched rule colors",
                    true,
                    ruler(244, 120),
                    ruler(245, 120),
                    "  GPT-6.2-Sol medium · Context 100% left".into(),
                    ObservationKind::Unknown,
                ),
                (
                    "short opening rule",
                    true,
                    ruler(244, 119),
                    ruler(244, 120),
                    "  GPT-6.2-Sol medium · Context 100% left".into(),
                    ObservationKind::Unknown,
                ),
                (
                    "arbitrary footer above a final blank",
                    true,
                    ruler(244, 120),
                    ruler(244, 120),
                    "  status lookalike".into(),
                    ObservationKind::Unknown,
                ),
            ] {
                let mut rows = vec![String::new(); 44];
                rows[39] = opening;
                rows[40] = if draft {
                    "\x1b[1m›\x1b[0m draft"
                } else {
                    "\x1b[1m›\x1b[0m \x1b[2mAsk Codex to do anything\x1b[0m"
                }
                .into();
                rows[41] = closing;
                rows[42] = status;
                if !draft {
                    rows.truncate(43);
                }
                let height = u16::try_from(rows.len()).unwrap();
                for (source, cursor, mode) in
                    [("tmux", Some((40, 2)), Some(true)), ("herdr", None, None)]
                {
                    let screen = replay(&rows, height, 0, cursor, mode);
                    let result = observe(CodingAgent::Codex, &screen, draft.then_some("draft"));
                    assert_eq!(result.kind, expected, "{name}: {source}");
                    assert_eq!(
                        result.comparison,
                        (expected == ObservationKind::ComposerText)
                            .then_some(CompareOutcome::Complete),
                        "{name}: {source}"
                    );
                }
            }
        }

        #[test]
        fn codex_wrapped_startup_title_keeps_verified_chat_available() {
            use super::super::{ComposerContext, ComposerPhase, ComposerSource};
            use crate::coding_agent::catalog::ComposerOperation;

            let catalog = ProfileCatalog::bundled();
            let detector = Detector::new(catalog, CodingAgent::Codex, Some("0.177.3"));
            let profile = catalog.director_profile(CodingAgent::Codex).unwrap();
            let rail = "─".repeat(120);
            let mut rows = vec![String::new(); 40];
            rows[34].clone_from(&rail);
            rows[36] = rail;
            let status = concat!(
                "  \x1b[38;2;246;226;183mgpt-5.4-mini default\x1b[39m · ",
                "\x1b[38;2;171;223;167m/private/tmp/xxxxxxxxxxxxxx/workspace\x1b[39m",
            );
            let shortcuts = format!(
                "{}{:63}⚠ \x1b[38;2;196;167;103m1 warning\x1b[39m · \x1b[1mf2\x1b[0m to view",
                codex_footer(),
                ""
            );
            let literal = "[cafleet #42 from #2] body: sample";
            for (phase_name, phase, painted, expected) in [
                (
                    "idle",
                    ComposerPhase::Admission,
                    "\x1b[2mAsk Codex to do anything\x1b[0m",
                    "",
                ),
                ("awaiting Enter", ComposerPhase::PreSubmit, literal, literal),
                (
                    "awaiting clearance",
                    ComposerPhase::PreSubmit,
                    "\x1b[2mAsk Codex to do anything\x1b[0m",
                    "",
                ),
            ] {
                rows[35] = format!("\x1b[1m›\x1b[0m {painted}");
                for (role, source, rgb, title, tail) in [
                    (
                        "Director",
                        ComposerSource::Director(profile),
                        "148;226;213",
                        "[cafleet #1 from #2] resume your work if something was",
                        "runn…",
                    ),
                    (
                        "member",
                        ComposerSource::Member,
                        "243;139;168",
                        "Synthetic startup probe. Use no tools.",
                        "sqlite:////private/t…",
                    ),
                ] {
                    let titled = format!("{status} · \x1b[38;2;{rgb}m{title}\x1b[39m");
                    let wrapped = format!("  \x1b[38;2;{rgb}m{tail}\x1b[39m");
                    let foreign = format!("  \x1b[38;2;244;139;168m{tail}\x1b[39m");
                    for (footer, preceding, continued, anchor, accepted) in [
                        (
                            "wrapped title",
                            titled.as_str(),
                            wrapped.as_str(),
                            shortcuts.as_str(),
                            true,
                        ),
                        (
                            "different foreground",
                            titled.as_str(),
                            foreign.as_str(),
                            shortcuts.as_str(),
                            false,
                        ),
                        (
                            "no title field",
                            status,
                            "  \x1b[38;2;171;223;167mforeign status\x1b[39m",
                            shortcuts.as_str(),
                            false,
                        ),
                        (
                            "foreign footer",
                            titled.as_str(),
                            wrapped.as_str(),
                            "  foreign footer",
                            false,
                        ),
                    ] {
                        rows[37] = preceding.into();
                        rows[38] = continued.into();
                        rows[39] = anchor.into();
                        let screen = replay(&rows, 40, 0, Some((35, 2)), Some(true));
                        let inspection = detector
                            .inspect_composer(
                                &screen,
                                ComposerContext {
                                    source,
                                    phase,
                                    operation: ComposerOperation::Prompt,
                                    fit_cols: screen.cols,
                                    expected: None,
                                },
                            )
                            .unwrap();
                        assert_eq!(
                            inspection.notification().map(|draft| draft.text.as_str()),
                            accepted.then_some(expected),
                            "{role}: {phase_name}, {footer}"
                        );
                        assert_eq!(
                            inspection
                                .insertion(literal, LiteralFraming::Plain)
                                .is_some(),
                            accepted,
                            "{role}: {phase_name}, {footer}"
                        );
                    }
                }
            }
        }

        #[test]
        fn codex_legacy_captures_require_status_before_the_final_blank() {
            use super::super::{
                ComposerContext, ComposerLayout, ComposerPhase, ComposerSource, ExpectedComposer,
            };
            use crate::coding_agent::catalog::ComposerOperation;

            let catalog = ProfileCatalog::bundled();
            let backend = CodingAgent::Codex;
            let detector = Detector::new(catalog, backend, Some("0.172.0"));
            let delivery = catalog.director_profile(backend).unwrap();
            let one = format!("Reply OK. {}", "a".repeat(31));
            let wrapped = format!("{one}{}", " a".repeat(84));
            for (capture, source, painted_cols) in [
                ("tmux-member", ComposerSource::Member, [120; 4]),
                ("herdr-member", ComposerSource::Member, [119; 4]),
                (
                    "herdr-director",
                    ComposerSource::Director(delivery),
                    [90, 90, 117, 90],
                ),
            ] {
                let states = [
                    ("idle", None),
                    ("one", Some(one.as_str())),
                    ("wrap", Some(wrapped.as_str())),
                    ("clear", None),
                ];
                for ((state, literal), painted) in states.into_iter().zip(painted_cols) {
                    let id =
                        format!("codex-0.172.0-composer-259-{capture}-legacy-{state}-{painted}");
                    let screen = replay_as_captured(&id, |_| {}, None);
                    let chunks = literal.map(|text| [text]);
                    let context = ComposerContext {
                        source,
                        phase: if chunks.is_some() {
                            ComposerPhase::PreSubmit
                        } else {
                            ComposerPhase::Admission
                        },
                        operation: ComposerOperation::Prompt,
                        fit_cols: screen.cols,
                        expected: chunks.as_ref().map(|chunks| ExpectedComposer {
                            chunks,
                            require_visible_literal: false,
                        }),
                    };
                    let inspected = detector.inspect_composer(&screen, context).unwrap();
                    assert_eq!(
                        inspected.editor.as_ref().map(|editor| editor.layout),
                        Some(ComposerLayout::CodexBlankInsets),
                        "{id}"
                    );
                    if chunks.is_some() {
                        if capture == "herdr-director" && state == "wrap" {
                            assert!(
                                matches!(
                                    inspected.comparison,
                                    CompareOutcome::Unreadable | CompareOutcome::Contradicts
                                ),
                                "{id}: the widest painted row cannot prove a soft wrap"
                            );
                        } else {
                            assert_eq!(inspected.comparison, CompareOutcome::Complete, "{id}");
                        }
                        let changed = replay_as_captured(
                            &id,
                            |lines| {
                                let status = lines.len() - 2;
                                lines[status] = "  unrelated text".into();
                            },
                            None,
                        );
                        let changed = detector.inspect_composer(&changed, context).unwrap();
                        assert!(
                            changed.editor.is_none(),
                            "{id}: final blank follows an unsupported footer"
                        );
                    } else {
                        assert_eq!(
                            inspected.observation.kind,
                            ObservationKind::ComposerEmpty,
                            "{id}"
                        );
                    }
                }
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
        fn codex_quoted_approval_controls_leave_the_active_editor_eligible() {
            let mut rows = vec![String::new(); 44];
            rows[41] = "\x1b[1m›\x1b[0m \x1b[2mAsk Codex to do anything\x1b[0m".into();
            rows[43] = codex_footer();
            let results = [
                "Would you like to run the following command?",
                "Press enter to confirm or esc to cancel",
            ]
            .map(|quote| {
                rows[35] = format!("  {quote}");
                rows[37] = "• The above text is an example.".into();
                let screen = replay(&rows, 44, 0, Some((41, 2)), Some(true));
                let result = observe(CodingAgent::Codex, &screen, None);
                (result.kind, result.region)
            });
            let idle = (ObservationKind::ComposerEmpty, editable(41, 42));
            assert_eq!(results, [idle; 2], "quoted heading and quoted footer");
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
        fn codex_default_status_preserves_the_draft_above_the_native_queue_hint() {
            let draft = [
                "CFDRAFT7 probe00 probe01 probe02 probe03 probe04 probe05 probe06 probe07 probe08 probe09 probe10 probe11 probe12",
                "probe13 probe14 probe15 probe16 probe17 probe18 probe19 probe20 probe21 probe22 probe23 probe24 probe25 probe26",
                "probe27 probe28 probe29 probe30",
            ];
            let literal = draft.join(" ");
            let mut rows = vec![String::new(); 44];
            rows[36] = format!("{:85}\x1b[1m⚠ weekly limit: 10% left · /status\x1b[0m", "");
            rows[38] = format!("\x1b[1m›\x1b[0m {}", draft[0]);
            rows[39] = format!("  {}", draft[1]);
            rows[40] = format!("  {}", draft[2]);
            rows[42] = "  GPT-6.2-Sol medium · /tmp/work · Context 0% used".into();
            for (name, footer, complete) in [
                (
                    "native queue hint",
                    "  \x1b[1mtab\x1b[0m to queue message",
                    true,
                ),
                ("unstyled queue hint", "  tab to queue message", false),
                (
                    "unrelated action",
                    "  \x1b[1mtab\x1b[0m to open menu",
                    false,
                ),
            ] {
                rows[43] = footer.into();
                let screen = replay(&rows, 44, 0, Some((40, 33)), Some(true));
                let result = observe(CodingAgent::Codex, &screen, Some(&literal));
                assert_eq!(
                    result.comparison == Some(CompareOutcome::Complete),
                    complete,
                    "{name}"
                );
                if complete {
                    assert_eq!(result.kind, ObservationKind::ComposerText, "{name}");
                    assert_eq!(result.region, editable(38, 41), "{name}");
                }
            }
        }

        #[test]
        fn codex_goal_queue_hint_verifies_the_same_staged_literal_in_full_and_suffix_frames() {
            let literal = "draft status probe";
            let left = "  \x1b[1mtab\x1b[0m to queue message";
            let cases = [
                ("running", left, "Pursuing goal (1s)", true),
                ("repainted", left, "Pursuing goal (5s)", true),
                ("completed", left, "Goal achieved (6s)", true),
                (
                    "active token budget",
                    left,
                    "Pursuing goal (1.2K / 8K)",
                    true,
                ),
                (
                    "completed token budget",
                    left,
                    "Goal achieved (1.2K tokens)",
                    true,
                ),
                (
                    "compact queue",
                    "  \x1b[1mtab\x1b[0m to queue",
                    "Pursuing goal",
                    true,
                ),
                ("unrelated suffix", left, "Running another command", false),
                ("truncated goal", left, "Pursuing goal (1s", false),
                (
                    "truncated left",
                    "  \x1b[1mtab\x1b[0m to queu",
                    "Pursuing goal (1s)",
                    false,
                ),
                (
                    "unstyled left",
                    "  tab to queue message",
                    "Pursuing goal (1s)",
                    false,
                ),
            ];
            let fixture = "codex-0.171.0-preview-stalls-goal-staged-tmux-120-1";
            for (name, left, right, complete) in cases {
                let visible_left = left.replace("\x1b[1m", "").replace("\x1b[0m", "");
                let padding = 119 - visible_left.len() - right.len();
                for first_row in [0, 36] {
                    let screen = captured(fixture, first_row, |rows| {
                        rows[43] = format!("{left}{:padding$}{right} ", "");
                    });
                    let result = observe(CodingAgent::Codex, &screen, Some(literal));
                    assert_eq!(
                        result.comparison == Some(CompareOutcome::Complete),
                        complete,
                        "{name}, first row {first_row}"
                    );
                    if complete {
                        assert_eq!(
                            result.region,
                            editable(40, 41),
                            "{name}, first row {first_row}"
                        );
                    }
                    let draft = observe(CodingAgent::Codex, &screen, None);
                    assert_ne!(
                        draft.kind,
                        ObservationKind::ComposerEmpty,
                        "{name}, first row {first_row}"
                    );
                }
            }
        }

        #[test]
        fn codex_queue_footer_uses_native_fields_for_initial_and_staged_checks() {
            let literal = "review the changes";
            let queue = "  tab to queue message";
            let left = queue.replacen("tab", "\x1b[1mtab\x1b[0m", 1);
            let right_width = 119 - queue.len();
            let goal = "Goal achieved (1.2K tokens)";
            let active_goal = "Pursuing goal (1s)";
            let context = "100% context left";
            let goal_padding = right_width - format!("{active_goal} · {context}").chars().count();
            let clipped_queue = |key: &str| {
                let right_width = 119 - 2 - key.len();
                format!("  \x1b[1m{key}\x1b[0m{goal:>right_width$} ")
            };
            let cases = [
                ("clipped key t", clipped_queue("t"), false, false),
                ("clipped key ta", clipped_queue("ta"), false, false),
                ("clipped key tab", clipped_queue("tab"), false, false),
                (
                    "unstyled tab with token suffix",
                    format!("{queue}{goal:>right_width$} "),
                    false,
                    false,
                ),
                (
                    "misplaced goal with token suffix",
                    format!("{left}   {goal}"),
                    false,
                    false,
                ),
                (
                    "right-aligned goal with token suffix",
                    format!("{left}{goal:>right_width$} "),
                    false,
                    true,
                ),
                (
                    "right-aligned context after goal",
                    format!(
                        "{left}{:goal_padding$}\x1b[38;5;5m{active_goal}\x1b[39m · {context} ",
                        ""
                    ),
                    false,
                    true,
                ),
                (
                    "right-aligned context alone",
                    format!("{left}{context:>right_width$} "),
                    false,
                    true,
                ),
                (
                    "shortcut footer with context",
                    format!("{}{context:>87} ", codex_footer()),
                    true,
                    true,
                ),
            ];
            for (name, footer, empty, complete) in cases {
                for start in [0, 36] {
                    let mut rows = vec![String::new(); 44];
                    rows[43] = footer.clone();
                    rows[41] = "\x1b[1m›\x1b[0m \x1b[2mAsk Codex to do anything\x1b[0m".into();
                    let initial = replay(&rows, 44, start, Some((41, 2)), Some(true));
                    assert_eq!(
                        observe(CodingAgent::Codex, &initial, None).kind
                            == ObservationKind::ComposerEmpty,
                        empty,
                        "{name}, first row {start}"
                    );
                    rows[41] = format!("\x1b[1m›\x1b[0m {literal}");
                    let staged = replay(&rows, 44, start, Some((41, 20)), Some(true));
                    assert_eq!(
                        observe(CodingAgent::Codex, &staged, Some(literal)).comparison
                            == Some(CompareOutcome::Complete),
                        complete,
                        "{name}, first row {start}"
                    );
                }
            }
        }

        #[test]
        fn codex_herdr_queue_context_accepts_the_measured_two_cell_inset() {
            let literal = "review the changes";
            let mut rows = vec![String::new(); 44];
            rows[38] = format!("{:125}", "Earlier transcript");
            rows[41] = format!("\x1b[1m›\x1b[0m {literal}");
            rows[43] = format!(
                "  \x1b[1mtab\x1b[0m to queue message{:>101}",
                "100% context left"
            );
            let screen = TerminalState::replay_rows(
                &ScreenCapture {
                    rows: 44,
                    cols: 125,
                    cursor: None,
                    alternate_screen: None,
                    body: format!("{}\n", rows.join("\n")),
                },
                0..44,
            )
            .unwrap();
            let staged = observe(CodingAgent::Codex, &screen, Some(literal));
            assert_eq!(staged.region, editable(41, 42));
            assert_eq!(staged.comparison, Some(CompareOutcome::Complete));
        }

        #[test]
        fn codex_goal_delivery_localizes_each_native_herdr_editor_phase() {
            let literal = concat!(
                "[cafleet msg 1 from 2 2026-11-29T04:30:32.576196+00:00] ",
                "Delivery probe goal. Continue the current task. [cafleet] ",
                "Resume your work if something was still running."
            );
            for (fixture, kind, region, comparison) in [
                (
                    "codex-0.171.0-preview-stalls-control-tmux-120-1",
                    ObservationKind::ComposerEmpty,
                    editable(40, 41),
                    None,
                ),
                (
                    "codex-0.171.0-preview-stalls-goal-empty-herdr-117-1",
                    ObservationKind::ComposerEmpty,
                    editable(40, 41),
                    None,
                ),
                (
                    "codex-0.171.0-preview-stalls-goal-staged-herdr-117-1",
                    ObservationKind::ComposerText,
                    editable(39, 41),
                    Some(CompareOutcome::Complete),
                ),
                (
                    "codex-0.171.0-preview-stalls-goal-submitted-herdr-117-1",
                    ObservationKind::ComposerEmpty,
                    editable(40, 41),
                    None,
                ),
            ] {
                let screen = captured(fixture, 0, |_| {});
                let result = observe(CodingAgent::Codex, &screen, Some(literal));
                assert_eq!(result.kind, kind, "{fixture}");
                assert_eq!(result.region, region, "{fixture}");
                assert_eq!(result.comparison, comparison, "{fixture}");
            }
        }

        #[test]
        fn codex_goal_empty_and_submitted_tmux_frames_agree_with_their_suffix() {
            for fixture in [
                "codex-0.171.0-preview-stalls-goal-empty-tmux-124-1",
                "codex-0.171.0-preview-stalls-goal-submitted-tmux-124-1",
            ] {
                for first_row in [0, 36] {
                    let screen = captured(fixture, first_row, |_| {});
                    let result = observe(CodingAgent::Codex, &screen, None);
                    assert_eq!(
                        result.kind,
                        ObservationKind::ComposerEmpty,
                        "{fixture}: first row {first_row}"
                    );
                    assert_eq!(
                        result.region,
                        editable(44, 45),
                        "{fixture}: first row {first_row}"
                    );
                }
            }
        }

        #[test]
        fn codex_status_item_order_and_absence_preserve_the_staged_draft() {
            let literal = "review the changes";
            for (name, status) in [
                (
                    "default item order",
                    "  GPT-6.2-Sol medium · /tmp/work · Context 10% used",
                ),
                (
                    "reordered items",
                    "  Context 10% used · /tmp/work · GPT-6.2-Sol medium",
                ),
                ("status items absent", ""),
            ] {
                let mut rows = vec![String::new(); 60];
                let editor = if status.is_empty() { 57 } else { 56 };
                rows[usize::from(editor)] = format!("\x1b[1m›\x1b[0m {literal}");
                rows[58] = status.into();
                rows[59] = codex_footer();
                for start in [0, 15] {
                    let screen = replay(&rows, 60, start, Some((editor, 20)), Some(true));
                    let result = observe(CodingAgent::Codex, &screen, Some(literal));
                    assert_eq!(
                        result.region,
                        editable(editor, editor + 1),
                        "{name}, start={start}"
                    );
                    assert_eq!(
                        result.kind,
                        ObservationKind::ComposerText,
                        "{name}, start={start}"
                    );
                    assert_eq!(
                        result.comparison,
                        Some(CompareOutcome::Complete),
                        "{name}, start={start}"
                    );
                }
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
        fn continuation_rows_hold_admission_and_count_in_comparison_on_both_sources() {
            use super::super::{ComposerContext, ComposerPhase, ComposerSource, ExpectedComposer};
            use crate::coding_agent::catalog::ComposerOperation;

            let catalog = ProfileCatalog::bundled();
            for (name, backend, prompt, continuation, cursor_row, staged) in [
                (
                    "Claude cursor home above a draft",
                    CodingAgent::Claude,
                    "❯\u{a0}",
                    "  X",
                    40,
                    "X",
                ),
                (
                    "OpenCode draft above the last bare gutter",
                    CodingAgent::Opencode,
                    "\x1b[38;5;75m┃\x1b[0m draft",
                    "\x1b[38;5;75m┃\x1b[0m ",
                    41,
                    "draft",
                ),
                (
                    "Claude two short lines cannot be a soft wrap",
                    CodingAgent::Claude,
                    "❯\u{a0}ab",
                    "  cd",
                    40,
                    "abcd",
                ),
            ] {
                let mut rows = vec![String::new(); 44];
                rows[40] = prompt.into();
                rows[41] = continuation.into();
                if backend == CodingAgent::Claude {
                    let border = format!("\x1b[38;5;244m{}\x1b[0m", "─".repeat(120));
                    rows[39] = border.clone();
                    rows[42] = border;
                    rows[43] =
                        "  \x1b[38;5;220m⏵⏵ auto mode on\x1b[38;5;246m (shift+tab to cycle)\x1b[0m"
                            .into();
                } else {
                    rows[43] = OPENCODE_CHAT_FOOTER.into();
                }
                let detector = Detector::new(catalog, backend, None);
                let mut terminal = TerminalState::new(TerminalSize {
                    rows: 44,
                    cols: 120,
                })
                .unwrap();
                terminal
                    .feed(format!("{}\x1b[{};3H", rows.join("\r\n"), cursor_row + 1).as_bytes())
                    .unwrap();
                let member = terminal.snapshot();
                assert_ne!(
                    detector.observe(&member).unwrap().kind,
                    ObservationKind::ComposerEmpty,
                    "{name}: member admission"
                );
                assert_ne!(
                    detector
                        .inspect_composer(
                            &member,
                            ComposerContext {
                                source: ComposerSource::Member,
                                phase: ComposerPhase::PreSubmit,
                                operation: ComposerOperation::Prompt,
                                fit_cols: member.cols,
                                expected: Some(ExpectedComposer {
                                    chunks: &[staged],
                                    require_visible_literal: false,
                                }),
                            },
                        )
                        .unwrap()
                        .comparison,
                    CompareOutcome::Complete,
                    "{name}: member comparison"
                );
                for (source, cursor, mode) in [
                    ("tmux", Some((cursor_row, 2)), Some(false)),
                    ("herdr", None, None),
                ] {
                    let screen = replay(&rows, 44, 0, cursor, mode);
                    let result = observe(backend, &screen, Some(staged));
                    assert_eq!(result.region, editable(40, 42), "{name}: {source}");
                    assert_eq!(
                        result.kind,
                        ObservationKind::ComposerText,
                        "{name}: {source}"
                    );
                    assert_ne!(
                        result.comparison,
                        Some(CompareOutcome::Complete),
                        "{name}: {source}"
                    );
                }
            }
        }

        #[test]
        fn opencode_fit_at_minimum_height_reserves_all_editor_boundaries() {
            let catalog = ProfileCatalog::bundled();
            let detector = Detector::new(catalog, CodingAgent::Opencode, None);
            let lines = vec![
                String::new(),
                format!("\x1b[38;5;75m┃\x1b[38;5;255m{:119}\x1b[0m", ""),
                String::new(),
                OPENCODE_CHAT_FOOTER.into(),
            ];
            let mut terminal = TerminalState::new(TerminalSize { rows: 4, cols: 120 }).unwrap();
            terminal
                .feed(format!("{}\x1b[2;3H", lines.join("\r\n")).as_bytes())
                .unwrap();
            let member = detector
                .inspect_member_admission(&terminal.snapshot())
                .unwrap()
                .live_composer()
                .cloned();
            let tmux = replay(&lines, 4, 0, Some((1, 2)), Some(false));
            let herdr = replay(&lines, 4, 0, None, None);
            for (source, geometry) in [
                ("member", member),
                ("tmux", observe(CodingAgent::Opencode, &tmux, None).live),
                ("herdr", observe(CodingAgent::Opencode, &herdr, None).live),
            ] {
                let geometry =
                    geometry.unwrap_or_else(|| panic!("{source}: geometry at minimum height"));
                let one_row = "x".repeat(116);
                let two_rows = format!("{one_row}x");
                assert!(
                    geometry.fits(&one_row, LiteralFraming::Plain, Headroom::Zero),
                    "{source}: one row"
                );
                assert!(
                    !geometry.fits(&two_rows, LiteralFraming::Plain, Headroom::Zero),
                    "{source}: two rows"
                );
                assert!(
                    geometry.fits_visible(&one_row, LiteralFraming::BracketedPaste, Headroom::Zero),
                    "{source}: visible bracketed one-row literal"
                );
                assert!(
                    !geometry.fits_visible(
                        &two_rows,
                        LiteralFraming::BracketedPaste,
                        Headroom::Zero
                    ),
                    "{source}: bracketed text still needs two visible rows"
                );
            }
        }

        #[test]
        fn opencode_compact_idle_requires_measured_width_and_relative_footer_styles() {
            let catalog = ProfileCatalog::bundled();
            let detector = Detector::new(catalog, CodingAgent::Opencode, None);
            let gutter = "239;108;108";
            let secondary = "128;128;128";
            let white = "255;255;255";
            for (name, cols, agent, separator, model, expected) in [
                ("measured compact idle", 57, gutter, secondary, white, true),
                (
                    "compact footer one column past the measured width",
                    58,
                    gutter,
                    secondary,
                    white,
                    false,
                ),
                (
                    "agent color differs from the gutter",
                    57,
                    white,
                    secondary,
                    white,
                    false,
                ),
                (
                    "inconsistent separator color",
                    57,
                    gutter,
                    white,
                    white,
                    false,
                ),
                (
                    "model color matches the separators",
                    57,
                    gutter,
                    secondary,
                    secondary,
                    false,
                ),
            ] {
                let size = TerminalSize { rows: 20, cols };
                let pad = " ".repeat(usize::from(cols));
                let prefix_pad = &pad[1..];
                let mut lines = vec![String::new(); usize::from(size.rows)];
                lines[16] = format!("\x1b[38;2;{white}m{pad}\x1b[0m");
                lines[17] = format!("\x1b[38;2;{gutter}m┃\x1b[38;2;{white}m{prefix_pad}\x1b[0m");
                lines[18] = lines[16].clone();
                lines[19] = format!(
                    "\x1b[38;2;{agent}mcafleet-ask\x1b[38;2;{secondary}m · \
                     \x1b[38;2;{model}mGPT-6 Luna\x1b[38;2;{separator}m · \
                     \x1b[38;2;{secondary}m11.0K (1%) · OpenCode Go\x1b[0m"
                );
                let mut terminal = TerminalState::new(size).unwrap();
                terminal
                    .feed(format!("{}\x1b[18;3H", lines.join("\r\n")).as_bytes())
                    .unwrap();
                let member = detector.observe(&terminal.snapshot()).unwrap();
                let capture = TerminalState::replay_rows(
                    &ScreenCapture {
                        rows: size.rows,
                        cols: size.cols,
                        cursor: None,
                        alternate_screen: None,
                        body: format!("{}\n", lines.join("\n")),
                    },
                    0..size.rows,
                )
                .unwrap();
                let director = observe(CodingAgent::Opencode, &capture, None);
                for (source, kind) in [("member", member.kind), ("Director", director.kind)] {
                    assert_eq!(
                        kind == ObservationKind::ComposerEmpty,
                        expected,
                        "{name}: {source}"
                    );
                }
            }
        }

        #[test]
        fn captured_opencode_compact_idle_admits_on_both_inspection_paths() {
            let backend = CodingAgent::Opencode;
            let screen = replay_as_captured(
                "opencode-2.4.5-composer-259-herdr-director-compact-warm-57",
                |_| {},
                None,
            );
            let detector = Detector::new(ProfileCatalog::bundled(), backend, None);
            assert_eq!(
                detector.observe(&screen).unwrap().kind,
                ObservationKind::ComposerEmpty
            );
            assert_eq!(
                observe(backend, &screen, None).kind,
                ObservationKind::ComposerEmpty
            );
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
        fn native_approval_choices_take_priority_over_director_composer_evidence() {
            for (backend, screen) in [
                (CodingAgent::Claude, native_screen(|_| {}, true)),
                (CodingAgent::Codex, codex_form(|_| {}, None)),
            ] {
                let result = observe(backend, &screen, Some("1. Yes, proceed"));
                assert_eq!(
                    result.kind,
                    ObservationKind::Interaction(InteractionClass::PermissionRequest),
                    "{backend:?}"
                );
                assert_ne!(
                    result.comparison,
                    Some(CompareOutcome::Complete),
                    "{backend:?}"
                );
            }
        }

        #[test]
        fn opencode_startup_editor_is_verified_high_in_the_viewport() {
            for (fixture, top) in [(STARTUP_OPENCODE_TMUX, 3), (STARTUP_OPENCODE_HERDR, 4)] {
                let screen = replay_as_captured(fixture, |_| {}, None);
                let result = observe(CodingAgent::Opencode, &screen, None);
                assert_eq!(result.kind, ObservationKind::ComposerEmpty, "{fixture}");
                assert_eq!(result.region, editable(top, top + 1), "{fixture}");
                assert!(result.live.is_some(), "{fixture}");
            }
        }

        #[test]
        fn opencode_status_text_and_a_prompt_lookalike_do_not_supplant_the_chat_editor() {
            let mut rows = vec![String::new(); 44];
            rows[4] = "\x1b[38;2;118;153;254m┃\x1b[0m \x1b[38;2;128;128;128mAsk anything, / for commands, @ for context…\x1b[0m".into();
            rows[6] = "\x1b[38;2;118;153;254mBuild\x1b[38;2;128;128;128m · \
                       \x1b[38;2;255;255;255mGPT-6 Luna\x1b[38;2;128;128;128m · OpenCode Go · \
                       \x1b[38;2;255;255;255mctrl+p\x1b[38;2;128;128;128m menu\x1b[0m"
                .into();
            rows[39] = rows[4].clone();
            rows[41] = "Build · GPT-6 Luna · OpenCode Go · ctrl+p menu".into();
            for (name, expected) in [
                ("native editor and a status lookalike", editable(4, 5)),
                ("status rows and lookalike only", None),
            ] {
                let screen = replay(&rows, 44, 0, None, None);
                let result = observe(CodingAgent::Opencode, &screen, None);
                assert_eq!(result.region, expected, "{name}");
                assert_eq!(
                    result.kind == ObservationKind::ComposerEmpty,
                    expected.is_some(),
                    "{name}"
                );
                rows[4].clear();
            }
        }

        #[test]
        fn opencode_warmed_editor_distinguishes_native_blank_padding_from_typed_spaces() {
            let padding_style = "\x1b[38;2;255;255;255m";
            let input_style = "\x1b[38;2;238;238;238m";
            for (mux, editor, painted_width, cursor, alternate) in [
                ("tmux", 9, 120, Some((9, 2)), Some(false)),
                ("herdr", 13, 117, None, None),
            ] {
                let mut rows = vec![String::new(); if cursor.is_some() { 44 } else { editor + 3 }];
                rows[editor - 2] = "Build · GPT-6 Luna · 1.3s".into();
                let inset = format!("{padding_style}{:painted_width$}\x1b[0m", "");
                rows[editor - 1] = inset.clone();
                rows[editor + 1] = inset;
                let footer = "\x1b[38;2;92;156;245mBuild\x1b[38;2;128;128;128m · \
                              \x1b[38;2;238;238;238mGPT-6 Luna\x1b[38;2;128;128;128m · \
                              11.9K (1%) · OpenCode Go · \x1b[38;2;238;238;238mctrl+p\
                              \x1b[38;2;128;128;128m menu";
                let footer_width = "Build · GPT-6 Luna · 11.9K (1%) · OpenCode Go · ctrl+p menu"
                    .chars()
                    .count();
                rows[editor + 2] = format!(
                    "{footer}{padding_style}{:width$}\x1b[0m",
                    "",
                    width = painted_width - footer_width
                );
                for (name, paint, expected_empty) in [
                    ("native empty padding", padding_style, true),
                    ("four typed spaces", input_style, false),
                    ("missing editable cells", "", false),
                ] {
                    let prefix = "\x1b[38;2;92;156;245m┃";
                    rows[editor] = if paint.is_empty() {
                        format!("{prefix}{padding_style} \x1b[0m")
                    } else {
                        format!(
                            "{prefix}{padding_style} {paint}    {padding_style}{:width$}\x1b[0m",
                            "",
                            width = painted_width - 6
                        )
                    };
                    let screen = replay(&rows, 44, 0, cursor, alternate);
                    let result = observe(CodingAgent::Opencode, &screen, None);
                    assert_eq!(
                        result.kind == ObservationKind::ComposerEmpty,
                        expected_empty,
                        "{mux}: {name}"
                    );
                    if expected_empty {
                        let top = u16::try_from(editor).unwrap();
                        assert_eq!(result.region, editable(top, top + 1), "{mux}: {name}");
                    }
                }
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
            let cases = [
                (
                    "compact pending",
                    "esc stop",
                    "ctrl+x q",
                    " 1 pending · ",
                    "Build",
                    true,
                ),
                ("compact busy", "esc interrupt", "", "", "Plan", true),
                (
                    "clipped control",
                    "esc stop",
                    "ctrl+x",
                    " 1 pending · ",
                    "Build",
                    false,
                ),
                (
                    "invalid count",
                    "esc stop",
                    "ctrl+x q",
                    " 0 pending · ",
                    "Build",
                    false,
                ),
                (
                    "clipped mode",
                    "esc stop",
                    "ctrl+x q",
                    " 1 pending · ",
                    "Buil",
                    false,
                ),
                (
                    "shell mode",
                    "esc stop",
                    "ctrl+x q",
                    " 1 pending · ",
                    "Shell",
                    false,
                ),
            ];
            for (name, busy, queue, count, mode, complete) in cases {
                rows[48] = format!(
                    "\x1b[38;2;55;90;139m🯦\x1b[38;2;255;255;255m \x1b[38;2;238;238;238m{busy}\x1b[38;2;128;128;128m · \x1b[38;2;238;238;238m{queue}\x1b[38;2;128;128;128m{count}\x1b[38;2;92;156;245m{mode}\x1b[38;2;128;128;128m · \x1b[38;2;238;238;238mSeaglass Alpha Free\x1b[0m"
                );
                if name == "clipped mode" {
                    let end = rows[48].find("Buil").unwrap() + "Buil".len();
                    rows[48].truncate(end);
                }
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

        const OPENCODE_PALETTES: [(&str, &str, &str); 2] = [
            ("2.3 palette", "92;156;245", "238;238;238"),
            ("2.4 palette", "118;153;254", "255;255;255"),
        ];

        #[test]
        fn opencode_footer_is_recognized_by_relative_styling_in_every_theme_palette() {
            let literal = "check the test results";
            let s = "\x1b[38;2;128;128;128m";
            for (palette, gutter, key) in OPENCODE_PALETTES {
                let g = format!("\x1b[38;2;{gutter}m");
                let k = format!("\x1b[38;2;{key}m");
                let mode = format!("{g}Build{s} · {k}GPT-6 Luna{s} · OpenCode Go · ");
                let menu = format!("{k}ctrl+p{s} menu");
                let busy = format!("{g}🯦{k} esc interrupt{s} · ");
                let cases = [
                    ("idle", format!("{mode}{menu}"), true),
                    ("busy", format!("{busy}{mode}{menu}"), true),
                    (
                        "pending",
                        format!("{busy}{k}ctrl+x q{s} 1 pending · {mode}{menu}"),
                        true,
                    ),
                    (
                        "compact busy",
                        format!("{busy}{g}Build{s} · {k}GPT-6 Luna"),
                        true,
                    ),
                    (
                        "mode name off the gutter colour",
                        format!("{k}Build{s} · {k}GPT-6 Luna{s} · OpenCode Go · {menu}"),
                        false,
                    ),
                    (
                        "menu key in the secondary colour",
                        format!("{mode}ctrl+p menu"),
                        false,
                    ),
                    (
                        "interrupt key in the secondary colour",
                        format!("{g}🯦{s} esc interrupt · {mode}{menu}"),
                        false,
                    ),
                    (
                        "unstyled",
                        "Build · GPT-6 Luna · OpenCode Go · ctrl+p menu".to_owned(),
                        false,
                    ),
                ];
                for (name, footer, located) in cases {
                    let mut rows = vec![String::new(); 50];
                    rows[46] = format!("{g}┃\x1b[38;2;255;255;255m {k}{literal}\x1b[0m");
                    rows[48] = format!("{footer}\x1b[0m");
                    let screen = replay(&rows, 50, 0, Some((46, 24)), Some(false));
                    let result = observe(CodingAgent::Opencode, &screen, Some(literal));
                    assert_eq!(
                        result.comparison == Some(CompareOutcome::Complete),
                        located,
                        "{palette}: {name}: {:?}",
                        result.kind
                    );
                }
            }
        }

        #[test]
        fn opencode_spaces_drawn_like_the_margin_are_held_only_where_the_cursor_shows_them() {
            let margin = "\x1b[38;2;255;255;255m";
            for (mux, cursor, alternate, expected_empty) in [
                (
                    "tmux cursor after the spaces",
                    Some((9, 6)),
                    Some(false),
                    false,
                ),
                ("cursor-free herdr", None, None, true),
            ] {
                let (_, gutter, key) = OPENCODE_PALETTES[1];
                let mut rows = vec![String::new(); 12];
                rows[8] = format!("{margin}{:120}\x1b[0m", "");
                rows[9] = format!("\x1b[38;2;{gutter}m┃{margin} {:118}\x1b[0m", "");
                rows[10] = rows[8].clone();
                rows[11] = format!(
                    "\x1b[38;2;{gutter}mBuild\x1b[38;2;128;128;128m · \x1b[38;2;{key}mGPT-6 Luna\
                     \x1b[38;2;128;128;128m · OpenCode Go · \x1b[38;2;{key}mctrl+p\
                     \x1b[38;2;128;128;128m menu{margin}{:63}\x1b[0m",
                    ""
                );
                let screen = replay(&rows, 12, 0, cursor, alternate);
                let result = observe(CodingAgent::Opencode, &screen, None);
                assert_eq!(
                    result.kind == ObservationKind::ComposerEmpty,
                    expected_empty,
                    "{mux}: {:?}",
                    result.kind
                );
            }
        }

        #[test]
        fn opencode_director_holds_when_chat_mode_or_positive_empty_evidence_is_missing() {
            let cases = [
                (
                    "working bare editor on tmux",
                    replay_as_captured(
                        "opencode-2.3.2-composer-geometry-working-empty-tmux-12x120-1",
                        |_| {},
                        None,
                    ),
                ),
                (
                    "working bare editor on herdr",
                    replay_as_captured(
                        "opencode-2.3.2-composer-geometry-working-empty-herdr-12x119-1",
                        |_| {},
                        None,
                    ),
                ),
                (
                    "native shell mode",
                    replay_as_captured("opencode-2.2.7-shell-mode-tmux-120-1", |_| {}, None),
                ),
                (
                    "footer with no editor",
                    replay_as_captured(STARTUP_OPENCODE_HERDR, |rows| rows[4].clear(), None),
                ),
                (
                    "mode footer absent",
                    replay_as_captured(STARTUP_OPENCODE_TMUX, |rows| rows[5].clear(), None),
                ),
                (
                    "whitespace draft with cursor restored",
                    replay_as_captured(
                        STARTUP_OPENCODE_TMUX,
                        |rows| rows[3] = "┃     ".into(),
                        Some((3, 2)),
                    ),
                ),
                (
                    "whitespace draft without a cursor",
                    replay_as_captured(
                        STARTUP_OPENCODE_HERDR,
                        |rows| rows[4] = "┃     ".into(),
                        None,
                    ),
                ),
            ];
            for (name, screen) in cases {
                let result = observe(CodingAgent::Opencode, &screen, None);
                assert_ne!(result.kind, ObservationKind::ComposerEmpty, "{name}");
            }
        }

        fn repainted_index(index: u64) -> u64 {
            if index < 16 {
                index
            } else {
                16 + (index - 16 + 101) % 240
            }
        }

        fn repainted_rgb(r: u64, g: u64, b: u64) -> (u64, u64, u64) {
            (g ^ 0x55, b ^ 0xaa, r ^ 0x33)
        }

        /// `line` with every indexed and RGB colour of its SGR sequences mapped one-to-one to
        /// another theme palette, so colours that matched still match and colours that differed
        /// still differ.
        fn repaint_line(line: &str) -> String {
            static SGR: std::sync::LazyLock<regex::Regex> =
                std::sync::LazyLock::new(|| regex::Regex::new(r"\x1b\[([0-9;]*)m").unwrap());
            SGR.replace_all(line, |caps: &regex::Captures| {
                let params = caps[1].split(';').collect::<Vec<_>>();
                let mut out = Vec::new();
                let mut index = 0;
                while index < params.len() {
                    let number = |offset: usize| params[index + offset].parse::<u64>().unwrap();
                    match (params[index], params.get(index + 1)) {
                        ("38" | "48", Some(&"5")) => {
                            out.push(format!(
                                "{};5;{}",
                                params[index],
                                repainted_index(number(2))
                            ));
                            index += 3;
                        }
                        ("38" | "48", Some(&"2")) => {
                            let (r, g, b) = repainted_rgb(number(2), number(3), number(4));
                            out.push(format!("{};2;{r};{g};{b}", params[index]));
                            index += 5;
                        }
                        (param, _) => {
                            out.push(param.to_owned());
                            index += 1;
                        }
                    }
                }
                format!("\x1b[{}m", out.join(";"))
            })
            .into_owned()
        }

        fn repaint_colour(colour: &mut serde_json::Value) {
            match colour["kind"].as_str().unwrap() {
                "indexed" => {
                    colour["index"] = repainted_index(colour["index"].as_u64().unwrap()).into();
                }
                "rgb" => {
                    let channel = |key: &str| colour[key].as_u64().unwrap();
                    let (r, g, b) = repainted_rgb(channel("r"), channel("g"), channel("b"));
                    colour["r"] = r.into();
                    colour["g"] = g.into();
                    colour["b"] = b.into();
                }
                other => panic!("unknown fixture colour kind {other}"),
            }
        }

        fn repaint_fixture(screen: &serde_json::Value) -> serde_json::Value {
            let mut screen = screen.clone();
            for line in screen["lines"].as_array_mut().unwrap() {
                *line = repaint_line(line.as_str().unwrap()).into();
            }
            for (runs, key) in [("cell_styles", "foreground"), ("cell_backgrounds", "bg")] {
                for run in screen
                    .get_mut(runs)
                    .and_then(serde_json::Value::as_array_mut)
                    .into_iter()
                    .flatten()
                {
                    if let Some(colour) = run.get_mut(key).filter(|colour| !colour.is_null()) {
                        repaint_colour(colour);
                    }
                }
            }
            screen
        }

        #[test]
        fn director_editors_keep_their_classification_in_a_repainted_theme_palette() {
            let files = crate::coding_agent::catalog::test_support::bundled_files();
            let mut located = 0;
            let mut changed = Vec::new();
            for &backend in CodingAgent::all() {
                if ProfileCatalog::bundled()
                    .director_profile(backend)
                    .is_none()
                {
                    continue;
                }
                for (id, value) in files[backend.name()]["screens"].as_object().unwrap() {
                    let original = observe(backend, &replay_as_captured(id, |_| {}, None), None);
                    if original.region.is_none() {
                        continue;
                    }
                    located += 1;
                    let repainted = observe(
                        backend,
                        &crate::coding_agent::detector::test_support::replay_fixture_value(
                            &repaint_fixture(value),
                            |_| {},
                            fixture_alternate(value),
                            None,
                        ),
                        None,
                    );
                    if (repainted.kind, repainted.region) != (original.kind, original.region) {
                        changed.push(format!(
                            "{id}: {:?} {:?} became {:?} {:?}",
                            original.kind, original.region, repainted.kind, repainted.region
                        ));
                    }
                }
            }
            assert!(located > 0, "some bundled screen locates a Director editor");
            assert!(changed.is_empty(), "{changed:#?}");
        }

        #[test]
        fn opencode_native_full_and_compact_busy_footers_localize_a_staged_preview() {
            let literal = "check the test results";
            for (fixture, editor) in [
                ("opencode-2.3.2-preview-stalls-full-busy-tmux-124-1", 22),
                (
                    "opencode-2.3.2-preview-stalls-compact-pending-tmux-80-1",
                    47,
                ),
                ("opencode-2.3.2-preview-stalls-compact-busy-herdr-78-1", 44),
            ] {
                let screen = captured(fixture, 0, |rows| {
                    rows[editor] = format!(
                        "\x1b[38;2;92;156;245m┃\x1b[38;2;255;255;255m \x1b[38;2;238;238;238m{literal}\x1b[0m"
                    );
                });
                let result = observe(CodingAgent::Opencode, &screen, Some(literal));
                assert_eq!(result.kind, ObservationKind::ComposerText, "{fixture}");
                let top = u16::try_from(editor).unwrap();
                assert_eq!(result.region, editable(top, top + 1), "{fixture}");
                assert_eq!(
                    result.comparison,
                    Some(CompareOutcome::Complete),
                    "{fixture}"
                );
            }
        }
    }

    #[test]
    fn codex_scroll_arrows_use_the_faint_gutter_cell() {
        use crate::coding_agent::CodingAgent;
        use crate::coding_agent::catalog::{CompareOutcome, ProfileCatalog};
        use crate::coding_agent::detector::{Detector, test_support::screen_of};

        let detector = Detector::new(ProfileCatalog::bundled(), CodingAgent::Codex, None);
        let read = |draft: &str, decoration: &str| {
            let paint = format!("\x1b[?1049h\x1b[20;1H› {draft}{decoration}\x1b[20;7H");
            detector
                .composer_text(&screen_of(paint.as_bytes()))
                .unwrap()
                .unwrap()
        };
        let arrow = read("move ↑", "");
        assert_eq!(arrow.compare(&["move ↑"]), CompareOutcome::Complete);
        assert_eq!(arrow.compare(&["move"]), CompareOutcome::Contradicts);
        for arrow in ['↑', '↓'] {
            let gutter = format!("\x1b[20;80H\x1b[2m{arrow}\x1b[0m");
            assert_eq!(
                read("move", &gutter).compare(&["move"]),
                CompareOutcome::Partial
            );
        }
    }

    #[test]
    fn codex_reads_the_scroll_gutter_of_a_narrower_herdr_pty() {
        use crate::coding_agent::CodingAgent;
        use crate::coding_agent::catalog::{CompareOutcome, ProfileCatalog};
        use crate::coding_agent::detector::Detector;
        use crate::multiplexer::ScreenCapture;
        use crate::runtime::TerminalState;

        let detector = Detector::new(ProfileCatalog::bundled(), CodingAgent::Codex, None);
        for (body, expected) in [
            (
                format!("{:<79}\x1b[2m↑\x1b[0m\n\n", "› move"),
                CompareOutcome::Partial,
            ),
            (format!("{:<80}\n\n", "› move"), CompareOutcome::Complete),
        ] {
            let screen = TerminalState::replay(&ScreenCapture {
                rows: 12,
                cols: 122,
                cursor: None,
                alternate_screen: None,
                body,
            })
            .unwrap();
            assert_eq!((screen.cols, screen.painted_cols), (122, 80));
            let text = detector.composer_text(&screen).unwrap().unwrap();
            assert_eq!(text.compare(&["move"]), expected);
        }
    }

    use crate::broker::runtime::InteractionClass;
    use crate::broker::runtime::PermissionDecision;
    use crate::coding_agent::catalog::test_support::synthetic_definitions as definitions;
    use crate::coding_agent::catalog::test_support::*;
    use crate::coding_agent::catalog::*;
    use crate::coding_agent::detector::test_support::*;
    use crate::coding_agent::detector::*;
    use crate::runtime::*;
    use serde_json::Value;
    use serde_json::json;

    /// The Claude auto-tip permission form; `padding` written spaces follow the question and
    /// operation rows, as Claude leaves them when it repaints only the changed cells of a row
    /// that was earlier wider.
    fn auto_tip_form(padding: usize) -> ScreenSnapshot {
        let pad = " ".repeat(padding);
        let separator = "╌".repeat(120);
        let rows = [
            " Bash command".to_owned(),
            " Tip: auto mode handles these prompts for you — choose \"switch to auto mode\" below"
                .to_owned(),
            " Create empty file wp-mark".to_owned(),
            separator.clone(),
            format!(" touch wp-mark{pad}"),
            separator,
            format!(" Do you want to proceed?{pad}"),
            " ❯ 1. Yes".to_owned(),
            "   2. Yes, and always allow access to /tmp/x from this project".to_owned(),
            "   3. Yes, and switch to auto mode · auto mode handles these prompts for you"
                .to_owned(),
            "   4. No".to_owned(),
            String::new(),
            " Esc to cancel · Tab to amend".to_owned(),
        ];
        let bytes = format!(
            "\x1b[?1049h\x1b[2J\x1b[13;1H{}\x1b[20;2H",
            rows.join("\r\n")
        );
        let mut terminal = TerminalState::new(TerminalSize {
            rows: 35,
            cols: 149,
        })
        .unwrap();
        terminal.feed(bytes.as_bytes()).unwrap();
        terminal.snapshot()
    }

    #[test]
    fn bundled_claude_auto_tip_form_with_written_padding_rows_keeps_its_request_identity() {
        let catalog = ProfileCatalog::bundled();
        let detector = Detector::new(catalog, CodingAgent::Claude, Some("2.1.308"));
        let clean = detector.observe(&auto_tip_form(0)).unwrap();
        assert_eq!(
            clean.kind,
            ObservationKind::Interaction(InteractionClass::PermissionRequest)
        );
        assert_eq!(clean.rule_id, "claude-bash-permission-auto-tip");
        assert_eq!(clean.raw_evidence["operation"], "touch wp-mark");
        let padded = detector.observe(&auto_tip_form(40)).unwrap();
        assert_eq!(padded.kind, clean.kind, "padding keeps the form detected");
        assert_eq!(padded.rule_id, clean.rule_id);
        assert_eq!(
            padded.raw_evidence["operation"],
            clean.raw_evidence["operation"]
        );
        assert_eq!(
            padded.raw_evidence["operation_rows"],
            clean.raw_evidence["operation_rows"]
        );
        assert_eq!(
            padded.raw_evidence["choices"],
            clean.raw_evidence["choices"]
        );
        assert!(
            padded.fingerprint == clean.fingerprint,
            "written padding does not change the request identity"
        );
    }

    const READ_OUTSIDE: &str = "claude-2.1.309-read-outside-permission-1";
    const READ_OUTSIDE_RULE: &str = "claude-read-outside-permission";
    const AUTO_IDLE: &str = "claude-2.1.337-composer-259-tmux-member-warm-120";

    fn read_outside_screen(
        change: impl FnOnce(&mut Vec<String>),
        alternate: bool,
    ) -> ScreenSnapshot {
        replay_fixture_value(bundled_fixture_value(READ_OUTSIDE), change, alternate, None)
    }

    #[test]
    fn bundled_claude_read_outside_dialog_with_trailing_repaint_padding_keeps_its_request_identity()
    {
        let clean = observe_bundled(
            CodingAgent::Claude,
            "2.1.309",
            &read_outside_screen(|_| {}, true),
        );
        assert_eq!(
            clean.kind,
            ObservationKind::Interaction(InteractionClass::PermissionRequest)
        );
        assert_eq!(clean.rule_id, READ_OUTSIDE_RULE);
        assert_eq!(clean.match_evidence, MatchEvidence::Complete);
        let padded = observe_bundled(
            CodingAgent::Claude,
            "2.1.309",
            &read_outside_screen(
                |lines| {
                    for row in [16, 18, 27, 28, 29, 30, 31, 33] {
                        lines[row].push_str(&" ".repeat(40));
                    }
                },
                true,
            ),
        );
        assert_eq!(padded.kind, clean.kind, "padding keeps the dialog detected");
        assert_eq!(padded.rule_id, clean.rule_id);
        assert_eq!(padded.match_evidence, MatchEvidence::Complete);
        for field in ["operation", "operation_rows", "choices"] {
            assert_eq!(
                padded.raw_evidence[field], clean.raw_evidence[field],
                "{field}"
            );
        }
        assert!(
            padded.fingerprint == clean.fingerprint,
            "written padding does not change the request identity"
        );
    }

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

    #[test]
    fn permission_inspection_answer_match_uses_complete_current_rule_choice_and_focus() {
        let catalog =
            crate::coding_agent::catalog::test_support::load(&inspection_fixture_definition())
                .unwrap();
        let detector = Detector::new(&catalog, CodingAgent::Codex, Some("0.0.1-synthetic"));
        let plan = catalog
            .answer_plan(
                CodingAgent::Codex,
                "synthetic-permission",
                &AnswerKey::Decision(PermissionDecision::Allow),
            )
            .unwrap();
        let mut terminal = TerminalState::new(TerminalSize { rows: 24, cols: 80 }).unwrap();
        terminal
            .feed(&inspection_fixture_form(
                "private operation",
                "synthetic-only",
            ))
            .unwrap();
        let screen = terminal.snapshot();
        let observation = detector.observe(&screen).unwrap();
        let matched = detector.match_answer(&screen, &plan).unwrap().unwrap();
        assert_eq!(
            observation.kind,
            ObservationKind::Interaction(InteractionClass::PermissionRequest)
        );
        assert!(Some(matched.semantic()) == observation.fingerprint.as_ref());
        assert_eq!(
            matched.choices(),
            &["Allow once".to_owned(), "Deny once".to_owned()]
        );
        assert_eq!(matched.output_seq(), screen.screen_seq);
        assert_eq!(matched.plan().choice_id(), "allow-once");
        let focus = matched.focus().to_owned();
        assert!(!focus.is_empty());
        terminal
            .feed(&inspection_fixture_form(
                "private operation",
                "synthetic-other",
            ))
            .unwrap();
        let other = detector
            .match_answer(&terminal.snapshot(), &plan)
            .unwrap()
            .unwrap();
        assert!(other.semantic() == matched.semantic());
        assert_ne!(other.focus(), focus);
        for form in ["missing-focus", "synthetic-alt"] {
            terminal
                .feed(&inspection_fixture_form("private operation", form))
                .unwrap();
            assert!(
                detector
                    .match_answer(&terminal.snapshot(), &plan)
                    .unwrap()
                    .is_none()
            );
        }
        terminal
            .feed(&inspection_fixture_form(
                "private operation",
                "synthetic-only",
            ))
            .unwrap();
        terminal.feed(b"\x1b[21;1H  Allow once").unwrap();
        assert!(
            detector
                .match_answer(&terminal.snapshot(), &plan)
                .unwrap()
                .is_none()
        );
    }

    const CLAUDE_VERSION: &str = "2.1.302";

    fn native_screen(change: impl FnOnce(&mut Vec<String>), alternate: bool) -> ScreenSnapshot {
        replay_fixture_value(
            bundled_fixture_value("claude-2.1.302-default-permission-1"),
            change,
            alternate,
            None,
        )
    }
    #[test]
    fn bundled_claude_detector_replays_the_native_permission_fixture_from_unmasked_rows() {
        let screen = native_screen(|_| {}, true);
        let observation = observe_bundled(CodingAgent::Claude, CLAUDE_VERSION, &screen);
        assert_eq!(
            observation.kind,
            ObservationKind::Interaction(InteractionClass::PermissionRequest)
        );
        assert_eq!(observation.match_evidence, MatchEvidence::Complete);
        assert_eq!(
            observation.raw_evidence["operation"],
            "/private/tmp/cafleet-194/cells-002/permission-probe allow"
        );
        assert_eq!(observation.raw_evidence["operation_rows"], 1);
        assert_eq!(observation.raw_evidence["choices"], json!(["Yes", "No"]));
        assert!(!observation.verified_noninteraction);
        let region = observation
            .matched_region
            .expect("a permission match locates its live region");
        assert!(
            region.top >= 12,
            "detection region lies below the masked header: {region:?}"
        );
        assert!(region.top <= 14 && region.bottom >= 26, "{region:?}");
        let replay = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &native_screen(|_| {}, true),
        );
        assert!(observation.fingerprint.is_some());
        assert!(replay.fingerprint == observation.fingerprint);
    }

    #[test]
    fn bundled_claude_detector_rejects_copies_that_are_not_the_live_permission_form() {
        let permission = ObservationKind::Interaction(InteractionClass::PermissionRequest);
        assert_primary_matches_alternate(
            "permission form",
            &observe_bundled(
                CodingAgent::Claude,
                CLAUDE_VERSION,
                &native_screen(|_| {}, false),
            ),
            &observe_bundled(
                CodingAgent::Claude,
                CLAUDE_VERSION,
                &native_screen(|_| {}, true),
            ),
        );
        let unfocused = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &native_screen(|lines| lines[23] = lines[23].replace('❯', " "), true),
        );
        assert_ne!(unfocused.kind, permission, "form without a focus marker");
        let broadened = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &native_screen(
                |lines| {
                    lines[23].clear();
                    lines[26].clear();
                },
                true,
            ),
        );
        assert_ne!(broadened.kind, permission, "only broadened choices remain");
        let headless = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &native_screen(|lines| lines[14].clear(), true),
        );
        assert_ne!(headless.kind, permission, "form without its heading");
    }

    const WRAPPED_OPERATION: &str =
        "/tmp/cafleet-194/claude-wrap-cells-001/permission-\nprobe allow";
    const WRAPPED_COMMAND: &str = "/tmp/cafleet-194/claude-wrap-cells-001/permission-probe allow";

    fn wrapped_screen(change: impl FnOnce(&mut Vec<String>), alternate: bool) -> ScreenSnapshot {
        replay_fixture_value(
            bundled_fixture_value("claude-2.1.302-wrapped-permission-1"),
            change,
            alternate,
            None,
        )
    }

    // Replaces the 120-column fixture's single operation row (row 18) with `rows`, taking the extra
    // rows from the empty masked header so every later row keeps its position.
    fn native_with_operation_rows(rows: &[&str]) -> ScreenSnapshot {
        native_screen(
            |lines| {
                let at = 18 - (rows.len() - 1);
                lines.drain(0..rows.len() - 1);
                lines.remove(at);
                for (offset, &row) in rows.iter().enumerate() {
                    lines.insert(at + offset, row.to_owned());
                }
            },
            true,
        )
    }

    fn unwrapped_rendering(operation: &str) -> ScreenSnapshot {
        native_with_operation_rows(&[&format!(" {operation}")])
    }

    fn assert_claude_request(observation: &ScreenObservation, operation: &str) {
        assert_eq!(
            observation.kind,
            ObservationKind::Interaction(InteractionClass::PermissionRequest),
            "{operation}"
        );
        assert_eq!(
            observation.match_evidence,
            MatchEvidence::Complete,
            "{operation}"
        );
        assert_eq!(observation.rule_id, "claude-bash-permission");
        assert_eq!(observation.raw_evidence["native_version"], CLAUDE_VERSION);
        assert_eq!(observation.raw_evidence["operation"], operation);
        assert_eq!(
            observation.raw_evidence["operation_rows"],
            operation.split('\n').count(),
            "each displayed operation row is one line: {operation}"
        );
        assert_eq!(observation.raw_evidence["choices"], json!(["Yes", "No"]));
        assert!(observation.fingerprint.is_some());
        assert!(!observation.verified_noninteraction);
    }

    #[test]
    fn bundled_claude_detects_the_wrapped_native_form_and_reports_its_displayed_operation_rows() {
        let observation = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &wrapped_screen(|_| {}, true),
        );
        assert_claude_request(&observation, WRAPPED_OPERATION);
        let region = observation
            .matched_region
            .expect("a wrapped permission match locates its live region");
        assert_eq!(
            (region.top, region.bottom),
            (17, 36),
            "the region runs from the heading to the closing line: {region:?}"
        );
    }

    #[test]
    fn bundled_claude_wrapped_identity_follows_the_displayed_rows_so_a_rewrap_replaces_it() {
        let wrapped = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &wrapped_screen(|_| {}, true),
        );
        let unwrapped = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &unwrapped_rendering(WRAPPED_COMMAND),
        );
        assert_claude_request(&unwrapped, WRAPPED_COMMAND);
        assert!(
            wrapped.fingerprint != unwrapped.fingerprint,
            "the 52-column and 120-column renderings display different rows"
        );
        assert!(
            wrapped.fingerprint
                == observe_bundled(
                    CodingAgent::Claude,
                    CLAUDE_VERSION,
                    &wrapped_screen(|_| {}, true)
                )
                .fingerprint,
            "a redraw of the same displayed rows keeps the identity"
        );
        let native = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &native_screen(|_| {}, true),
        );
        let rewrapped = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &wrapped_screen(
                |lines| {
                    lines[22] = " /private/tmp/cafleet-194/cells-002/permission-prob".into();
                    lines[23] = " e allow".into();
                },
                true,
            ),
        );
        assert_claude_request(
            &rewrapped,
            "/private/tmp/cafleet-194/cells-002/permission-prob\ne allow",
        );
        assert!(
            rewrapped.fingerprint != native.fingerprint,
            "the native 120-column request rewrapped at 52 columns is a new episode"
        );
        let rows = [
            " /tmp/cafleet-194/claude-wrap-cells-001",
            " permission-probe allow",
        ];
        let narrow = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &wrapped_screen(
                |lines| {
                    lines[22] = rows[0].into();
                    lines[23] = rows[1].into();
                },
                true,
            ),
        );
        assert_claude_request(
            &narrow,
            "/tmp/cafleet-194/claude-wrap-cells-001\npermission-probe allow",
        );
    }

    #[test]
    fn bundled_claude_plain_operation_rows_keep_their_line_break_wherever_a_row_ends() {
        let full = " /tmp/cafleet-194/claude-wrap-cells-001/permission-";
        let full_at_space = " /tmp/cafleet-194/claude-wrap-cells-001/probe-boxes";
        for row in [full, full_at_space] {
            assert_eq!(row.chars().count(), 51, "reaches the last usable column");
        }
        for (first, second) in [
            (
                " /tmp/cafleet-194/claude-wrap-cells-001",
                " permission-probe allow",
            ),
            (full, " probe allow"),
            (full_at_space, " allow"),
        ] {
            let observation = observe_bundled(
                CodingAgent::Claude,
                CLAUDE_VERSION,
                &wrapped_screen(
                    |lines| {
                        lines[22] = first.into();
                        lines[23] = second.into();
                    },
                    true,
                ),
            );
            assert_claude_request(&observation, &format!("{}\n{}", &first[1..], &second[1..]));
        }
        for filler in [28, 27] {
            let row = format!(" /tmp/cafleet-194/界界/{}", "a".repeat(filler));
            assert_eq!(
                row.chars().count() + 2,
                23 + filler,
                "each 界 occupies two display cells"
            );
            let observation = observe_bundled(
                CodingAgent::Claude,
                CLAUDE_VERSION,
                &wrapped_screen(
                    |lines| {
                        lines[22] = row;
                        lines[23] = " b allow".into();
                    },
                    true,
                ),
            );
            assert_claude_request(
                &observation,
                &format!("/tmp/cafleet-194/界界/{}\nb allow", "a".repeat(filler)),
            );
        }
    }

    #[test]
    fn bundled_claude_operation_rows_remove_exactly_one_margin_space() {
        for (rows, operation) in [
            (
                &["  indented continuation", " plain"][..],
                " indented continuation\nplain",
            ),
            (
                &[" │ echo plain bar", " │ next"][..],
                "│ echo plain bar\n│ next",
            ),
        ] {
            let observation = observe_bundled(
                CodingAgent::Claude,
                CLAUDE_VERSION,
                &native_with_operation_rows(rows),
            );
            assert_claude_request(&observation, operation);
        }
    }

    #[test]
    fn bundled_claude_operation_is_only_the_rows_between_the_dashed_rules() {
        let base = " Run the permission probe with the allow argument";
        let description = format!("{base}{}", "x".repeat(51 - base.chars().count()));
        let observation = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &wrapped_screen(|lines| lines[20] = description, true),
        );
        assert_claude_request(&observation, WRAPPED_OPERATION);
    }

    #[test]
    fn bundled_claude_synthetic_boxed_operation_rows_keep_their_gutter_and_each_line_break() {
        for rows in [
            &[
                " │ /tmp/cafleet-194/claude-wrap-cells-001/permission-probe",
                " │ allow",
            ][..],
            &[
                " │ /tmp/cafleet-194/claude-wrap-cells-001/permission-probe",
                " │ allow --reason",
                " │ boxed",
            ][..],
        ] {
            let operation = rows
                .iter()
                .map(|row| row.strip_prefix(' ').unwrap())
                .collect::<Vec<_>>()
                .join("\n");
            let boxed = observe_bundled(
                CodingAgent::Claude,
                CLAUDE_VERSION,
                &native_with_operation_rows(rows),
            );
            assert_claude_request(&boxed, &operation);
            assert_eq!(boxed.raw_evidence["operation_rows"], rows.len());
            let command = operation.replace("\n│ ", " ").replacen("│ ", "", 1);
            assert!(
                boxed.fingerprint
                    != observe_bundled(
                        CodingAgent::Claude,
                        CLAUDE_VERSION,
                        &unwrapped_rendering(&command)
                    )
                    .fingerprint,
                "a boxed wrap of {} rows is width-dependent",
                rows.len()
            );
        }
    }

    #[test]
    fn bundled_claude_boxed_row_reaching_the_last_usable_column_keeps_its_line_break() {
        let wide_path = format!("/tmp/cafleet-194/{}/permission-probe", "w".repeat(82));
        let wide_row = format!(" │ {wide_path}");
        assert_eq!(wide_row.chars().count(), 119, "reaches column 119 of 120");
        let wide = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &native_with_operation_rows(&[&wide_row, " │ allow"]),
        );
        assert_claude_request(&wide, &format!("│ {wide_path}\n│ allow"));
        let narrow_row = " │ /tmp/cafleet-194/claude-wrap-cells-001/probe-box";
        assert_eq!(narrow_row.chars().count(), 51, "reaches column 51 of 52");
        let narrow = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &wrapped_screen(
                |lines| {
                    lines[22] = narrow_row.into();
                    lines[23] = " │ allow".into();
                },
                true,
            ),
        );
        assert_claude_request(
            &narrow,
            "│ /tmp/cafleet-194/claude-wrap-cells-001/probe-box\n│ allow",
        );
    }

    #[test]
    fn bundled_claude_multi_line_operation_keeps_its_lines_in_the_plain_and_boxed_shapes() {
        let plain = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &wrapped_screen(
                |lines| {
                    lines[22] = " echo ok # cleanup".into();
                    lines[23] = " rm -rf ~/x".into();
                },
                true,
            ),
        );
        let unwrapped_plain = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &native_with_operation_rows(&[" echo ok # cleanup", " rm -rf ~/x"]),
        );
        let boxed = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &native_with_operation_rows(&[" │ echo ok # cleanup", " │ rm -rf ~/x"]),
        );
        let one_line = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &unwrapped_rendering("echo ok # cleanup rm -rf ~/x"),
        );
        for (shape, observation, operation) in [
            (
                "plain at 52 columns",
                &plain,
                "echo ok # cleanup\nrm -rf ~/x",
            ),
            (
                "plain at 120 columns",
                &unwrapped_plain,
                "echo ok # cleanup\nrm -rf ~/x",
            ),
            (
                "boxed at 120 columns",
                &boxed,
                "│ echo ok # cleanup\n│ rm -rf ~/x",
            ),
        ] {
            assert_claude_request(observation, operation);
            assert!(
                observation.fingerprint != one_line.fingerprint,
                "{shape} never reads as one commented-out line"
            );
        }
        assert!(plain.fingerprint == unwrapped_plain.fingerprint);
        assert!(
            plain.fingerprint != boxed.fingerprint,
            "the boxed rows display their gutter"
        );
    }

    const BOXED_PATH: &str =
        "/tmp/cafleet-194/claude-boxed-cells-089-wide-operation-probe-01/permission-probe";
    const BOXED_SINGLE_ROW_COMMAND: &str =
        "/tmp/cafleet-194/claude-boxed-cells-120-wide-operation-probe-01/permission-probe allow";

    #[test]
    fn bundled_claude_detects_the_native_boxed_form_and_reports_its_displayed_gutter_rows() {
        let screen = replay_fixture_value(
            bundled_fixture_value("claude-2.1.302-boxed-permission-1"),
            |_| {},
            true,
            None,
        );
        let observation = observe_bundled(CodingAgent::Claude, CLAUDE_VERSION, &screen);
        let operation = format!("│ {BOXED_PATH}\n│ allow");
        assert_claude_request(&observation, &operation);
        assert_eq!(observation.raw_evidence["operation_rows"], 2);
        let region = observation
            .matched_region
            .expect("a boxed permission match locates its live region");
        assert_eq!((region.top, region.bottom), (17, 35), "{region:?}");
        assert!(
            observation.fingerprint
                != observe_bundled(
                    CodingAgent::Claude,
                    CLAUDE_VERSION,
                    &unwrapped_rendering(&format!("{BOXED_PATH} allow"))
                )
                .fingerprint,
            "a boxed wrap is width-dependent"
        );
        let cleared = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &replay_fixture_value(
                bundled_fixture_value("claude-2.1.302-boxed-permission-1"),
                |lines| lines[33].clear(),
                true,
                None,
            ),
        );
        assert_claude_request(&cleared, &operation);
        assert!(
            cleared.fingerprint == observation.fingerprint,
            "the written spaces before the closing line are no part of the request"
        );
    }

    #[test]
    fn bundled_claude_detects_the_native_single_row_box_and_keeps_its_gutter() {
        let screen = replay_fixture_value(
            bundled_fixture_value("claude-2.1.302-boxed-single-row-permission-1"),
            |_| {},
            true,
            None,
        );
        let observation = observe_bundled(CodingAgent::Claude, CLAUDE_VERSION, &screen);
        assert_claude_request(&observation, &format!("│ {BOXED_SINGLE_ROW_COMMAND}"));
        assert_eq!(observation.raw_evidence["operation_rows"], 1);
        let region = observation
            .matched_region
            .expect("a single-row box locates its live region");
        assert_eq!((region.top, region.bottom), (14, 30), "{region:?}");
        assert!(
            observation.fingerprint
                != observe_bundled(
                    CodingAgent::Claude,
                    CLAUDE_VERSION,
                    &unwrapped_rendering(BOXED_SINGLE_ROW_COMMAND)
                )
                .fingerprint,
            "a single-row box displays a different row from a plain row of one command"
        );
    }

    #[test]
    fn bundled_claude_wrapped_form_keeps_the_false_positive_guards() {
        let permission = ObservationKind::Interaction(InteractionClass::PermissionRequest);
        let quoted = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &wrapped_screen(|lines| lines[15] = " Bash command".into(), true),
        );
        assert_ne!(quoted.kind, permission, "a heading copy above the form");
        let doubled = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &wrapped_screen(|lines| lines[26] = " Bash command".into(), true),
        );
        assert_ne!(doubled.kind, permission, "a second heading inside the form");
        let unfocused = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &wrapped_screen(|lines| lines[28] = lines[28].replace('❯', " "), true),
        );
        assert_ne!(unfocused.kind, permission, "form without a focus marker");
        let headless = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &wrapped_screen(|lines| lines[17].clear(), true),
        );
        assert_ne!(headless.kind, permission, "form without its heading");
        let outside = observe_bundled(
            CodingAgent::Claude,
            CLAUDE_VERSION,
            &replay_fixture_value(
                bundled_fixture_value("claude-2.1.302-wrapped-permission-1"),
                |_| {},
                true,
                Some((12, 0)),
            ),
        );
        assert_ne!(outside.kind, permission, "cursor outside the form");
        let grown = |extra: usize| {
            wrapped_screen(
                |lines| {
                    lines.drain(0..extra);
                    for _ in 0..extra {
                        lines.insert(26 - extra, String::new());
                    }
                    assert_eq!(lines[17 - extra], " Bash command");
                    assert_eq!(lines[28], " ❯ 1. Yes");
                },
                true,
            )
        };
        assert_claude_request(
            &observe_bundled(CodingAgent::Claude, CLAUDE_VERSION, &grown(5)),
            WRAPPED_OPERATION,
        );
        assert_ne!(
            observe_bundled(CodingAgent::Claude, CLAUDE_VERSION, &grown(6)).kind,
            permission,
            "a form taller than 24 rows"
        );
    }

    const CODEX_VERSION: &str = "0.163.0";
    const CODEX_CHOICES: [&str; 2] = ["Yes, proceed", "No, and tell Codex what to do differently"];

    fn codex_form(
        change: impl FnOnce(&mut Vec<String>),
        cursor: Option<(u16, u16)>,
    ) -> ScreenSnapshot {
        replay_fixture_value(
            bundled_fixture_value("codex-0.163.0-on-request-permission-1"),
            change,
            true,
            cursor,
        )
    }

    // Writing the full-width cursor row last leaves the terminal in its pending-wrap state, which an
    // absolute cursor move cannot reach.
    fn replay_with_pending_wrap(
        screen: &Value,
        change: impl FnOnce(&mut Vec<String>),
    ) -> ScreenSnapshot {
        let row = usize::try_from(screen["cursor_row"].as_u64().unwrap()).unwrap();
        let mut lines: Vec<String> = screen["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap().to_owned())
            .collect();
        change(&mut lines);
        let mut terminal = TerminalState::new(TerminalSize {
            rows: 36,
            cols: 120,
        })
        .unwrap();
        terminal.feed(b"\x1b[?1049h\x1b[2J").unwrap();
        for (index, line) in lines.iter().enumerate() {
            if index != row && !line.is_empty() {
                terminal
                    .feed(format!("\x1b[{};1H{line}", index + 1).as_bytes())
                    .unwrap();
            }
        }
        terminal
            .feed(format!("\x1b[{};1H{}", row + 1, lines[row]).as_bytes())
            .unwrap();
        terminal.snapshot()
    }

    fn continued_choice_two(lines: &mut Vec<String>) {
        let choice = lines[32]
            .strip_suffix(" (p)")
            .expect("choice 2 fits one row")
            .to_owned();
        lines.remove(12);
        lines[31] = choice;
        lines.insert(32, "     (p)".into());
    }

    #[test]
    fn bundled_codex_detector_replays_the_native_approval_form_from_unmasked_rows() {
        let screen = codex_form(|_| {}, None);
        let observation = observe_bundled(CodingAgent::Codex, CODEX_VERSION, &screen);
        assert_eq!(
            observation.kind,
            ObservationKind::Interaction(InteractionClass::PermissionRequest)
        );
        assert_eq!(observation.rule_id, "codex-exec-approval");
        assert_eq!(observation.match_evidence, MatchEvidence::Complete);
        assert_eq!(
            observation.raw_evidence["operation"],
            "/tmp/cafleet-194/codex-cells-001/permission-probe allow"
        );
        assert_eq!(observation.raw_evidence["operation_rows"], 1);
        assert_eq!(observation.raw_evidence["choices"], json!(CODEX_CHOICES));
        assert!(!observation.verified_noninteraction);
        let region = observation
            .matched_region
            .expect("an approval match locates its live region");
        assert!(region.top >= 12, "{region:?}");
        assert!(region.top <= 22 && region.bottom >= 36, "{region:?}");
        let replay = observe_bundled(CodingAgent::Codex, CODEX_VERSION, &codex_form(|_| {}, None));
        assert!(observation.fingerprint.is_some());
        assert!(replay.fingerprint == observation.fingerprint);
        let catalog = ProfileCatalog::bundled();
        let reused = Detector::new(catalog, CodingAgent::Codex, Some("0.164.0"))
            .observe(&screen)
            .unwrap();
        assert_eq!(reused.kind, observation.kind);
        assert_eq!(reused.rule_id, observation.rule_id);
        assert!(reused.fingerprint == observation.fingerprint);
        assert_eq!(reused.raw_evidence["native_version"], "0.164.0");
    }

    #[test]
    fn bundled_codex_detection_counts_a_pending_wrap_cursor_on_the_full_width_closing_row_as_inside()
     {
        let screen = replay_with_pending_wrap(
            bundled_fixture_value("codex-0.163.0-on-request-permission-1"),
            |_| {},
        );
        assert_eq!(
            screen.cursor,
            Some((35, 120)),
            "the live terminal reports the pending-wrap column"
        );
        let observation = observe_bundled(CodingAgent::Codex, CODEX_VERSION, &screen);
        assert_eq!(
            observation.kind,
            ObservationKind::Interaction(InteractionClass::PermissionRequest),
            "a pending-wrap cursor on the closing row lies inside the form"
        );
        assert!(
            observation.fingerprint
                == observe_bundled(CodingAgent::Codex, CODEX_VERSION, &codex_form(|_| {}, None))
                    .fingerprint
        );
        for fixture in [
            bundled_fixture_value("codex-0.163.0-allow-pre-stage-1"),
            bundled_fixture_value("codex-0.163.0-deny-pre-stage-1"),
        ] {
            let pre_stage = observe_bundled(
                CodingAgent::Codex,
                CODEX_VERSION,
                &replay_with_pending_wrap(fixture, |_| {}),
            );
            assert_eq!(
                pre_stage.kind,
                ObservationKind::Interaction(InteractionClass::PermissionRequest)
            );
        }
    }

    #[test]
    fn bundled_codex_detector_rejects_copies_that_are_not_the_live_approval_form() {
        let permission = ObservationKind::Interaction(InteractionClass::PermissionRequest);
        let primary = observe_bundled(
            CodingAgent::Codex,
            CODEX_VERSION,
            &replay_fixture_value(
                bundled_fixture_value("codex-0.163.0-on-request-permission-1"),
                |_| {},
                false,
                None,
            ),
        );
        assert_ne!(primary.kind, permission, "primary-screen transcript copy");
        let unfocused = observe_bundled(
            CodingAgent::Codex,
            CODEX_VERSION,
            &codex_form(|lines| lines[31] = lines[31].replacen('›', " ", 1), None),
        );
        assert_ne!(unfocused.kind, permission, "form without a focus marker");
        let broadened = observe_bundled(
            CodingAgent::Codex,
            CODEX_VERSION,
            &codex_form(
                |lines| {
                    lines[31].clear();
                    lines[33].clear();
                },
                None,
            ),
        );
        assert_ne!(
            broadened.kind, permission,
            "only the prefix-approval choice remains"
        );
        let headless = observe_bundled(
            CodingAgent::Codex,
            CODEX_VERSION,
            &codex_form(|lines| lines[22].clear(), None),
        );
        assert_ne!(headless.kind, permission, "form without its heading");
        let reasonless = observe_bundled(
            CodingAgent::Codex,
            CODEX_VERSION,
            &codex_form(|lines| lines[26].clear(), None),
        );
        assert_ne!(reasonless.kind, permission, "form without its reason line");
        let outside = observe_bundled(
            CodingAgent::Codex,
            CODEX_VERSION,
            &codex_form(|_| {}, Some((12, 0))),
        );
        assert_ne!(outside.kind, permission, "cursor outside the form");
    }

    #[test]
    fn bundled_codex_form_with_choice_two_on_one_row_or_continued_detects_the_same_request() {
        let single = observe_bundled(CodingAgent::Codex, CODEX_VERSION, &codex_form(|_| {}, None));
        let continued = observe_bundled(
            CodingAgent::Codex,
            CODEX_VERSION,
            &codex_form(continued_choice_two, None),
        );
        for observation in [&single, &continued] {
            assert_eq!(
                observation.kind,
                ObservationKind::Interaction(InteractionClass::PermissionRequest)
            );
            assert_eq!(
                observation.raw_evidence["operation"],
                "/tmp/cafleet-194/codex-cells-001/permission-probe allow"
            );
            assert_eq!(observation.raw_evidence["choices"], json!(CODEX_CHOICES));
        }
        assert!(single.fingerprint.is_some());
        assert!(
            continued.fingerprint == single.fingerprint,
            "a continued (p) row keeps the request identity"
        );
        for (fixture, operation) in [
            (
                bundled_fixture_value("codex-0.163.0-allow-pre-stage-1"),
                "/tmp/cafleet-194/codex-ans-allow-001/permission-probe allow",
            ),
            (
                bundled_fixture_value("codex-0.163.0-deny-pre-stage-1"),
                "/tmp/cafleet-194/codex-ans-deny-001/permission-probe deny",
            ),
        ] {
            let pre_stage = observe_bundled(
                CodingAgent::Codex,
                CODEX_VERSION,
                &replay_fixture_value(fixture, |_| {}, true, None),
            );
            assert_eq!(
                pre_stage.kind,
                ObservationKind::Interaction(InteractionClass::PermissionRequest)
            );
            assert_eq!(pre_stage.raw_evidence["operation"], operation);
            assert_eq!(pre_stage.raw_evidence["choices"], json!(CODEX_CHOICES));
        }
    }

    fn bundled_detector(backend: CodingAgent, version: &str) -> Detector {
        Detector::new(ProfileCatalog::bundled(), backend, Some(version))
    }

    struct PreStageForms {
        backend: CodingAgent,
        version: &'static str,
        rule: &'static str,
        answers: [(PermissionDecision, &'static str, &'static str); 2],
        choices: [&'static str; 2],
        glyph: char,
        focus_row: usize,
        second_choice: (&'static str, &'static str),
        cursor_follows_focus: bool,
    }

    const PRE_STAGE_FORMS: [PreStageForms; 3] = [
        PreStageForms {
            backend: CodingAgent::Claude,
            version: CLAUDE_VERSION,
            rule: "claude-bash-permission",
            answers: [
                (
                    PermissionDecision::Allow,
                    "claude-2.1.302-allow-pre-stage-1",
                    "allow-once",
                ),
                (
                    PermissionDecision::Deny,
                    "claude-2.1.302-deny-pre-stage-1",
                    "deny-once",
                ),
            ],
            choices: ["Yes", "No"],
            glyph: '❯',
            focus_row: 23,
            second_choice: ("   2.", " ❯ 2."),
            cursor_follows_focus: true,
        },
        PreStageForms {
            backend: CodingAgent::Claude,
            version: CLAUDE_VERSION,
            rule: "claude-bash-permission",
            answers: [
                (
                    PermissionDecision::Allow,
                    "claude-2.1.302-wrapped-allow-pre-stage-1",
                    "allow-once",
                ),
                (
                    PermissionDecision::Deny,
                    "claude-2.1.302-wrapped-deny-pre-stage-1",
                    "deny-once",
                ),
            ],
            choices: ["Yes", "No"],
            glyph: '❯',
            focus_row: 27,
            second_choice: ("   2.", " ❯ 2."),
            cursor_follows_focus: true,
        },
        PreStageForms {
            backend: CodingAgent::Codex,
            version: CODEX_VERSION,
            rule: "codex-exec-approval",
            answers: [
                (
                    PermissionDecision::Allow,
                    "codex-0.163.0-allow-pre-stage-1",
                    "allow-once",
                ),
                (
                    PermissionDecision::Deny,
                    "codex-0.163.0-deny-pre-stage-1",
                    "deny-once",
                ),
            ],
            choices: CODEX_CHOICES,
            glyph: '›',
            focus_row: 30,
            second_choice: ("  2.", "› 2."),
            cursor_follows_focus: false,
        },
    ];

    #[test]
    fn bundled_answer_plans_match_their_measured_pre_stage_forms_and_bind_focus() {
        for forms in PRE_STAGE_FORMS {
            let detector = bundled_detector(forms.backend, forms.version);
            let answer = |screen: &ScreenSnapshot, plan: &AnswerPlan| {
                detector.match_answer(screen, plan).unwrap()
            };
            let focus = u16::try_from(forms.focus_row).unwrap();
            for (decision, id, choice) in forms.answers {
                let plan = ProfileCatalog::bundled()
                    .answer_plan(forms.backend, forms.rule, &AnswerKey::Decision(decision))
                    .expect("measured bundled answer plan");
                let fixture = bundled_fixture_value(id);
                let screen = replay_fixture_value(fixture, |_| {}, true, None);
                let matched = answer(&screen, &plan).expect("pre-stage form matches its plan");
                assert_eq!(
                    matched.choices(),
                    forms.choices.map(str::to_owned).as_slice(),
                    "{id}"
                );
                assert_eq!(matched.plan().choice_id(), choice, "{id}");
                assert!(!matched.focus().is_empty(), "{id}");
                assert!(
                    Some(matched.semantic())
                        == detector.observe(&screen).unwrap().fingerprint.as_ref(),
                    "{id}"
                );
                let (choice_two, focused_choice_two) = forms.second_choice;
                let moved = replay_fixture_value(
                    fixture,
                    |lines| {
                        lines[forms.focus_row] =
                            lines[forms.focus_row].replacen(forms.glyph, " ", 1);
                        lines[forms.focus_row + 1] =
                            lines[forms.focus_row + 1].replacen(choice_two, focused_choice_two, 1);
                    },
                    true,
                    forms.cursor_follows_focus.then_some((focus + 1, 1)),
                );
                let refocused =
                    answer(&moved, &plan).expect("a moved focus still identifies the form");
                assert!(refocused.semantic() == matched.semantic(), "{id}");
                assert_ne!(
                    refocused.focus(),
                    matched.focus(),
                    "{id}: token binding sees the focus move"
                );
                let unfocused = replay_fixture_value(
                    fixture,
                    |lines| {
                        lines[forms.focus_row] =
                            lines[forms.focus_row].replacen(forms.glyph, " ", 1)
                    },
                    true,
                    None,
                );
                assert!(
                    answer(&unfocused, &plan).is_none(),
                    "{id} without its focus glyph"
                );
            }
        }
    }

    struct IdleComposer {
        backend: CodingAgent,
        version: &'static str,
        idle: &'static str,
        idle_rule: &'static str,
        composer_top: u16,
        prompt_row: usize,
        draft: &'static str,
        form: &'static str,
        form_rule: &'static str,
    }

    const IDLE_COMPOSERS: [IdleComposer; 2] = [
        IdleComposer {
            backend: CodingAgent::Claude,
            version: "2.1.337",
            idle: "claude-2.1.337-composer-259-tmux-member-warm-120",
            idle_rule: "claude-idle-composer",
            composer_top: 36,
            prompt_row: 36,
            draft: "❯\u{a0}hello",
            form: "claude-2.1.302-default-permission-1",
            form_rule: "claude-bash-permission",
        },
        IdleComposer {
            backend: CodingAgent::Codex,
            version: "0.177.3",
            idle: "codex-0.177.3-composer-259-tmux-member-clear-120",
            idle_rule: "codex-suggestion-composer",
            composer_top: 36,
            prompt_row: 36,
            draft: "› hello",
            form: "codex-0.163.0-on-request-permission-1",
            form_rule: "codex-exec-approval",
        },
    ];

    #[test]
    fn bundled_idle_composers_are_verified_non_interactions_distinct_from_the_form() {
        for composer in IDLE_COMPOSERS {
            let detector = bundled_detector(composer.backend, composer.version);
            let observe = |id: &str| {
                detector
                    .observe(&replay_fixture_value(
                        bundled_fixture_value(id),
                        |_| {},
                        true,
                        None,
                    ))
                    .unwrap()
            };
            let idle = observe(composer.idle);
            assert_eq!(
                idle.kind,
                ObservationKind::ComposerEmpty,
                "{}",
                composer.idle
            );
            assert_eq!(
                idle.match_evidence,
                MatchEvidence::Complete,
                "{}",
                composer.idle
            );
            assert!(idle.verified_noninteraction, "{}", composer.idle);
            assert_eq!(idle.rule_id, composer.idle_rule);
            assert_eq!(
                idle.raw_evidence["operation"],
                Value::Null,
                "{}",
                composer.idle
            );
            assert_eq!(
                idle.raw_evidence["operation_rows"],
                Value::Null,
                "{}",
                composer.idle
            );
            let region = idle
                .matched_region
                .expect("the idle rule locates its composer");
            assert!(
                region.top >= composer.composer_top,
                "{}: {region:?}",
                composer.idle
            );
            let form = observe(composer.form);
            assert_eq!(form.rule_id, composer.form_rule);
            assert_eq!(
                form.kind,
                ObservationKind::Interaction(InteractionClass::PermissionRequest),
                "{}",
                composer.form
            );
            assert_eq!(
                form.match_evidence,
                MatchEvidence::Complete,
                "{}",
                composer.form
            );
            assert!(!form.verified_noninteraction, "{}", composer.form);
        }
    }

    #[test]
    fn bundled_idle_rules_reject_drafts_primary_copies_and_a_cursor_off_the_prefix_end() {
        for composer in IDLE_COMPOSERS {
            let detector = bundled_detector(composer.backend, composer.version);
            let row = u16::try_from(composer.prompt_row).unwrap();
            let observe =
                |change: &dyn Fn(&mut Vec<String>), alternate: bool, cursor: Option<(u16, u16)>| {
                    detector
                        .observe(&replay_fixture_value(
                            bundled_fixture_value(composer.idle),
                            change,
                            alternate,
                            cursor,
                        ))
                        .unwrap()
                };
            let draft = observe(
                &|lines: &mut Vec<String>| lines[composer.prompt_row] = composer.draft.into(),
                true,
                Some((row, 7)),
            );
            assert_ne!(
                draft.kind,
                ObservationKind::ComposerEmpty,
                "{} typed draft",
                composer.idle
            );
            assert!(draft.fingerprint.is_none(), "{}", composer.idle);
            let away = observe(&|_: &mut Vec<String>| {}, true, Some((row, 0)));
            assert!(
                !away.verified_noninteraction,
                "{} cursor before the prefix end",
                composer.idle
            );
            assert_ne!(
                away.kind,
                ObservationKind::ComposerEmpty,
                "{}",
                composer.idle
            );
        }
    }

    mod suggestion_composer {
        use crate::coding_agent::detector::tests::*;

        const FAINT: &str = "\x1b[2m";
        const GREY: &str = "\x1b[38;5;8m";
        const RESET: &str = "\x1b[0m";

        fn suggestion_definition(style: Value) -> Value {
            let mut definition = crate::coding_agent::catalog::test_support::simple_definition(
                "composer_empty",
                true,
            );
            let rule = &mut definition["codex"]["profile"]["rules"][0];
            rule["region"] = json!({"screen":"either","start_pattern":"^> ","end_pattern":"^> ","max_rows":1,"cursor":"after_prompt"});
            rule["matchers"] = json!([{"id":"prompt","scope":"line","pattern":"^> "}]);
            rule["suggestion"] = json!({"style":style});
            definition
        }

        /// The composer row `> ` followed by `painted`, with the cursor at `cursor_col`.
        fn composer(painted: &str, cursor_col: u16) -> ScreenSnapshot {
            let mut state = TerminalState::new(TerminalSize { rows: 24, cols: 80 }).unwrap();
            state
                .feed(
                    format!(
                        "\x1b[2J\x1b[24;1H> {painted}{RESET}\x1b[24;{}H",
                        cursor_col + 1
                    )
                    .as_bytes(),
                )
                .unwrap();
            state.snapshot()
        }

        fn kind(style: Value, screen: &ScreenSnapshot) -> ObservationKind {
            observation(&suggestion_definition(style), screen).kind
        }

        fn faint() -> Value {
            json!({"faint":true})
        }

        fn grey() -> Value {
            json!({"foreground":{"kind":"indexed","index":8}})
        }

        #[test]
        fn only_a_suggestion_in_the_declared_style_with_the_cursor_after_the_prompt_is_empty() {
            let faint_suggestion = format!("{FAINT}fix the failing build");
            let grey_suggestion = format!("{GREY}fix the failing build");
            let cases = [
                (
                    "faint suggestion",
                    faint(),
                    composer(&faint_suggestion, 2),
                    true,
                ),
                (
                    "indexed foreground suggestion",
                    grey(),
                    composer(&grey_suggestion, 2),
                    true,
                ),
                (
                    "bare prompt with the cursor after it",
                    faint(),
                    composer("", 2),
                    true,
                ),
                (
                    "typed draft in the default style",
                    faint(),
                    composer("fix the failing build", 23),
                    false,
                ),
                (
                    "typed text followed by a suggestion",
                    faint(),
                    composer(&format!("fix{FAINT} the failing build"), 5),
                    false,
                ),
                (
                    "faint text under a foreground rule",
                    grey(),
                    composer(&faint_suggestion, 2),
                    false,
                ),
                (
                    "foreground text under a faint rule",
                    faint(),
                    composer(&grey_suggestion, 2),
                    false,
                ),
            ];
            for (name, style, screen, empty) in cases {
                assert_eq!(
                    kind(style, &screen) == ObservationKind::ComposerEmpty,
                    empty,
                    "{name}"
                );
            }
            for cursor_col in [0, 1, 3, 23] {
                let screen = composer(&faint_suggestion, cursor_col);
                assert_ne!(
                    kind(faint(), &screen),
                    ObservationKind::ComposerEmpty,
                    "suggestion with the cursor at column {cursor_col}"
                );
            }
        }
    }

    mod opencode_shell_mode {
        use crate::coding_agent::detector::tests::*;

        /// The oldest bundled OpenCode profile and the strict-idle profile of the installed version.
        const VERSIONS: [&str; 2] = ["2.1.4", "2.2.7"];
        const SHELL_FOOTER: &str = "\x1b[38;5;75mShell\x1b[38;5;244m · \
            \x1b[38;5;255mesc\x1b[38;5;244m normal\x1b[0m";

        /// An OpenCode composer row `┃` painted with trailing blanks and the cursor after the
        /// marker, then `footer` two rows below.
        fn composer(footer: &str) -> ScreenSnapshot {
            let mut state = TerminalState::new(TerminalSize {
                rows: 36,
                cols: 120,
            })
            .unwrap();
            state
                .feed(
                    format!(
                        "\x1b[2J\x1b[32;1H\x1b[38;5;75m┃\x1b[38;5;255m{:119}\x1b[0m\x1b[34;1H{footer}\x1b[32;3H",
                        ""
                    )
                    .as_bytes(),
                )
                .unwrap();
            state.snapshot()
        }

        fn observed(version: &str, footer: &str) -> ScreenObservation {
            bundled_detector(CodingAgent::Opencode, version)
                .observe(&composer(footer))
                .unwrap()
        }

        #[test]
        fn a_composer_above_the_normal_mode_footer_is_an_empty_composer() {
            for version in VERSIONS {
                for agent in ["cafleet", "cafleet-ask"] {
                    let footer = format!(
                        "\x1b[38;5;75m{agent}\x1b[38;5;244m · \
                         \x1b[38;5;255mBig Pickle\x1b[38;5;244m · OpenCode · \
                         \x1b[38;5;255mctrl+p\x1b[38;5;244m menu\x1b[0m"
                    );
                    let observation = observed(version, &footer);
                    assert_eq!(
                        observation.kind,
                        ObservationKind::ComposerEmpty,
                        "{version} {agent}"
                    );
                    assert!(observation.verified_noninteraction, "{version} {agent}");
                }
            }
        }

        #[test]
        fn a_shell_mode_composer_with_the_normal_glyph_is_not_an_empty_composer() {
            for version in VERSIONS {
                let observation = observed(version, SHELL_FOOTER);
                assert_ne!(
                    observation.kind,
                    ObservationKind::ComposerEmpty,
                    "{version}"
                );
                assert!(!observation.verified_noninteraction, "{version}");
            }
        }
    }

    mod bundled_suggestions {
        use crate::coding_agent::detector::tests::*;

        struct SuggestionFixture {
            id: String,
            backend: CodingAgent,
            version: String,
            suggestion_rules: Vec<String>,
            strict_idle: bool,
        }

        fn line_patterns(rule: &Value) -> impl Iterator<Item = &str> {
            rule["matchers"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|matcher| matcher["scope"] == "line")
                .map(|matcher| matcher["pattern"].as_str().unwrap())
        }

        /// A strict idle rule is an empty-composer rule without a suggestion style whose line
        /// matcher is a suggestion rule's prompt marker followed by only blanks.
        fn has_strict_idle_rule(profile: &Value) -> bool {
            let rules = profile["rules"].as_array().unwrap();
            let markers: Vec<&str> = rules
                .iter()
                .filter(|rule| rule.get("suggestion").is_some())
                .flat_map(line_patterns)
                .collect();
            rules.iter().any(|rule| {
                rule["observation"] == "composer_empty"
                    && rule.get("suggestion").is_none()
                    && line_patterns(rule).any(|pattern| {
                        markers
                            .iter()
                            .any(|marker| pattern == format!("{marker} *$"))
                    })
            })
        }

        /// Every bundled `-suggestion-` screen with its profile file's suggestion rule ids and
        /// whether that profile's idle rule is strict.
        fn suggestion_fixtures() -> Vec<SuggestionFixture> {
            let files = bundled_files();
            let fixtures: Vec<SuggestionFixture> = files
                .as_object()
                .unwrap()
                .iter()
                .flat_map(|(backend, file)| {
                    let backend = crate::coding_agent::coding_agent(backend)
                        .expect("a bundled profile file names a supported backend");
                    let profile = &file["profile"];
                    file["screens"]
                        .as_object()
                        .unwrap()
                        .iter()
                        .filter(|(id, _)| id.contains("-suggestion-"))
                        .map(move |(id, screen)| SuggestionFixture {
                            id: id.clone(),
                            backend,
                            version: screen["native_version"].as_str().unwrap().to_owned(),
                            suggestion_rules: profile["rules"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .filter(|rule| rule.get("suggestion").is_some())
                                .map(|rule| rule["id"].as_str().unwrap().to_owned())
                                .collect(),
                            strict_idle: has_strict_idle_rule(profile),
                        })
                })
                .collect();
            assert!(
                !fixtures.is_empty(),
                "the bundled catalog carries suggestion fixtures"
            );
            fixtures
        }

        fn strict_suggestion_fixtures() -> Vec<SuggestionFixture> {
            let strict: Vec<SuggestionFixture> = suggestion_fixtures()
                .into_iter()
                .filter(|fixture| fixture.strict_idle)
                .collect();
            assert!(
                !strict.is_empty(),
                "some suggestion fixture belongs to a backend whose profile has a strict idle rule"
            );
            strict
        }

        #[test]
        fn a_strict_idle_rule_is_the_suggestion_marker_followed_by_only_blanks() {
            let profile = |idle: &str| {
                json!({"rules":[
                    {"id":"idle","observation":"composer_empty","matchers":[{"id":"prompt","scope":"line","pattern":idle}]},
                    {"id":"working","observation":"composer_empty","matchers":[{"id":"prompt","scope":"line","pattern":"^> working *$"}]},
                    {"id":"suggestion","observation":"composer_empty","suggestion":{"style":{"faint":true}},
                        "matchers":[{"id":"prompt","scope":"line","pattern":"^> "}]}
                ]})
            };
            assert!(has_strict_idle_rule(&profile("^>  *$")));
            assert!(!has_strict_idle_rule(&profile("^> ")));
        }

        #[test]
        fn every_bundled_suggestion_fixture_matches_its_raw_empty_rule() {
            for fixture in suggestion_fixtures() {
                let observation = bundled_detector(fixture.backend, &fixture.version)
                    .observe_member_rules(&replay_as_captured(&fixture.id, |_| {}, None))
                    .unwrap();
                assert_eq!(
                    observation.kind,
                    ObservationKind::ComposerEmpty,
                    "{}",
                    fixture.id
                );
                assert!(observation.verified_noninteraction, "{}", fixture.id);
            }
        }

        #[test]
        fn a_raw_suggestion_rule_decides_each_fixture_with_a_strict_idle_rule() {
            for fixture in strict_suggestion_fixtures() {
                let observation = bundled_detector(fixture.backend, &fixture.version)
                    .observe_member_rules(&replay_as_captured(&fixture.id, |_| {}, None))
                    .unwrap();
                assert!(
                    fixture.suggestion_rules.contains(&observation.rule_id),
                    "{} is decided by {}, not a suggestion rule",
                    fixture.id,
                    observation.rule_id
                );
            }
        }

        /// The fixture's screen with plain `typed` text after the prompt marker, the cursor
        /// left on the marker's end as after Home.
        fn typed_after_the_marker(id: &str, typed: &str) -> ScreenSnapshot {
            let mut screen = bundled_fixture_value(id).clone();
            screen.as_object_mut().unwrap().remove("cell_styles");
            let row = usize::try_from(screen["cursor_row"].as_u64().unwrap()).unwrap();
            let col = usize::try_from(screen["cursor_col"].as_u64().unwrap()).unwrap();
            let marker: String = screen["lines"][row]
                .as_str()
                .unwrap()
                .chars()
                .take(col)
                .collect();
            screen["lines"][row] = json!(format!("{marker}{typed}"));
            replay_captured_value(&screen)
        }

        #[test]
        fn a_raw_strict_idle_rule_holds_typed_text_with_the_cursor_at_the_marker() {
            for fixture in strict_suggestion_fixtures() {
                let detector = bundled_detector(fixture.backend, &fixture.version);
                let bare = detector
                    .observe_member_rules(&typed_after_the_marker(&fixture.id, ""))
                    .unwrap();
                assert_eq!(
                    bare.kind,
                    ObservationKind::ComposerEmpty,
                    "{}: the bare marker is an empty composer",
                    fixture.id
                );
                let observation = detector
                    .observe_member_rules(&typed_after_the_marker(
                        &fixture.id,
                        "fix the failing build",
                    ))
                    .unwrap();
                assert_ne!(
                    observation.kind,
                    ObservationKind::ComposerEmpty,
                    "{} is decided by {}",
                    fixture.id,
                    observation.rule_id
                );
                assert!(!observation.verified_noninteraction, "{}", fixture.id);
            }
        }

        #[test]
        fn codex_admission_requires_the_styles_missing_from_a_legacy_suggestion_capture() {
            for (fixture, expected) in [
                (
                    "codex-0.167.0-suggestion-tmux-120-1",
                    ObservationKind::Unknown,
                ),
                (
                    "codex-0.177.3-composer-259-tmux-member-clear-120",
                    ObservationKind::ComposerEmpty,
                ),
            ] {
                let screen = replay_as_captured(fixture, |_| {}, None);
                let observed = Detector::new(ProfileCatalog::bundled(), CodingAgent::Codex, None)
                    .observe(&screen)
                    .unwrap();
                assert_eq!(observed.kind, expected, "{fixture}");
            }
        }
    }

    #[test]
    fn permission_inspection_answer_matches_have_no_debug_or_serialized_representation() {
        assert_not_impl!(AnswerMatch: std::fmt::Debug, serde::Serialize);
    }

    #[test]
    fn runtime_profile_private_fingerprint_supports_comparison_without_debug_or_serialization() {
        fn comparable<T: Clone + Eq>() {}
        comparable::<SemanticFingerprint>();
        assert_not_impl!(SemanticFingerprint: std::fmt::Debug, serde::Serialize);
    }
    mod claude_ask_user_question {
        use crate::coding_agent::detector::tests::*;

        const ASK_VERSION: &str = "2.1.322";
        const FORM_RULE: &str = "claude-ask-user-question";
        const REVIEW_RULE: &str = "claude-ask-user-question-review";
        const SINGLE: &str = "claude-2.1.322-ask-single-tmux-120-1";
        const LIVE_COMPOSER_ROW: usize = 30;

        fn observe_at(
            version: &str,
            id: &str,
            change: impl FnOnce(&mut Vec<String>),
        ) -> ScreenObservation {
            observe_bundled(
                CodingAgent::Claude,
                version,
                &replay_as_captured(id, change, None),
            )
        }

        fn question(version: &str, id: &str, rule: &str) -> ScreenObservation {
            let observed = observe_at(version, id, |_| {});
            assert_eq!(
                observed.kind,
                ObservationKind::Interaction(InteractionClass::Question),
                "{id}"
            );
            assert_eq!(observed.rule_id, rule, "{id}");
            assert!(observed.fingerprint.is_some(), "{id}");
            observed
        }

        #[test]
        fn every_form_state_of_one_call_shares_the_single_form_fingerprint() {
            const STATES: [(&str, &str); 9] = [
                ("claude-2.1.322-ask-tabs-tmux-120-1", FORM_RULE),
                ("claude-2.1.322-ask-tabs-tmux-120-2", FORM_RULE),
                ("claude-2.1.322-ask-multi-tmux-120-1", FORM_RULE),
                ("claude-2.1.322-ask-multi-tmux-120-2", FORM_RULE),
                ("claude-2.1.322-ask-multi-tmux-120-3", FORM_RULE),
                ("claude-2.1.322-ask-typing-tmux-120-1", FORM_RULE),
                ("claude-2.1.322-ask-typing-tmux-120-2", FORM_RULE),
                ("claude-2.1.322-ask-review-tmux-120-1", FORM_RULE),
                ("claude-2.1.322-ask-review-tmux-120-2", REVIEW_RULE),
            ];
            let single = question(ASK_VERSION, SINGLE, FORM_RULE);
            for (id, rule) in STATES {
                let observed = question(ASK_VERSION, id, rule);
                assert!(
                    observed.fingerprint == single.fingerprint,
                    "{id} shares the single form's episode identity"
                );
            }
        }

        #[test]
        fn the_pending_notice_and_the_form_share_one_fingerprint() {
            let notice = question(
                "2.1.312",
                "claude-2.1.312-question-pending-notice-1",
                "claude-question-pending-notice",
            );
            for (id, rule) in [
                (SINGLE, FORM_RULE),
                ("claude-2.1.322-ask-pending-tmux-120-1", FORM_RULE),
            ] {
                let form = question(ASK_VERSION, id, rule);
                assert!(form.fingerprint == notice.fingerprint, "{id}");
            }
        }

        #[test]
        fn the_live_form_with_a_live_composer_row_written_into_it_is_no_interaction() {
            assert_eq!(observe_at(ASK_VERSION, SINGLE, |_| {}).rule_id, FORM_RULE);
            for cursor in [None, Some((u16::try_from(LIVE_COMPOSER_ROW).unwrap(), 2))] {
                let observed = observe_bundled(
                    CodingAgent::Claude,
                    ASK_VERSION,
                    &replay_as_captured(
                        SINGLE,
                        |lines| lines[LIVE_COMPOSER_ROW] = "❯\u{a0}".into(),
                        cursor,
                    ),
                );
                assert_ne!(observed.rule_id, FORM_RULE, "{cursor:?}");
                assert!(
                    !matches!(observed.kind, ObservationKind::Interaction(_)),
                    "{cursor:?}: {:?}",
                    observed.kind
                );
            }
        }

        #[test]
        fn the_live_form_with_the_transcript_viewer_footer_written_into_it_is_no_interaction() {
            let observed = observe_at(ASK_VERSION, SINGLE, |lines| {
                lines[LIVE_COMPOSER_ROW] = "  Showing detailed transcript · ctrl+o to toggle".into()
            });
            assert_ne!(observed.rule_id, FORM_RULE);
            assert!(
                !matches!(observed.kind, ObservationKind::Interaction(_)),
                "{:?}",
                observed.kind
            );
        }
    }

    mod claude_2_1_312_guards {
        use crate::coding_agent::detector::tests::*;

        const DIALOG_A: &str = "claude-auto-default-nudge";
        const NOTICE: &str = "claude-question-pending-notice";
        const NUDGE: &str = "claude-2.1.312-auto-default-nudge-1";
        const PENDING: &str = "claude-2.1.312-question-pending-notice-1";
        const NOTICE_TEXT: &str =
            "Claude has a question for you — it shows once you send or clear what you're typing.";
        type LineChange = Box<dyn FnOnce(&mut Vec<String>)>;

        fn replay(
            id: &str,
            change: impl FnOnce(&mut Vec<String>),
            cursor: Option<(u16, u16)>,
        ) -> ScreenObservation {
            let screen = replay_as_captured(id, change, cursor);
            observe_bundled(CodingAgent::Claude, "2.1.312", &screen)
        }
        fn unchanged(id: &str) -> ScreenObservation {
            replay(id, |_| {}, None)
        }

        #[test]
        fn a_dialog_a_quoted_above_a_live_composer_is_no_interaction() {
            assert_eq!(unchanged(NUDGE).rule_id, DIALOG_A);
            for cursor in [None, Some((33, 2))] {
                let quoted = replay(NUDGE, |lines| lines[33] = "❯\u{a0}".into(), cursor);
                assert_ne!(quoted.rule_id, DIALOG_A, "{cursor:?}");
                assert!(
                    !matches!(quoted.kind, ObservationKind::Interaction(_)),
                    "{cursor:?}: {:?}",
                    quoted.kind
                );
            }
        }

        #[test]
        fn a_pending_notice_outside_its_live_frame_or_margin_is_no_interaction() {
            assert_eq!(unchanged(PENDING).rule_id, NOTICE);
            let cases: [(&str, LineChange); 5] = [
                (
                    "assistant quote",
                    Box::new(|lines| lines[19] = format!("● {NOTICE_TEXT}")),
                ),
                (
                    "continuation quote",
                    Box::new(|lines| lines[19] = format!("  {NOTICE_TEXT}")),
                ),
                (
                    "quoted sentence",
                    Box::new(|lines| lines[19] = format!("The notice said: {NOTICE_TEXT}")),
                ),
                (
                    "transcript viewer",
                    Box::new(|lines| {
                        lines[30] = "  Showing detailed transcript · ctrl+o to toggle".into()
                    }),
                ),
                (
                    "no live composer",
                    Box::new(|lines| lines[33] = "❯ Reply with the single word done.".into()),
                ),
            ];
            for (case, change) in cases {
                let observed = replay(PENDING, change, None);
                assert_ne!(observed.rule_id, NOTICE, "{case}");
                assert!(
                    !matches!(observed.kind, ObservationKind::Interaction(_)),
                    "{case}: {:?}",
                    observed.kind
                );
            }
        }

        #[test]
        fn a_batched_heading_outside_its_live_form_is_no_interaction() {
            const BATCHED: &str = "claude-2.1.312-read-file-batched-permission-1";
            const READ: &str = "claude-read-file-permission";
            assert_eq!(unchanged(BATCHED).rule_id, READ);
            let cases: [(&str, LineChange); 4] = [
                (
                    "assistant quote",
                    Box::new(|lines| lines[18] = format!("●{}", &lines[18][1..])),
                ),
                (
                    "counter without a heading",
                    Box::new(|lines| lines[18] = format!("{:>120}", "1 of 2")),
                ),
                (
                    "counter on another heading",
                    Box::new(|lines| lines[18] = format!(" Read files{:>109}", "1 of 2")),
                ),
                ("no live footer", Box::new(|lines| lines[27].clear())),
            ];
            for (case, change) in cases {
                let observed = replay(BATCHED, change, None);
                assert_ne!(observed.rule_id, READ, "{case}");
                assert!(
                    !matches!(observed.kind, ObservationKind::Interaction(_)),
                    "{case}: {:?}",
                    observed.kind
                );
            }
        }

        #[test]
        fn primary_screen_remnants_after_the_form_closes_produce_no_interaction() {
            for id in [
                "claude-2.1.312-primary-closed-form-1",
                "claude-2.1.312-primary-idle-composer-1",
                "claude-2.1.312-primary-resized-narrow-1",
                "claude-2.1.312-primary-resized-idle-composer-1",
            ] {
                let observed = unchanged(id);
                assert!(
                    !matches!(observed.kind, ObservationKind::Interaction(_)),
                    "{id}: {:?}",
                    observed.kind
                );
                assert!(observed.fingerprint.is_none(), "{id}");
                for cursor in [(6, 2), (10, 2), (11, 5)] {
                    let elsewhere = replay(id, |_| {}, Some(cursor));
                    assert!(
                        !matches!(elsewhere.kind, ObservationKind::Interaction(_)),
                        "{id} {cursor:?}: {:?}",
                        elsewhere.kind
                    );
                }
            }
        }

        #[test]
        fn trailing_padding_keeps_each_new_rule_identity() {
            for (id, rule) in [
                (NUDGE, DIALOG_A),
                (PENDING, NOTICE),
                (
                    "claude-2.1.312-auto-env-setup-offer-1",
                    "claude-auto-startup",
                ),
                (
                    "claude-2.1.302-auto-env-setup-wizard-1",
                    "claude-auto-env-setup-wizard",
                ),
                (
                    "claude-2.1.312-read-file-permission-1",
                    "claude-read-file-permission",
                ),
                (
                    "claude-2.1.312-edit-file-permission-1",
                    "claude-edit-file-permission",
                ),
                (
                    "claude-2.1.312-create-file-permission-1",
                    "claude-create-file-permission",
                ),
                (
                    "claude-2.1.312-bash-no-tip-permission-1",
                    "claude-bash-permission-no-tip",
                ),
            ] {
                let plain = unchanged(id);
                assert_eq!(plain.rule_id, rule, "{id}");
                for padding in [4] {
                    let padded = replay(
                        id,
                        |lines| {
                            for line in lines.iter_mut() {
                                if !line.trim().is_empty() && line.chars().count() + padding < 120 {
                                    line.push_str(&" ".repeat(padding));
                                }
                            }
                        },
                        None,
                    );
                    assert_eq!(padded.rule_id, rule, "{id} +{padding}");
                    assert_eq!(padded.kind, plain.kind, "{id} +{padding}");
                    for field in ["operation", "operation_rows", "choices"] {
                        assert_eq!(
                            padded.raw_evidence[field], plain.raw_evidence[field],
                            "{id} +{padding}: {field}"
                        );
                    }
                    assert!(padded.fingerprint == plain.fingerprint, "{id} +{padding}");
                }
            }
        }
    }

    mod panel_clipping {
        use crate::coding_agent::detector::tests::*;

        const COLS: u16 = 120;
        const SEPARATOR: u16 = 80;
        const PANEL: &str = "\x1b[2;48;5;235m";
        const FORM: [&str; 6] = [
            "Synthetic permission request",
            "Operation: write disposable.txt",
            "> Allow once",
            "  Deny once",
            "Request form: synthetic-only",
            "Selection: ",
        ];

        struct Row {
            left: String,
            separator: Option<(u16, &'static str)>,
            panel: String,
        }
        fn row(left: &str, separator: Option<u16>) -> Row {
            Row {
                left: left.into(),
                separator: separator.map(|col| (col, PANEL)),
                panel: " src/lib.rs +after".into(),
            }
        }
        /// Writes each row at its 1-based screen row; a separator row draws the glyph at its
        /// 0-based column in its style, then one panel cell run in the same background.
        fn screen(rows: &[(u16, Row)], cursor: (u16, u16)) -> ScreenSnapshot {
            let mut bytes = String::from("\x1b[0m\x1b[2J");
            for (line, row) in rows {
                bytes.push_str(&format!("\x1b[{line};1H{}", row.left));
                if let Some((col, style)) = row.separator {
                    bytes.push_str(&format!(
                        "\x1b[{line};{}H{style}│\x1b[22m{}\x1b[0m",
                        col + 1,
                        row.panel
                    ));
                }
            }
            bytes.push_str(&format!("\x1b[{};{}H", cursor.0 + 1, cursor.1 + 1));
            let mut state = TerminalState::new(TerminalSize {
                rows: 24,
                cols: COLS,
            })
            .unwrap();
            state.feed(bytes.as_bytes()).unwrap();
            state.snapshot()
        }
        /// The synthetic permission form at rows 19-24 with a separator at `columns[i]` on form
        /// row `i` (none past the slice) and, when `above`, on every row above the form.
        fn form(columns: &[Option<u16>], above: Option<u16>) -> ScreenSnapshot {
            let mut rows = Vec::new();
            if let Some(col) = above {
                for line in 1..19 {
                    rows.push((line, row("", Some(col))));
                }
            }
            for (index, left) in FORM.iter().enumerate() {
                rows.push((
                    19 + index as u16,
                    row(left, columns.get(index).copied().flatten()),
                ));
            }
            screen(&rows, (23, 11))
        }
        fn declaring() -> Value {
            let mut value = definitions();
            value["codex"]["profile"]["rules"][0]["region"]["panel_separator"] = json!("│");
            value
        }
        fn observe(definition: &Value, screen: &ScreenSnapshot) -> ScreenObservation {
            let catalog = crate::coding_agent::catalog::test_support::load(definition).unwrap();
            Detector::new(&catalog, CodingAgent::Codex, Some(VERSION))
                .observe(screen)
                .unwrap()
        }
        fn full_width() -> ScreenSnapshot {
            form(&[], None)
        }
        fn assert_same_request(case: &str, clipped: &ScreenObservation, full: &ScreenObservation) {
            assert_eq!(
                clipped.kind,
                ObservationKind::Interaction(InteractionClass::PermissionRequest),
                "{case}"
            );
            assert_eq!(clipped.rule_id, RULE, "{case}");
            assert_eq!(clipped.match_evidence, MatchEvidence::Complete, "{case}");
            for field in ["operation", "operation_rows", "choices", "excerpt"] {
                assert_eq!(
                    clipped.raw_evidence[field], full.raw_evidence[field],
                    "{case}: {field}"
                );
            }
            assert!(clipped.fingerprint == full.fingerprint, "{case}");
        }

        #[test]
        fn a_shared_separator_column_clips_every_panel_row_for_a_declaring_rule() {
            let full = observe(&declaring(), &full_width());
            assert_eq!(full.rule_id, RULE);
            let every = [Some(SEPARATOR); 6];
            for (case, screen) in [
                ("every form row", form(&every, None)),
                (
                    "every row above and on the form",
                    form(&every, Some(SEPARATOR)),
                ),
                ("a full-width last row", form(&every[..5], Some(SEPARATOR))),
                ("one panel row", form(&[None, Some(SEPARATOR)], None)),
            ] {
                assert_same_request(case, &observe(&declaring(), &screen), &full);
            }
        }

        #[test]
        fn a_clipped_request_answers_through_the_same_plan() {
            let mut value = inspection_fixture_definition();
            value["codex"]["profile"]["rules"][0]["region"]["panel_separator"] = json!("│");
            let catalog = crate::coding_agent::catalog::test_support::load(&value).unwrap();
            let detector = Detector::new(&catalog, CodingAgent::Codex, Some(VERSION));
            let plan = catalog
                .answer_plan(
                    CodingAgent::Codex,
                    RULE,
                    &AnswerKey::Decision(PermissionDecision::Allow),
                )
                .unwrap();
            let clipped = detector
                .match_answer(&form(&[Some(SEPARATOR); 6], Some(SEPARATOR)), &plan)
                .unwrap()
                .expect("the clipped form answers");
            let full = detector
                .match_answer(&full_width(), &plan)
                .unwrap()
                .expect("the full-width form answers");
            assert_eq!(clipped.choices(), full.choices());
            assert!(clipped.semantic() == full.semantic());
            assert_eq!(clipped.focus(), full.focus());
        }

        #[test]
        fn differing_separator_columns_clip_no_row() {
            for columns in [
                [Some(80), Some(81), Some(80), Some(80), Some(80), Some(80)],
                [Some(80), Some(80), Some(80), Some(80), Some(80), Some(60)],
            ] {
                let observation = observe(&declaring(), &form(&columns, None));
                assert_ne!(observation.rule_id, RULE, "{columns:?}");
            }
            let observation = observe(&declaring(), &form(&[Some(80); 6], Some(81)));
            assert_ne!(observation.rule_id, RULE, "rows above use another column");
        }

        #[test]
        fn a_separator_glyph_on_its_rows_background_is_never_a_separator() {
            for (style, row_background) in [
                ("", ""),
                ("\x1b[2m", ""),
                ("\x1b[2;48;5;235m", "\x1b[48;5;235m\x1b[2K"),
            ] {
                let rows = FORM
                    .iter()
                    .enumerate()
                    .map(|(index, left)| {
                        let mut value = row(left, Some(SEPARATOR));
                        value.separator = Some((SEPARATOR, style));
                        value.left = format!("{row_background}{left}");
                        (19 + index as u16, value)
                    })
                    .collect::<Vec<_>>();
                let observation = observe(&declaring(), &screen(&rows, (23, 11)));
                assert_ne!(observation.rule_id, RULE, "{style:?}");
            }
            let boxed = [
                (19, row("Synthetic permission request", None)),
                (20, row("Operation: write disposable.txt", None)),
                (21, row("> Allow once", None)),
                (22, row("  Deny once", None)),
                (23, row("Request form: synthetic-only", None)),
                (24, row("Selection: ", None)),
                (
                    10,
                    Row {
                        left: format!("{:<50}│ touch /tmp/cafleet-f-out/p4.txt", ""),
                        separator: None,
                        panel: String::new(),
                    },
                ),
            ];
            let full = observe(&declaring(), &full_width());
            assert_same_request(
                "a boxed gutter",
                &observe(&declaring(), &screen(&boxed, (23, 11))),
                &full,
            );
        }

        fn single_cell_panel(col: u16, panel: &str) -> ScreenSnapshot {
            let rows = FORM
                .iter()
                .enumerate()
                .map(|(index, left)| {
                    let mut value = row(left, Some(col));
                    value.panel = panel.into();
                    (19 + index as u16, value)
                })
                .collect::<Vec<_>>();
            screen(&rows, (23, 11))
        }

        #[test]
        fn the_separator_column_lies_from_column_40_before_the_last_column() {
            for (col, panel) in [(39, " "), (COLS - 1, "")] {
                let observation = observe(&declaring(), &single_cell_panel(col, panel));
                assert_ne!(observation.rule_id, RULE, "{col}");
            }
            let full = observe(&declaring(), &full_width());
            for col in [40, COLS - 2] {
                assert_same_request(
                    &format!("column {col}"),
                    &observe(&declaring(), &single_cell_panel(col, " ")),
                    &full,
                );
            }
        }

        fn wrapped_form() -> ScreenSnapshot {
            let mut rows = Vec::new();
            for (index, left) in FORM.iter().enumerate() {
                let mut value = row(left, Some(SEPARATOR));
                if index == 1 {
                    value.panel = format!(" {}", "x".repeat(45));
                }
                rows.push((19 + index as u16, value));
            }
            screen(&rows, (23, 11))
        }

        #[test]
        fn a_clipped_row_is_never_soft_joined_to_the_next_row() {
            let screen = wrapped_form();
            assert!(
                screen.view().row_wrapped(19),
                "the overflowing panel text wraps the operation row"
            );
            assert_ne!(
                observe(&definitions(), &screen).rule_id,
                RULE,
                "unclipped, the wrapped operation row joins the next row"
            );
            assert_same_request(
                "a wrapped panel row",
                &observe(&declaring(), &screen),
                &observe(&declaring(), &full_width()),
            );
        }

        fn state_rule(id: &str, separator: bool) -> Value {
            let mut rule = json!({
                "id":id,"priority":100,"observation":"question",
                "region":{"screen":"either","start_pattern":"^Status idle +│ ready$","end_pattern":"^Status idle +│ ready$","max_rows":1,"cursor":"any"},
                "matchers":[{"id":"status","scope":"line","pattern":"^Status idle +│ ready$"}],
                "extract":{"operation":null,"choices":[]},
                "verified_noninteraction":false
            });
            if separator {
                rule["region"]["panel_separator"] = json!("│");
            }
            rule
        }
        fn with_state_rule(separator: bool) -> Value {
            let mut value = declaring();
            value["codex"]["profile"]["rules"]
                .as_array_mut()
                .unwrap()
                .push(state_rule("synthetic-panel-state", separator));
            value["codex"]["profile"]["capabilities"]["detection"]["rule_ids"] =
                json!([RULE, "synthetic-panel-state"]);
            value
        }

        #[test]
        fn rules_without_a_panel_separator_see_unclipped_rows() {
            let mut status = row("Status idle", Some(SEPARATOR));
            status.panel = " ready".into();
            let screen = screen(&[(5, status)], (0, 0));
            let unclipped = observe(&with_state_rule(false), &screen);
            assert_eq!(unclipped.rule_id, "synthetic-panel-state");
            assert_eq!(
                unclipped.kind,
                ObservationKind::Interaction(InteractionClass::Question)
            );
            let clipped = observe(&with_state_rule(true), &screen);
            assert_ne!(clipped.rule_id, "synthetic-panel-state");
        }
    }

    mod question_answers {
        use crate::coding_agent::detector::tests::*;

        fn catalog() -> ProfileCatalog {
            crate::coding_agent::catalog::test_support::load(&question_fixture_definition())
                .unwrap()
        }
        fn detector() -> Detector {
            Detector::new(&catalog(), CodingAgent::Codex, Some(VERSION))
        }
        fn plan(request: &str, key: AnswerKey) -> AnswerPlan {
            catalog()
                .answer_plan(CodingAgent::Codex, request, &key)
                .expect("synthetic question profile plan")
        }
        fn choice_plan(id: &str) -> AnswerPlan {
            plan(QUESTION_RULE, AnswerKey::Choice(id.into()))
        }
        fn allow_plan() -> AnswerPlan {
            plan(RULE, AnswerKey::Decision(PermissionDecision::Allow))
        }
        fn matched(focused: &[&str], id: &str) -> Option<AnswerMatch> {
            detector()
                .match_answer(
                    &screen_of(&question_fixture_form(focused)),
                    &choice_plan(id),
                )
                .unwrap()
        }

        #[test]
        fn a_question_form_is_a_complete_question_with_its_choice_labels() {
            let observation = detector()
                .observe(&screen_of(&question_fixture_form(&["accept"])))
                .unwrap();
            assert_eq!(
                observation.kind,
                ObservationKind::Interaction(InteractionClass::Question)
            );
            assert_eq!(observation.rule_id, QUESTION_RULE);
            assert_eq!(observation.match_evidence, MatchEvidence::Complete);
            assert_eq!(
                observation.raw_evidence["choices"],
                json!(["Accept the change", "Keep current", "Ask later"])
            );
            assert!(observation.fingerprint.is_some());
        }

        #[test]
        fn match_answer_matches_a_question_for_each_of_its_choice_plans() {
            for id in ["decline", "later"] {
                let matched = matched(&["accept"], id).expect("a choice plan matches its question");
                assert!(matched.plan() == &choice_plan(id), "{id}");
                assert_eq!(
                    matched.choices(),
                    ["Accept the change", "Keep current", "Ask later"],
                    "{id}"
                );
            }
        }

        #[test]
        fn match_answer_refuses_a_choice_plan_on_a_permission_form_and_a_decision_plan_on_a_question()
         {
            let permission = screen_of(&inspection_fixture_form(
                "write disposable.txt",
                "synthetic-only",
            ));
            let observed = detector().observe(&permission).unwrap();
            assert_eq!(
                observed.kind,
                ObservationKind::Interaction(InteractionClass::PermissionRequest)
            );
            assert!(
                detector()
                    .match_answer(&permission, &allow_plan())
                    .unwrap()
                    .is_some(),
                "the decision plan answers its permission form"
            );
            for id in ["decline", "later"] {
                assert!(
                    detector()
                        .match_answer(&permission, &choice_plan(id))
                        .unwrap()
                        .is_none(),
                    "{id} on a permission form"
                );
            }
            let question = screen_of(&question_fixture_form(&["accept"]));
            assert!(
                detector()
                    .match_answer(&question, &allow_plan())
                    .unwrap()
                    .is_none(),
                "a decision plan on a question"
            );
            assert!(
                detector()
                    .match_answer(&screen_of(&question_notice_form()), &choice_plan("decline"))
                    .unwrap()
                    .is_none(),
                "a choice plan on another question rule"
            );
        }

        #[test]
        fn match_answer_binds_a_choice_plan_to_its_backend_whatever_the_run_version() {
            let screen = screen_of(&question_fixture_form(&["accept"]));
            for version in [Some("0.0.2-synthetic"), Some("99.0.0"), None] {
                let run = Detector::new(&catalog(), CodingAgent::Codex, version);
                assert!(
                    run.match_answer(&screen, &choice_plan("decline"))
                        .unwrap()
                        .is_some(),
                    "{version:?}"
                );
            }
            let other = Detector::new(&catalog(), CodingAgent::Claude, Some(VERSION));
            assert!(
                other
                    .match_answer(&screen, &choice_plan("decline"))
                    .unwrap()
                    .is_none()
            );
        }

        #[test]
        fn marker_focus_resolves_the_one_choice_on_the_marker_row() {
            for (focused, expected) in [
                ("accept", "accept"),
                ("decline", "decline"),
                ("later", "later"),
            ] {
                for id in ["decline", "later"] {
                    let matched = matched(&[focused], id).expect("the question matches");
                    assert_eq!(
                        matched.focused_choice_id(),
                        Some(expected),
                        "{focused} {id}"
                    );
                }
            }
        }

        #[test]
        fn marker_focus_resolves_no_choice_when_the_marker_row_holds_no_choice_label() {
            let unlisted = b"\x1b[0m\x1b[2J\x1b[18;1HSynthetic question?\r\n  Accept the change\r\n  Keep current\r\n> Other option\r\n  Ask later\r\nQuestion end";
            let matched = detector()
                .match_answer(&screen_of(unlisted), &choice_plan("decline"))
                .unwrap()
                .expect("the question with an unlisted focused option matches");
            assert_eq!(matched.focused_choice_id(), None);
        }

        #[test]
        fn marker_focus_resolves_no_choice_when_the_marker_row_holds_several_choice_labels() {
            let mut value = question_fixture_definition();
            value["codex"]["profile"]["rules"][1]["matchers"][4]["pattern"] =
                json!(" / (?P<label>Ask later)$");
            let catalog = crate::coding_agent::catalog::test_support::load(&value).unwrap();
            let plan = catalog
                .answer_plan(
                    CodingAgent::Codex,
                    QUESTION_RULE,
                    &AnswerKey::Choice("decline".into()),
                )
                .unwrap();
            let detector = Detector::new(&catalog, CodingAgent::Codex, Some(VERSION));
            let shared = b"\x1b[0m\x1b[2J\x1b[19;1HSynthetic question?\r\n  Accept the change\r\n> Keep current / Ask later\r\nQuestion end";
            let matched = detector
                .match_answer(&screen_of(shared), &plan)
                .unwrap()
                .expect("the question with two labels on the marker row matches");
            assert_eq!(matched.focused_choice_id(), None);
            let separate = b"\x1b[0m\x1b[2J\x1b[19;1HSynthetic question?\r\n> Accept the change\r\n  Keep current / Ask later\r\nQuestion end";
            let matched = detector
                .match_answer(&screen_of(separate), &plan)
                .unwrap()
                .expect("the question with one label on the marker row matches");
            assert_eq!(matched.focused_choice_id(), Some("accept"));
        }

        #[test]
        fn marker_focus_identity_is_the_capture_and_focused_choice_like_background_focus() {
            let accept = matched(&["accept"], "decline").unwrap();
            let decline = matched(&["decline"], "decline").unwrap();
            for value in [&accept, &decline] {
                assert_eq!(
                    value.focus(),
                    serde_json::to_string(&(value.focus_capture(), value.focused_choice_id()))
                        .unwrap()
                );
            }
            assert_ne!(accept.focus(), decline.focus());
            assert!(accept.semantic() == decline.semantic());
            assert!(!accept.same_request(&decline));
            assert!(accept.same_request(&matched(&["accept"], "decline").unwrap()));
            let a = detector()
                .observe(&screen_of(&question_fixture_form(&["accept"])))
                .unwrap();
            let b = detector()
                .observe(&screen_of(&question_fixture_form(&["decline"])))
                .unwrap();
            assert!(
                a.fingerprint == b.fingerprint,
                "a focus move keeps the episode identity"
            );
        }

        fn framed_catalog() -> ProfileCatalog {
            let mut value = question_fixture_definition();
            value["codex"]["profile"]["rules"][1]["frame"] =
                json!({"require_patterns":[],"reject_patterns":["^Live composer$"]});
            crate::coding_agent::catalog::test_support::load(&value).unwrap()
        }

        #[test]
        fn an_interaction_frame_reject_pattern_suppresses_the_rule_anywhere_on_the_screen() {
            let catalog = framed_catalog();
            let detector = Detector::new(&catalog, CodingAgent::Codex, Some(VERSION));
            let alone = detector
                .observe(&screen_of(&question_fixture_form(&["accept"])))
                .unwrap();
            assert_eq!(
                alone.kind,
                ObservationKind::Interaction(InteractionClass::Question)
            );
            assert_eq!(alone.rule_id, QUESTION_RULE);
            let mut quoted = question_fixture_form(&["accept"]);
            quoted.extend_from_slice(b"\x1b[2;1HLive composer");
            let quoted = detector.observe(&screen_of(&quoted)).unwrap();
            assert_ne!(quoted.rule_id, QUESTION_RULE);
            assert_ne!(
                quoted.kind,
                ObservationKind::Interaction(InteractionClass::Question)
            );
            let plan = catalog
                .answer_plan(
                    CodingAgent::Codex,
                    QUESTION_RULE,
                    &AnswerKey::Choice("decline".into()),
                )
                .unwrap();
            let mut quoted = question_fixture_form(&["accept"]);
            quoted.extend_from_slice(b"\x1b[24;1HLive composer");
            assert!(
                detector
                    .match_answer(&screen_of(&quoted), &plan)
                    .unwrap()
                    .is_none()
            );
        }

        #[test]
        fn an_interaction_frame_require_pattern_must_appear_on_the_screen() {
            let mut value = question_fixture_definition();
            value["codex"]["profile"]["rules"][1]["frame"] = json!({
                "require_patterns":["^Footer: question$"],"reject_patterns":["^Live composer$"]
            });
            let catalog = crate::coding_agent::catalog::test_support::load(&value).unwrap();
            let detector = Detector::new(&catalog, CodingAgent::Codex, Some(VERSION));
            let without = detector
                .observe(&screen_of(&question_fixture_form(&["accept"])))
                .unwrap();
            assert_ne!(without.rule_id, QUESTION_RULE);
            let mut with = question_fixture_form(&["accept"]);
            with.extend_from_slice(b"\x1b[2;1HFooter: question");
            let with = detector.observe(&screen_of(&with)).unwrap();
            assert_eq!(with.rule_id, QUESTION_RULE);
        }
    }

    mod focus_resolution {
        use crate::coding_agent::detector::tests::*;

        fn gated_catalog() -> ProfileCatalog {
            crate::coding_agent::catalog::test_support::load(&gated_fixture_definition()).unwrap()
        }

        fn detector() -> Detector {
            Detector::new(&gated_catalog(), CodingAgent::Codex, Some(VERSION))
        }

        fn gated_plan(decision: PermissionDecision) -> AnswerPlan {
            gated_catalog()
                .answer_plan(
                    CodingAgent::Codex,
                    GATED_RULE,
                    &AnswerKey::Decision(decision),
                )
                .unwrap()
        }

        fn matched(bytes: &[u8], decision: PermissionDecision) -> AnswerMatch {
            detector()
                .match_answer(&screen_of(bytes), &gated_plan(decision))
                .unwrap()
                .expect("the gated form matches regardless of its focus")
        }

        fn focused(bytes: &[u8]) -> Option<String> {
            let allow = matched(bytes, PermissionDecision::Allow);
            let deny = matched(bytes, PermissionDecision::Deny);
            assert_eq!(
                allow.focused_choice_id(),
                deny.focused_choice_id(),
                "both plans read the same focus matcher"
            );
            allow.focused_choice_id().map(str::to_owned)
        }

        #[test]
        fn focus_style_background_resolves_the_one_focused_choice() {
            for (focus, expected) in [("allow", "allow-once"), ("deny", "deny-once")] {
                let bytes = gated_fixture_form("write disposable.txt", focus);
                assert_eq!(focused(&bytes).as_deref(), Some(expected), "{focus}");
                let observation = detector().observe(&screen_of(&bytes)).unwrap();
                assert_eq!(
                    observation.kind,
                    ObservationKind::Interaction(InteractionClass::PermissionRequest)
                );
                assert_eq!(observation.rule_id, GATED_RULE);
                assert_eq!(observation.match_evidence, MatchEvidence::Complete);
                assert_eq!(
                    observation.raw_evidence["choices"],
                    json!(["Allow once", "Deny once"])
                );
            }
        }

        #[test]
        fn focus_style_background_resolves_no_choice_for_none_several_or_an_unlisted_option() {
            for (case, bytes) in [
                ("no styled label", gated_fixture_form("write disposable.txt", "none")),
                (
                    "an option without a choice entry",
                    gated_fixture_form("write disposable.txt", "always"),
                ),
                (
                    "several styled choices",
                    gated_fixture_form_styled(
                        "write disposable.txt",
                        true,
                        &["Allow once", "Deny once"],
                        "",
                        FOCUS_SGR,
                    ),
                ),
                (
                    "a label only partly styled",
                    format!(
                        "\x1b[0m\x1b[2J\x1b[19;1HSynthetic gated request\r\nOperation: write disposable.txt\r\n  {FOCUS_SGR}Allow\x1b[0m once   Always allow   Deny once\r\nSelection: "
                    )
                    .into_bytes(),
                ),
            ] {
                assert_eq!(focused(&bytes), None, "{case}");
            }
        }

        #[test]
        fn focus_style_background_compares_backgrounds_not_theme_colours() {
            for (case, always, row, focus) in [
                ("indexed theme", true, "\x1b[48;5;236m", "\x1b[48;5;214m"),
                (
                    "rgb theme",
                    true,
                    "\x1b[48;2;30;30;30m",
                    "\x1b[48;2;10;200;10m",
                ),
                ("two-option layout", false, "\x1b[48;2;30;30;30m", FOCUS_SGR),
                ("default row background", false, "", "\x1b[48;5;4m"),
            ] {
                for (label, expected) in [("Allow once", "allow-once"), ("Deny once", "deny-once")]
                {
                    let bytes = gated_fixture_form_styled(
                        "write disposable.txt",
                        always,
                        &[label],
                        row,
                        focus,
                    );
                    assert_eq!(focused(&bytes).as_deref(), Some(expected), "{case} {label}");
                }
                let unfocused =
                    gated_fixture_form_styled("write disposable.txt", always, &[], row, focus);
                assert_eq!(focused(&unfocused), None, "{case} on the row background");
            }
        }

        #[test]
        fn styling_only_focus_change_changes_the_request_focus_but_not_its_semantics() {
            let allow = gated_fixture_form("write disposable.txt", "allow");
            let deny = gated_fixture_form("write disposable.txt", "deny");
            let always = gated_fixture_form("write disposable.txt", "always");
            for decision in [PermissionDecision::Allow, PermissionDecision::Deny] {
                let first = matched(&allow, decision);
                let moved = matched(&deny, decision);
                let unlisted = matched(&always, decision);
                assert!(first.semantic() == moved.semantic());
                assert_eq!(first.choices(), moved.choices());
                assert_ne!(first.focus(), moved.focus(), "{decision:?}");
                assert_ne!(first.focus(), unlisted.focus(), "{decision:?}");
                assert!(!first.same_request(&moved));
                assert!(first.same_request(&matched(&allow, decision)));
            }
            let detector = detector();
            let a = detector.observe(&screen_of(&allow)).unwrap();
            let b = detector.observe(&screen_of(&deny)).unwrap();
            assert!(
                a.fingerprint == b.fingerprint,
                "a focus move keeps the episode identity"
            );
        }

        #[test]
        fn continuation_rule_observes_only_the_empty_reason_dialog() {
            let detector = detector();
            let empty = detector
                .observe(&screen_of(&gated_reason_dialog(None)))
                .unwrap();
            assert_eq!(empty.kind, ObservationKind::PermissionContinuation);
            assert_eq!(empty.rule_id, GATED_REASON_RULE);
            assert_eq!(empty.match_evidence, MatchEvidence::Complete);
            assert!(!empty.verified_noninteraction);
            for decision in [PermissionDecision::Allow, PermissionDecision::Deny] {
                assert!(
                    detector
                        .match_answer(
                            &screen_of(&gated_reason_dialog(None)),
                            &gated_plan(decision)
                        )
                        .unwrap()
                        .is_none(),
                    "a continuation is not an answerable request form"
                );
            }
            for reason in ["typed reason", "(empty) and more"] {
                let typed = detector
                    .observe(&screen_of(&gated_reason_dialog(Some(reason))))
                    .unwrap();
                assert_ne!(
                    typed.kind,
                    ObservationKind::PermissionContinuation,
                    "{reason}"
                );
                assert_ne!(typed.rule_id, GATED_REASON_RULE, "{reason}");
            }
        }

        const ROW_SGR: &str = "\x1b[48;2;30;30;30m";

        /// The gated form on a `cols`-wide screen whose choice row is `row`, written from
        /// column 0 after the screen is cleared to the default background.
        fn sized_form(cols: u16, row: &str) -> ScreenSnapshot {
            let mut state = TerminalState::new(TerminalSize { rows: 24, cols }).unwrap();
            state
                .feed(
                    format!(
                        "\x1b[0m\x1b[2J\x1b[19;1HSynthetic gated request\r\nOperation: write disposable.txt\r\n{row}\x1b[0m\r\nSelection: "
                    )
                    .as_bytes(),
                )
                .unwrap();
            state.snapshot()
        }

        fn focused_on(screen: &ScreenSnapshot) -> Option<String> {
            let allow = detector()
                .match_answer(screen, &gated_plan(PermissionDecision::Allow))
                .unwrap()
                .expect("the gated form matches regardless of its focus");
            allow.focused_choice_id().map(str::to_owned)
        }

        #[test]
        fn focus_row_background_is_the_majority_background_not_the_left_edge() {
            let edge = sized_form(
                80,
                &format!(
                    "{ROW_SGR}\x1b[K{FOCUS_SGR}  Allow once {ROW_SGR}  Always allow   Deny once"
                ),
            );
            assert_eq!(
                focused_on(&edge).as_deref(),
                Some("allow-once"),
                "a highlight over column 0 leaves the row background to the majority"
            );
            let last_column = sized_form(
                39,
                &format!("{ROW_SGR}\x1b[K  Allow once   Always allow   {FOCUS_SGR}Deny once"),
            );
            assert_eq!(
                focused_on(&last_column).as_deref(),
                Some("deny-once"),
                "a focused label may reach the last column"
            );
        }

        #[test]
        fn focus_resolves_no_choice_without_a_background_covering_more_than_half_the_row() {
            let half = "\x1b[48;5;236m";
            let split_row = |painted: usize| {
                sized_form(
                    80,
                    &format!(
                        "{half}\x1b[K  {FOCUS_SGR}Allow once{half}   Always allow   Deny once\x1b[{}G\x1b[0m\x1b[K",
                        painted + 1
                    ),
                )
            };
            assert_eq!(
                focused_on(&split_row(40)),
                None,
                "40 painted cells of 80 are not a majority"
            );
            assert_eq!(
                focused_on(&split_row(51)).as_deref(),
                Some("allow-once"),
                "41 cells of the painted background are a majority"
            );
        }
    }

    fn assert_permission(value: &ScreenObservation) {
        assert!(matches!(
            value.kind,
            ObservationKind::Interaction(InteractionClass::PermissionRequest)
        ));
        assert!(matches!(value.match_evidence, MatchEvidence::Complete));
        assert!(value.fingerprint.is_some());
    }

    fn assert_incomplete(value: &ScreenObservation) {
        assert!(!matches!(
            value.kind,
            ObservationKind::Interaction(InteractionClass::PermissionRequest)
        ));
    }

    fn wrapped(operation: &str, cols: u16) -> ScreenSnapshot {
        let mut state = TerminalState::new(TerminalSize { rows: 24, cols }).unwrap();
        state
            .feed(format!("\x1b[2J\x1b[H{}", lines(operation).join("\r\n")).as_bytes())
            .unwrap();
        state.snapshot()
    }

    #[test]
    fn runtime_detector_complete_synthetic_form_returns_its_live_region_and_semantics() {
        let screen = terminal(&lines("write disposable.txt"), 80, false).snapshot();
        let value = observation(&definitions(), &screen);
        assert_permission(&value);
        assert_eq!(value.raw_evidence["native_version"], VERSION);
        assert_eq!(value.rule_id, RULE);
        assert_eq!(value.output_seq, screen.screen_seq);
        let region = value.matched_region.unwrap();
        assert_eq!((region.top, region.bottom), (18, 24));
        assert_eq!(value.raw_evidence["operation"], "write disposable.txt");
        assert_eq!(
            value.raw_evidence["choices"],
            json!(["Allow once", "Deny once"])
        );
        assert!(value.raw_evidence.get("cwd").is_none_or(Value::is_null));
        assert!(!value.verified_noninteraction);
    }

    #[test]
    fn runtime_detector_every_required_live_component_is_indispensable() {
        let original = lines("write disposable.txt");
        assert_permission(&observation(
            &definitions(),
            &terminal(&original, 80, false).snapshot(),
        ));
        for index in 0..original.len() {
            let mut changed = original.clone();
            changed[index] = "unrelated output".into();
            assert_incomplete(&observation(
                &definitions(),
                &terminal(&changed, 80, false).snapshot(),
            ));
        }
    }

    #[test]
    fn runtime_detector_missing_or_empty_configured_capture_keeps_the_rule_incomplete() {
        let mut definition = definitions();
        definition["codex"]["profile"]["rules"][0]["matchers"][0]["pattern"] =
            json!("^Operation: (?P<operation>.*)$");
        assert_permission(&observation(
            &definition,
            &terminal(&lines("write disposable.txt"), 80, false).snapshot(),
        ));
        assert_incomplete(&observation(
            &definition,
            &terminal(&lines(""), 80, false).snapshot(),
        ));
        definition["codex"]["profile"]["rules"][0]["matchers"][0]["pattern"] =
            json!("^Operation: (?:write disposable.txt|(?P<operation>other))$");
        assert_incomplete(&observation(
            &definition,
            &terminal(&lines("write disposable.txt"), 80, false).snapshot(),
        ));
    }

    #[test]
    fn runtime_detector_duplicate_matchers_or_ambiguous_live_regions_remain_incomplete() {
        let mut duplicate = lines("write disposable.txt");
        duplicate.insert(2, "Operation: another disposable.txt".into());
        assert_incomplete(&observation(
            &definitions(),
            &terminal(&duplicate, 80, false).snapshot(),
        ));
        let mut definition = definitions();
        definition["codex"]["profile"]["rules"][0]["region"]["cursor"] = json!("any");
        let one = lines("write disposable.txt");
        assert_permission(&observation(
            &definition,
            &terminal(&one, 80, false).snapshot(),
        ));
        let mut two = one.clone();
        two.extend(one);
        assert_incomplete(&observation(
            &definition,
            &terminal(&two, 80, false).snapshot(),
        ));
    }

    #[test]
    fn runtime_detector_region_limits_screen_selection_and_cursor_are_enforced() {
        let screen = terminal(&lines("write disposable.txt"), 80, false).snapshot();
        let mut definition = definitions();
        definition["codex"]["profile"]["rules"][0]["region"]["max_rows"] = json!(6);
        assert_permission(&observation(&definition, &screen));
        definition["codex"]["profile"]["rules"][0]["region"]["max_rows"] = json!(5);
        assert_incomplete(&observation(&definition, &screen));
        definition = definitions();
        definition["codex"]["profile"]["rules"][0]["region"]["screen"] = json!("alternate");
        assert_incomplete(&observation(&definition, &screen));
        assert_permission(&observation(
            &definition,
            &terminal(&lines("write disposable.txt"), 80, true).snapshot(),
        ));
        let mut terminal = terminal(&lines("write disposable.txt"), 80, false);
        terminal.feed(b"\x1b[1;1H").unwrap();
        assert_incomplete(&observation(&definitions(), &terminal.snapshot()));
        definition = definitions();
        definition["codex"]["profile"]["rules"][0]["region"]["cursor"] = json!("inside");
        assert_incomplete(&observation(&definition, &terminal.snapshot()));
    }

    #[test]
    fn runtime_detector_cursor_endpoint_uses_wide_display_cells() {
        let mut definition = definitions();
        definition["codex"]["profile"]["rules"][0]["region"]["end_pattern"] =
            json!("^Selection界: $");
        let mut rows = lines("write disposable.txt");
        *rows.last_mut().unwrap() = "Selection界: ".into();
        let mut state = terminal(&rows, 80, false);
        assert_eq!(state.snapshot().cursor.map(|(_, col)| col), Some(13));
        assert_permission(&observation(&definition, &state.snapshot()));
        state.feed(b"\x1b[24;13H").unwrap();
        assert_incomplete(&observation(&definition, &state.snapshot()));
    }

    #[test]
    fn runtime_detector_soft_wrap_preserves_identity_while_significant_spaces_change_it() {
        let operation = "printf 'a significant quoted operation with repeated  internal spaces'";
        let wide = observation(&definitions(), &wrapped(operation, 100));
        let narrow = observation(&definitions(), &wrapped(operation, 40));
        assert_permission(&wide);
        assert_permission(&narrow);
        assert!(wide.fingerprint == narrow.fingerprint);
        assert_eq!(
            wide.raw_evidence["operation"],
            narrow.raw_evidence["operation"]
        );
        let changed =
            permission("printf 'a significant quoted operation with repeated internal spaces'");
        assert_permission(&changed);
        assert!(wide.fingerprint != changed.fingerprint);
    }

    #[test]
    fn runtime_detector_region_extraction_preserves_hard_newlines() {
        let mut definition = definitions();
        definition["codex"]["profile"]["rules"][0]["matchers"][0] = json!({"id":"operation","scope":"region","pattern":"(?m)^Operation: (?P<operation>[\\s\\S]+?)\\n> Allow once$"});
        let first = observation(&definition, &wrapped("printf 'ab'", 80));
        let second = observation(&definition, &wrapped("printf 'a\r\nb'", 80));
        assert_permission(&first);
        assert_permission(&second);
        assert_eq!(second.raw_evidence["operation"], "printf 'a\nb'");
        assert!(first.fingerprint != second.fingerprint);
    }

    #[test]
    fn runtime_detector_decoration_and_geometry_keep_stable_semantics() {
        let value = permission("write disposable.txt");
        let mut state = terminal(&lines("write disposable.txt"), 100, false);
        state.feed(b"\x1b[1;1Hspinner 123\x1b[24;12H").unwrap();
        let redraw = observation(&definitions(), &state.snapshot());
        assert_permission(&redraw);
        assert!(value.fingerprint == redraw.fingerprint);
        let changed = permission("write another-disposable.txt");
        assert!(value.fingerprint != changed.fingerprint);
    }

    #[test]
    fn runtime_detector_fingerprints_carry_no_native_version() {
        let catalog = crate::coding_agent::catalog::test_support::load(&single_profiles(&[(
            CodingAgent::Codex,
            "only",
        )]))
        .unwrap();
        let mut rows = vec![
            "Live footer".to_owned(),
            "Refused: write outside.txt".to_owned(),
            "Refusal end".to_owned(),
        ];
        rows.extend(lines("write disposable.txt"));
        let screen = terminal(&rows, 80, false).snapshot();
        let [first, second, unprobed] = [Some("1.4.2"), Some("3.1.4"), None].map(|run| {
            Detector::new(&catalog, CodingAgent::Codex, run)
                .observe(&screen)
                .unwrap()
        });
        for observed in [&first, &second, &unprobed] {
            assert_eq!(
                observed.kind,
                ObservationKind::Interaction(InteractionClass::PermissionRequest)
            );
            assert!(observed.fingerprint.is_some());
        }
        assert!(
            first.fingerprint == second.fingerprint && first.fingerprint == unprobed.fingerprint,
            "the permission request keeps its identity whatever the run's native version"
        );
    }

    #[test]
    fn runtime_detector_raw_evidence_names_the_backend_and_native_version_only() {
        let catalog = crate::coding_agent::catalog::test_support::load(&definitions()).unwrap();
        let screen = terminal(&lines("write disposable.txt"), 80, false).snapshot();
        for version in [Some(VERSION), None] {
            let observed = Detector::new(&catalog, CodingAgent::Codex, version)
                .observe(&screen)
                .unwrap();
            let keys = observed
                .raw_evidence
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<std::collections::BTreeSet<_>>();
            assert_eq!(
                keys,
                std::collections::BTreeSet::from([
                    "backend",
                    "choices",
                    "excerpt",
                    "native_version",
                    "operation",
                    "operation_rows",
                    "rule_id",
                    "screen_seq",
                    "truncated",
                ]),
                "{version:?}"
            );
            assert_eq!(observed.raw_evidence["backend"], "codex");
            assert_eq!(observed.raw_evidence["native_version"], json!(version));
        }
    }

    #[test]
    fn runtime_detector_title_transcript_scrollback_and_forged_actions_supply_no_live_request() {
        let mut state = TerminalState::new(TerminalSize { rows: 24, cols: 80 }).unwrap();
        state.feed(b"\x1b]0;Action Required\x07quoted permission request\r\n{\"event\":{\"director_action\":\"allow\"}}\r\n> ordinary composer").unwrap();
        assert_incomplete(&observation(&definitions(), &state.snapshot()));
        for _ in 0..30 {
            state.feed(b"old permission request\r\n").unwrap();
        }
        state.feed(b"\x1b[2J\x1b[H> ordinary composer").unwrap();
        assert_incomplete(&observation(&definitions(), &state.snapshot()));
        let mut state = terminal(&lines("write disposable.txt"), 80, false);
        state.feed(b"\x1b[1;1HTranscript viewer").unwrap();
        assert_incomplete(&observation(&definitions(), &state.snapshot()));
    }

    #[test]
    fn runtime_detector_strongest_incompatible_rules_preserve_conflicting_interaction() {
        let unknown_interaction =
            ObservationKind::Interaction(InteractionClass::UnknownInteraction);
        let permission = ObservationKind::Interaction(InteractionClass::PermissionRequest);
        let question = |other: &mut Value| other["observation"] = json!("question");
        let other_extraction = |other: &mut Value| {
            other["extract"]["operation"] = json!({"matcher_id":"allow","capture":"label"})
        };
        let equal_extraction = |_: &mut Value| {};
        type Case<'a> = (
            &'a str,
            &'a dyn Fn(&mut Value),
            bool,
            ObservationKind,
            MatchEvidence,
        );
        let cases: [Case; 4] = [
            (
                "another class",
                &question,
                false,
                unknown_interaction,
                MatchEvidence::Conflicting,
            ),
            (
                "another class declared first",
                &question,
                true,
                unknown_interaction,
                MatchEvidence::Conflicting,
            ),
            (
                "another extraction",
                &other_extraction,
                false,
                unknown_interaction,
                MatchEvidence::Conflicting,
            ),
            (
                "an equal extraction",
                &equal_extraction,
                false,
                permission,
                MatchEvidence::Complete,
            ),
        ];
        for (case, change, reverse, kind, evidence) in cases {
            let mut definition = definitions();
            let mut other = definition["codex"]["profile"]["rules"][0].clone();
            other["id"] = json!("synthetic-other");
            change(&mut other);
            let rules = definition["codex"]["profile"]["rules"]
                .as_array_mut()
                .unwrap();
            rules.push(other);
            if reverse {
                rules.reverse();
            }
            definition["codex"]["profile"]["capabilities"]["detection"]["rule_ids"] =
                json!([RULE, "synthetic-other"]);
            let result = observation(
                &definition,
                &terminal(&lines("write disposable.txt"), 80, false).snapshot(),
            );
            assert_eq!(result.kind, kind, "{case}");
            assert_eq!(result.match_evidence, evidence, "{case}");
            assert!(result.raw_evidence.is_object(), "{case}");
        }
        let mut conflicting = definition(None, None);
        let mut twin = conflicting["codex"]["profile"]["rules"][0].clone();
        twin["id"] = json!("synthetic-unknown-twin");
        twin["observation"] = json!("unknown");
        twin["verified_noninteraction"] = json!(false);
        conflicting["codex"]["profile"]["rules"]
            .as_array_mut()
            .unwrap()
            .push(twin);
        conflicting["codex"]["profile"]["capabilities"]["detection"] =
            json!({"rule_ids":["synthetic-unknown-twin"],"fixture_ids":[FIXTURE]});
        let composers = observation(
            &conflicting,
            &terminal(&["Synthetic state".into(), "State end".into()], 80, false).snapshot(),
        );
        assert_eq!(
            composers.kind,
            ObservationKind::Unknown,
            "conflicting non-interaction rules"
        );
        assert_eq!(composers.match_evidence, MatchEvidence::Conflicting);
        assert!(!composers.verified_noninteraction);
    }

    #[test]
    fn runtime_detector_lower_priority_rule_cannot_override_the_stronger_permission_form() {
        let mut definition = definitions();
        let mut other = definition["codex"]["profile"]["rules"][0].clone();
        other["id"] = json!("synthetic-lower");
        other["observation"] = json!("question");
        other["priority"] = json!(99);
        definition["codex"]["profile"]["rules"]
            .as_array_mut()
            .unwrap()
            .insert(0, other);
        definition["codex"]["profile"]["capabilities"]["detection"]["rule_ids"] =
            json!([RULE, "synthetic-lower"]);
        assert_permission(&observation(
            &definition,
            &terminal(&lines("write disposable.txt"), 80, false).snapshot(),
        ));
    }

    #[test]
    fn runtime_detector_other_interaction_classes_remain_distinct() {
        for (kind, class) in [
            ("question", InteractionClass::Question),
            ("unknown_interaction", InteractionClass::UnknownInteraction),
        ] {
            let value = state_observation(kind, false);
            assert!(matches!(value.kind,ObservationKind::Interaction(actual) if actual==class));
            assert!(matches!(value.match_evidence, MatchEvidence::Complete));
        }
    }

    #[test]
    fn runtime_detector_composer_requires_its_own_positive_evidence() {
        assert!(matches!(
            state_observation("composer_empty", true).kind,
            ObservationKind::ComposerEmpty
        ));
        let empty = terminal(&[], 80, false).snapshot();
        let unknown = observation(&definitions(), &empty);
        assert!(matches!(unknown.kind, ObservationKind::Unknown));
        assert!(matches!(unknown.match_evidence, MatchEvidence::Absent));
        assert!(unknown.fingerprint.is_none());
    }

    #[test]
    fn runtime_detector_unsupported_version_reports_absent_evidence_without_nearby_profile() {
        let catalog = crate::coding_agent::catalog::test_support::load(&definitions()).unwrap();
        let value = Detector::new(&catalog, CodingAgent::Claude, Some(VERSION))
            .observe(&terminal(&lines("write disposable.txt"), 80, false).snapshot())
            .unwrap();
        assert!(matches!(value.kind, ObservationKind::Unknown));
        assert!(matches!(value.match_evidence, MatchEvidence::Absent));
        assert!(value.fingerprint.is_none());
    }

    mod operation_rows {
        use crate::coding_agent::detector::tests::*;

        const MARGIN: &str = "    ";

        /// The synthetic form with a region-scoped operation that captures every row between
        /// the `Operation:` prefix and the choice rows.
        fn rowed(margin_rows: Option<&str>, trailer: Option<&str>) -> Value {
            let mut value = definitions();
            let rule = &mut value["codex"]["profile"]["rules"][0];
            rule["matchers"][0] = json!({
                "id":"operation","scope":"region",
                "pattern":"(?m)^Operation: (?P<operation>[^\\n]+(?:\\n[^>\\n][^\\n]*)*)\\n> Allow once$"
            });
            let operation = &mut rule["extract"]["operation"];
            operation["row_margin"] = json!(MARGIN);
            if let Some(margin_rows) = margin_rows {
                operation["margin_rows"] = json!(margin_rows);
            }
            if let Some(trailer) = trailer {
                operation["row_trailer"] = json!(trailer);
            }
            value
        }

        fn form(rows: &[&str]) -> ScreenSnapshot {
            let mut lines = vec!["Synthetic permission request".to_owned()];
            lines.push(format!("Operation: {}", rows[0]));
            lines.extend(rows[1..].iter().map(|row| (*row).to_owned()));
            lines.extend([
                "> Allow once".to_owned(),
                "  Deny once".to_owned(),
                "Request form: synthetic-only".to_owned(),
                "Selection: ".to_owned(),
            ]);
            terminal(&lines, 80, false).snapshot()
        }

        fn operation(definition: &Value, rows: &[&str]) -> Option<(String, u64)> {
            let observed = observation(definition, &form(rows));
            (observed.kind == ObservationKind::Interaction(InteractionClass::PermissionRequest))
                .then(|| {
                    (
                        observed.raw_evidence["operation"]
                            .as_str()
                            .unwrap()
                            .to_owned(),
                        observed.raw_evidence["operation_rows"].as_u64().unwrap(),
                    )
                })
        }

        #[test]
        fn continuation_margin_rows_exempt_the_first_row_and_strip_every_later_margin() {
            let definition = rowed(Some("continuation"), None);
            assert_eq!(
                operation(&definition, &["cat /long/path/", "    to/the/file.txt"]),
                Some(("cat /long/path/\nto/the/file.txt".to_owned(), 2))
            );
            assert_eq!(
                operation(&definition, &["printf one", "    two   ", "    three"]),
                Some(("printf one\ntwo\nthree".to_owned(), 3))
            );
            assert_eq!(
                operation(&definition, &["write disposable.txt"]),
                Some(("write disposable.txt".to_owned(), 1))
            );
        }

        #[test]
        fn a_selected_row_without_its_margin_fails_the_match() {
            let continuation = rowed(Some("continuation"), None);
            assert_eq!(
                operation(&continuation, &["cat /long/path/", "  to/the/file.txt"]),
                None
            );
            for all in [rowed(Some("all"), None), rowed(None, None)] {
                assert_eq!(
                    operation(&all, &["cat /long/path/", "    to/the/file.txt"]),
                    None,
                    "the default margin rows include the first row"
                );
            }
        }

        #[test]
        fn the_default_margin_rows_keep_the_shipped_all_rows_extraction() {
            let mut definition = rowed(None, None);
            definition["codex"]["profile"]["rules"][0]["matchers"][0]["pattern"] = json!(
                "(?m)^Operation:(?P<operation> [^\\n]+(?:\\n[^>\\n][^\\n]*)*)\\n> Allow once$"
            );
            definition["codex"]["profile"]["rules"][0]["extract"]["operation"]["row_margin"] =
                json!(" ");
            let explicit = {
                let mut value = definition.clone();
                value["codex"]["profile"]["rules"][0]["extract"]["operation"]["margin_rows"] =
                    json!("all");
                value
            };
            for value in [&definition, &explicit] {
                assert_eq!(
                    operation(value, &["cat /long/path/", " to/the/file.txt"]),
                    Some(("cat /long/path/\nto/the/file.txt".to_owned(), 2))
                );
            }
        }

        #[test]
        fn a_trailer_is_removed_with_its_preceding_whitespace_before_the_margin() {
            let definition = rowed(Some("continuation"), Some("█"));
            assert_eq!(
                operation(
                    &definition,
                    &["cat /long/path/      █", "    to/the/file.txt     █  "]
                ),
                Some(("cat /long/path/\nto/the/file.txt".to_owned(), 2))
            );
            assert_eq!(
                operation(&definition, &["cat /long/path/█", "    to/the/file.txt"]),
                Some(("cat /long/path/\nto/the/file.txt".to_owned(), 2)),
                "a row without the trailer keeps its text"
            );
            assert_eq!(
                operation(&definition, &["cat a█b", "    c █ d"]),
                Some(("cat a█b\nc █ d".to_owned(), 2)),
                "the trailer is removed only at the row end"
            );
        }

        #[test]
        fn a_trailer_applies_to_a_single_row_operation_without_a_margin() {
            let mut definition = definitions();
            definition["codex"]["profile"]["rules"][0]["extract"]["operation"]["row_trailer"] =
                json!("█");
            let observed = observation(
                &definition,
                &terminal(&lines("write disposable.txt   █"), 80, false).snapshot(),
            );
            assert_permission(&observed);
            assert_eq!(observed.raw_evidence["operation"], "write disposable.txt");
            assert_eq!(observed.raw_evidence["operation_rows"], 1);
        }

        #[test]
        fn a_blank_margined_row_inside_a_multi_line_command_still_matches() {
            let mut definition = rowed(None, None);
            definition["codex"]["profile"]["rules"][0]["matchers"][0]["pattern"] =
                json!("(?m)^Operation:(?P<operation> [^\\n]+(?:\\n [^\\n]*)*)\\n> Allow once$");
            definition["codex"]["profile"]["rules"][0]["extract"]["operation"]["row_margin"] =
                json!(" ");
            assert_eq!(
                operation(&definition, &["printf one", " ", " printf two"]),
                Some(("printf one\n\nprintf two".to_owned(), 3)),
                "margin removal precedes trimming, so a margin-only row is an empty row"
            );
        }
    }

    mod opencode_layouts {
        use crate::coding_agent::detector::tests::*;

        const VERSION: &str = "2.1.4";
        const PERMISSION_RULE: &str = "opencode-shell-permission";
        const REASON_RULE: &str = "opencode-reject-reason";
        const CHOICES: &str = "   Allow once   Always allow   Reject";
        const CONTROLS: &str = "⇆ select  enter confirm  esc reject";
        const PROBE_DIRECTORY: &str = "/tmp/cafleet-194/opencode-narrow-cells-057/";

        enum Layout {
            Wide,
            Split,
            Broken,
            ControlsOnly,
            InterposedRow,
        }

        fn shell_rule() -> Value {
            bundled_files()["opencode"]["profile"]["rules"]
                .as_array()
                .unwrap()
                .iter()
                .find(|rule| rule["id"] == PERMISSION_RULE)
                .expect("bundled OpenCode shell permission rule")
                .clone()
        }

        fn continuation_margin() -> String {
            shell_rule()["extract"]["operation"]["row_margin"]
                .as_str()
                .expect("the OpenCode operation declares its continuation margin")
                .to_owned()
        }

        /// A row of the command box: `text`, then the scrollbar column four cells before the
        /// right edge, as the 120-column capture shows it.
        fn boxed(cols: usize, text: &str) -> String {
            let width = cols - 4;
            assert!(text.chars().count() < width, "{text:?} fits the box");
            format!("{text:<width$}█   ")
        }

        fn form_rows(cols: usize, command: &[&str], layout: Layout) -> Vec<String> {
            let margin = continuation_margin();
            let mut rows = vec![
                "  △ Permission required".to_owned(),
                String::new(),
                boxed(cols, "   # Shell command"),
                boxed(cols, ""),
                boxed(cols, &format!("  $ {}", command[0])),
            ];
            rows.extend(
                command[1..]
                    .iter()
                    .map(|row| boxed(cols, &format!("{margin}{row}"))),
            );
            rows.extend([
                boxed(cols, ""),
                boxed(cols, ""),
                String::new(),
                String::new(),
            ]);
            let controls = format!("  {CONTROLS}");
            match layout {
                Layout::Wide => {
                    let padding = cols - CHOICES.chars().count() - CONTROLS.chars().count() - 3;
                    rows.push(format!("{CHOICES}{}{CONTROLS}   ", " ".repeat(padding)));
                }
                Layout::Split => rows.extend([CHOICES.to_owned(), String::new(), controls]),
                Layout::Broken => rows.extend([
                    "   Allow once   Always allow".to_owned(),
                    "   Reject".to_owned(),
                    controls,
                ]),
                Layout::ControlsOnly => rows.extend([String::new(), controls]),
                Layout::InterposedRow => {
                    rows.extend([CHOICES.to_owned(), "   Press a key".to_owned(), controls])
                }
            }
            rows
        }

        fn paint(cols: usize, rows: &[String]) -> ScreenSnapshot {
            let mut state = TerminalState::new(TerminalSize {
                rows: 36,
                cols: u16::try_from(cols).unwrap(),
            })
            .unwrap();
            state.feed(b"\x1b[2J").unwrap();
            for (index, row) in rows.iter().enumerate() {
                if !row.is_empty() {
                    state
                        .feed(format!("\x1b[{};1H{row}", index + 11).as_bytes())
                        .unwrap();
                }
            }
            state.snapshot()
        }

        fn form(cols: usize, command: &[&str], layout: Layout) -> ScreenSnapshot {
            paint(cols, &form_rows(cols, command, layout))
        }

        fn observe(screen: &ScreenSnapshot) -> ScreenObservation {
            observe_bundled(CodingAgent::Opencode, VERSION, screen)
        }

        fn assert_request(observed: &ScreenObservation, operation: &str) {
            assert_eq!(
                observed.kind,
                ObservationKind::Interaction(InteractionClass::PermissionRequest)
            );
            assert_eq!(observed.rule_id, PERMISSION_RULE);
            assert_eq!(observed.match_evidence, MatchEvidence::Complete);
            assert_eq!(observed.raw_evidence["operation"], operation);
            assert_eq!(
                observed.raw_evidence["operation_rows"],
                operation.split('\n').count()
            );
            assert_eq!(
                observed.raw_evidence["choices"],
                json!(["Allow once", "Reject"])
            );
            assert!(observed.fingerprint.is_some());
        }

        fn assert_no_request(observed: &ScreenObservation, case: &str) {
            assert_ne!(
                observed.kind,
                ObservationKind::Interaction(InteractionClass::PermissionRequest),
                "{case}"
            );
            assert_ne!(observed.rule_id, PERMISSION_RULE, "{case}");
            assert!(observed.fingerprint.is_none(), "{case}");
        }

        fn allow_match(screen: &ScreenSnapshot) -> AnswerMatch {
            let plan = ProfileCatalog::bundled()
                .answer_plan(
                    CodingAgent::Opencode,
                    PERMISSION_RULE,
                    &AnswerKey::Decision(PermissionDecision::Allow),
                )
                .unwrap();
            bundled_detector(CodingAgent::Opencode, VERSION)
                .match_answer(screen, &plan)
                .unwrap()
                .expect("the form matches the allow plan")
        }

        fn wrapped() -> [&'static str; 2] {
            [PROBE_DIRECTORY, "permission-probe allow"]
        }

        #[test]
        fn opencode_split_layout_reports_every_displayed_command_row() {
            let observed = observe(&form(57, &wrapped(), Layout::Split));
            assert_request(
                &observed,
                &format!("{PROBE_DIRECTORY}\npermission-probe allow"),
            );
            let single = observe(&form(57, &["/tmp/x/permission-probe allow"], Layout::Split));
            assert_request(&single, "/tmp/x/permission-probe allow");
        }

        #[test]
        fn opencode_wide_layout_keeps_its_single_row_request() {
            let command = "/tmp/cafleet-194/opencode-cells-001/permission-probe allow";
            assert_request(&observe(&form(120, &[command], Layout::Wide)), command);
        }

        /// `rows` with the scrollbar thumb replaced on the given rows, as a command box that
        /// scrolls shows a shorter thumb than its track.
        fn clipped(mut rows: Vec<String>, thumb_row: usize, track_rows: &[usize]) -> Vec<String> {
            rows[thumb_row] = rows[thumb_row].replacen('█', "▀", 1);
            for &row in track_rows {
                rows[row] = rows[row].replacen('█', " ", 1);
            }
            rows
        }

        #[test]
        fn opencode_clipped_commands_yield_no_request_for_either_request_rule() {
            let split = form_rows(57, &wrapped(), Layout::Split);
            let compact_command = [
                "/tmp/cafleet-194/opencode-survey-",
                "036/permission-probe allow",
            ];
            let compact = compact_rows(36, &compact_command, Compact::OwnControls);
            for (case, cols, rows) in [
                (
                    "split, thumb above every command row",
                    57,
                    clipped(split.clone(), 2, &[4, 5]),
                ),
                (
                    "split, a later command row off the thumb",
                    57,
                    clipped(split.clone(), 5, &[]),
                ),
                (
                    "compact, thumb above every command row",
                    36,
                    clipped(compact.clone(), 1, &[2, 3]),
                ),
                (
                    "compact, a later command row off the thumb",
                    36,
                    clipped(compact.clone(), 3, &[]),
                ),
            ] {
                assert_no_request(&observe(&paint(cols, &rows)), case);
            }
        }

        #[test]
        fn opencode_forms_outside_the_supported_layouts_yield_no_request() {
            let mut headless = form_rows(57, &wrapped(), Layout::Split);
            headless[0] = String::new();
            let mut stray = form_rows(57, &wrapped(), Layout::Split);
            stray.insert(6, boxed(57, "stray text"));
            for (case, screen) in [
                ("broken layout", form(57, &wrapped(), Layout::Broken)),
                (
                    "controls without a choice row",
                    form(57, &wrapped(), Layout::ControlsOnly),
                ),
                (
                    "a row between the choices and the controls",
                    form(57, &wrapped(), Layout::InterposedRow),
                ),
                (
                    "a continuation row indented past the margin",
                    form(
                        57,
                        &[PROBE_DIRECTORY, " permission-probe allow"],
                        Layout::Split,
                    ),
                ),
                (
                    "a row without the margin before the box end",
                    paint(57, &stray),
                ),
                ("form text outside a live region", paint(57, &headless)),
            ] {
                assert_no_request(&observe(&screen), case);
            }
        }

        #[test]
        fn opencode_layouts_differ_in_focus_capture_and_rewraps_differ_in_identity() {
            let command = format!("{PROBE_DIRECTORY}permission-probe allow");
            let wide = form(120, &[command.as_str()], Layout::Wide);
            let split = form(57, &wrapped(), Layout::Split);
            assert_ne!(
                allow_match(&wide).focus(),
                allow_match(&split).focus(),
                "the focus capture is part of the request identity"
            );
            assert!(observe(&wide).fingerprint != observe(&split).fingerprint);
            let rewrapped = form(
                57,
                &[
                    "/tmp/cafleet-194/opencode-narrow-",
                    "cells-057/permission-probe allow",
                ],
                Layout::Split,
            );
            assert!(
                observe(&split).fingerprint != observe(&rewrapped).fingerprint,
                "a moved row break is a different request"
            );
            assert!(
                observe(&split).fingerprint
                    == observe(&form(57, &wrapped(), Layout::Split)).fingerprint,
                "an unchanged form keeps its identity"
            );
            assert!(
                allow_match(&split).focus()
                    == allow_match(&form(57, &wrapped(), Layout::Split)).focus()
            );
        }

        fn dialog(placeholder: Option<&str>) -> ScreenSnapshot {
            let mut rows = vec![
                "  △ Reject permission".to_owned(),
                String::new(),
                "  Tell OpenCode what to do differently".to_owned(),
            ];
            rows.extend(std::iter::repeat_n(String::new(), 7));
            if let Some(text) = placeholder {
                rows.push(format!("  {text}"));
            }
            rows.push("  enter confirm  esc cancel".to_owned());
            paint(57, &rows)
        }

        #[test]
        fn opencode_split_reject_dialog_requires_the_empty_placeholder() {
            let empty = observe(&dialog(Some("Tell OpenCode what to do differently")));
            assert_eq!(empty.kind, ObservationKind::PermissionContinuation);
            assert_eq!(empty.rule_id, REASON_RULE);
            assert_eq!(empty.match_evidence, MatchEvidence::Complete);
            for (case, screen) in [
                ("a prompt-only dialog", dialog(None)),
                (
                    "a typed reason",
                    dialog(Some("run it in the sandbox instead")),
                ),
                (
                    "a typed copy of the placeholder with more text",
                    dialog(Some("Tell OpenCode what to do differently!")),
                ),
            ] {
                let observed = observe(&screen);
                assert_ne!(
                    observed.kind,
                    ObservationKind::PermissionContinuation,
                    "{case}"
                );
                assert_ne!(observed.rule_id, REASON_RULE, "{case}");
            }
        }

        const COMPACT_RULE: &str = "opencode-shell-permission-compact";
        const COMPACT_CHOICES: &str = " Allow once   Always allow   Reject";
        const COMPACT_CONTROLS: &str = "pgup/pgdn scroll";

        enum Compact {
            SharedControls,
            OwnControls,
            Broken,
            NoControls,
        }

        /// A compact command-box row: `text` at column 0 and the scrollbar column at the right
        /// edge, as the 36-, 52- and 55-column captures show it.
        fn compact_boxed(cols: usize, text: &str) -> String {
            let width = cols - 1;
            assert!(text.chars().count() <= width, "{text:?} fits the box");
            format!("{text:<width$}█")
        }

        fn compact_rows(cols: usize, command: &[&str], layout: Compact) -> Vec<String> {
            let mut rows = vec![
                "△ Permission required".to_owned(),
                compact_boxed(cols, "# Shell command"),
                compact_boxed(cols, &format!("$ {}", command[0])),
            ];
            rows.extend(command[1..].iter().map(|row| compact_boxed(cols, row)));
            rows.extend((0..3).map(|_| compact_boxed(cols, "")));
            match layout {
                Compact::SharedControls => {
                    let padding = cols - COMPACT_CHOICES.chars().count() - COMPACT_CONTROLS.len();
                    rows.push(format!(
                        "{COMPACT_CHOICES}{}{COMPACT_CONTROLS}",
                        " ".repeat(padding)
                    ));
                }
                Compact::OwnControls => {
                    rows.extend([COMPACT_CHOICES.to_owned(), COMPACT_CONTROLS.to_owned()])
                }
                Compact::Broken => rows.extend([
                    " Allow once   Always allow".to_owned(),
                    " Reject".to_owned(),
                    COMPACT_CONTROLS.to_owned(),
                ]),
                Compact::NoControls => rows.push(COMPACT_CHOICES.to_owned()),
            }
            rows
        }

        fn compact(cols: usize, command: &[&str], layout: Compact) -> ScreenSnapshot {
            paint(cols, &compact_rows(cols, command, layout))
        }

        fn assert_compact_request(observed: &ScreenObservation, operation: &str) {
            assert_eq!(
                observed.kind,
                ObservationKind::Interaction(InteractionClass::PermissionRequest)
            );
            assert_eq!(observed.rule_id, COMPACT_RULE);
            assert_eq!(observed.match_evidence, MatchEvidence::Complete);
            assert_eq!(observed.raw_evidence["operation"], operation);
            assert_eq!(
                observed.raw_evidence["operation_rows"],
                operation.split('\n').count()
            );
            assert_eq!(
                observed.raw_evidence["choices"],
                json!(["Allow once", "Reject"])
            );
            assert!(observed.fingerprint.is_some());
        }

        #[test]
        fn opencode_compact_layout_reports_every_displayed_command_row() {
            for (cols, command, layout) in [
                (
                    55,
                    [
                        "/tmp/cafleet-194/opencode-survey-055/permission-",
                        "probe allow",
                    ],
                    Compact::SharedControls,
                ),
                (
                    52,
                    [
                        "/tmp/cafleet-194/opencode-survey-052/permission-",
                        "probe allow",
                    ],
                    Compact::OwnControls,
                ),
                (
                    36,
                    [
                        "/tmp/cafleet-194/opencode-survey-",
                        "036/permission-probe allow",
                    ],
                    Compact::OwnControls,
                ),
            ] {
                assert_compact_request(
                    &observe(&compact(cols, &command, layout)),
                    &command.join("\n"),
                );
            }
            assert_compact_request(
                &observe(&compact(
                    55,
                    &["/tmp/x/permission-probe allow"],
                    Compact::SharedControls,
                )),
                "/tmp/x/permission-probe allow",
            );
        }

        #[test]
        fn opencode_compact_forms_outside_the_layout_yield_no_request() {
            let command = [
                "/tmp/cafleet-194/opencode-survey-",
                "036/permission-probe allow",
            ];
            let mut stray = compact_rows(36, &command, Compact::OwnControls);
            stray.insert(5, compact_boxed(36, "stray text"));
            let mut headless = compact_rows(36, &command, Compact::OwnControls);
            headless[0] = String::new();
            let mut margined = compact_rows(36, &command, Compact::OwnControls);
            margined[0] = "  △ Permission required".to_owned();
            for (case, screen) in [
                (
                    "broken layout",
                    compact(35, &["/tmp/x/permission-probe allow"], Compact::Broken),
                ),
                (
                    "no control text",
                    compact(36, &command, Compact::NoControls),
                ),
                (
                    "a continuation row beginning with a space",
                    compact(
                        36,
                        &["/tmp/cafleet-194/opencode-survey-", " 036/permission-probe"],
                        Compact::OwnControls,
                    ),
                ),
                ("a row after the box end", paint(36, &stray)),
                ("form text outside a live region", paint(36, &headless)),
                ("a wide/split heading margin", paint(36, &margined)),
            ] {
                assert_no_request(&observe(&screen), case);
            }
        }
    }

    mod claude_footer_fit {
        use crate::coding_agent::catalog::LiteralFraming;
        use crate::coding_agent::detector::tests::*;

        #[test]
        fn verified_claude_borders_bound_the_footer_without_increasing_fit() {
            let cases = [
                ("normal footer", "───", "mode\r\nstatus", Some(4), 7),
                ("border without a footer", "───", "", Some(2), 7),
                (
                    "three custom rows and mode",
                    "───",
                    "custom 0\r\ncustom 1\r\ncustom 2\r\nmode",
                    Some(6),
                    5,
                ),
                (
                    "gap above the last nonblank row",
                    "───",
                    "custom 0\r\n\r\n\r\nmode",
                    Some(6),
                    5,
                ),
                (
                    "eight custom rows",
                    "───",
                    "custom 0\r\ncustom 1\r\ncustom 2\r\ncustom 3\r\ncustom 4\r\ncustom 5\r\ncustom 6\r\ncustom 7",
                    Some(10),
                    1,
                ),
                (
                    "missing closing border",
                    "",
                    "custom 0\r\ncustom 1\r\ncustom 2\r\nmode",
                    None,
                    7,
                ),
            ];
            let detector = Detector::new(ProfileCatalog::bundled(), CodingAgent::Claude, None);
            for (name, border, footer, measured, capacity) in cases {
                let bytes = format!("\x1b[10;1H───\r\n❯\u{a0}\r\n{border}\r\n{footer}\x1b[11;3H");
                let live = detector
                    .composer_geometry(&screen_of(bytes.as_bytes()))
                    .unwrap()
                    .unwrap_or_else(|| panic!("{name}: the composer selects its text rule"));
                assert_eq!(live.measured_reserved_rows, measured, "{name}");
                let fits = |rows: usize| {
                    live.fits(
                        &"x".repeat((rows - 1) * 75 + 1),
                        LiteralFraming::Plain,
                        Headroom::Transient,
                    )
                };
                assert!(fits(capacity), "{name}: {capacity} rows fit");
                assert!(!fits(capacity + 1), "{name}: {capacity} rows is the limit");
            }
            assert!(
                detector
                    .composer_geometry(&screen_of(b""))
                    .unwrap()
                    .is_none()
            );
        }
    }

    mod cursor_free {
        use crate::coding_agent::detector::tests::*;

        const EMPTY_RULE: &str = "synthetic-composer_empty";

        fn detector(definition: &Value) -> Detector {
            Detector::new(
                &load(definition).unwrap(),
                CodingAgent::Codex,
                Some(VERSION),
            )
        }

        fn without(mut screen: ScreenSnapshot, cursor: bool, alternate: bool) -> ScreenSnapshot {
            if !cursor {
                screen.cursor = None;
            }
            if !alternate {
                screen.alternate_screen = None;
            }
            screen
        }

        fn cursor_free(screen: ScreenSnapshot) -> ScreenSnapshot {
            without(screen, false, false)
        }

        fn composer_definition(cursor: &str, screen: &str) -> Value {
            let mut value = simple_definition("composer_empty", true);
            value["codex"]["profile"]["rules"][0]["region"]["cursor"] = json!(cursor);
            value["codex"]["profile"]["rules"][0]["region"]["screen"] = json!(screen);
            value
        }

        const STATE_REGION_WITH_CURSOR_AWAY: &[u8] =
            b"\x1b[2J\x1b[10;1HSynthetic state\r\nState end\x1b[1;1H";

        #[test]
        fn a_capture_without_a_cursor_treats_every_cursor_condition_as_any() {
            for cursor in ["at_end", "after_prompt", "inside"] {
                let detector = detector(&composer_definition(cursor, "either"));
                let screen = screen_of(STATE_REGION_WITH_CURSOR_AWAY);
                let with_cursor = detector.observe_member_rules(&screen).unwrap();
                assert_ne!(
                    with_cursor.rule_id, EMPTY_RULE,
                    "{cursor}: a cursor outside the condition keeps the region unqualified"
                );
                for (name, screen) in [
                    ("no cursor or screen mode", cursor_free(screen.clone())),
                    ("no cursor", without(screen.clone(), false, true)),
                ] {
                    let observation = detector.observe_member_rules(&screen).unwrap();
                    assert_eq!(
                        observation.kind,
                        ObservationKind::ComposerEmpty,
                        "{cursor}: {name}"
                    );
                    assert_eq!(observation.rule_id, EMPTY_RULE, "{cursor}: {name}");
                }
            }
        }

        #[test]
        fn a_capture_without_a_cursor_or_screen_mode_ignores_the_screen_selector() {
            let primary = screen_of(b"\x1b[2J\x1b[10;1HSynthetic state\r\nState end");
            let alternate = screen_of(b"\x1b[?1049h\x1b[2J\x1b[10;1HSynthetic state\r\nState end");
            for (selector, screen) in [("primary", alternate), ("alternate", primary)] {
                let detector = detector(&composer_definition("any", selector));
                assert_ne!(
                    detector.observe_member_rules(&screen).unwrap().rule_id,
                    EMPTY_RULE,
                    "{selector}: a known screen mode keeps the selector"
                );
                for (name, screen) in [
                    ("no cursor or screen mode", cursor_free(screen.clone())),
                    ("no screen mode", without(screen.clone(), true, false)),
                    ("no cursor", without(screen.clone(), false, true)),
                ] {
                    assert_eq!(
                        detector.observe_member_rules(&screen).unwrap().rule_id,
                        EMPTY_RULE,
                        "{selector}: {name}"
                    );
                }
            }
        }

        fn prompt_row_definition(cursor: &str) -> Value {
            let mut value = composer_definition(cursor, "either");
            let rule = &mut value["codex"]["profile"]["rules"][0];
            rule["region"]["start_pattern"] = json!("^> ");
            rule["region"]["end_pattern"] = json!("^> ");
            rule["region"]["max_rows"] = json!(1);
            rule["matchers"] =
                json!([{"id":"idle","scope":"line","pattern":"^> Idle placeholder$"}]);
            value
        }

        fn prompt_rows(history: &str) -> ScreenSnapshot {
            screen_of(
                format!("\x1b[2J\x1b[4;1H> {history}\x1b[21;1H> Idle placeholder\x1b[1;1H")
                    .as_bytes(),
            )
        }

        #[test]
        fn without_a_cursor_a_composer_rule_takes_its_bottom_most_candidate_satisfying_its_matchers()
         {
            let detector = detector(&prompt_row_definition("at_end"));
            for history in ["history entry", "Idle placeholder"] {
                let observation = detector
                    .observe_member_rules(&cursor_free(prompt_rows(history)))
                    .unwrap();
                assert_eq!(
                    observation.kind,
                    ObservationKind::ComposerEmpty,
                    "{history}"
                );
                assert_eq!(observation.rule_id, EMPTY_RULE, "{history}");
                assert_eq!(
                    observation.matched_region.map(|region| region.top),
                    Some(20),
                    "{history}: the bottom-most satisfying candidate is the region"
                );
            }
        }

        fn two_permission_forms() -> ScreenSnapshot {
            let form = "Synthetic permission request\r\nOperation: rm -rf build\r\n> Allow once\r\n  Deny once\r\nRequest form: synthetic-only\r\nSelection: ";
            screen_of(format!("\x1b[2J\x1b[3;1H{form}\x1b[15;1H{form}").as_bytes())
        }

        #[test]
        fn without_a_cursor_an_interaction_rule_keeps_its_uniqueness_check() {
            let detector = detector(&definitions());
            let one = detector
                .observe(&cursor_free(screen_of(&inspection_fixture_form(
                    "rm -rf build",
                    "synthetic-only",
                ))))
                .unwrap();
            assert_eq!(one.rule_id, RULE, "one cursor-free form is detected");
            let two = detector
                .observe(&cursor_free(two_permission_forms()))
                .unwrap();
            assert_ne!(two.rule_id, RULE, "two satisfying forms stay ambiguous");
        }

        #[test]
        fn without_a_cursor_only_the_lowest_ending_composer_match_competes() {
            let detector = detector(&composer_definition("at_end", "either"));
            let screen = cursor_free(screen_of(
                b"\x1b[2J\x1b[5;1HSynthetic state\r\nState end\x1b[20;1HSynthetic input: draft\r\nState end",
            ));
            let observation = detector.observe_member_rules(&screen).unwrap();
            assert_ne!(
                observation.kind,
                ObservationKind::ComposerEmpty,
                "an empty-shaped box above a drafted composer never classifies empty"
            );
            assert_eq!(
                observation.rule_id,
                crate::coding_agent::catalog::test_support::SYNTHETIC_TEXT_RULE
            );
        }

        fn director_detector(backend: CodingAgent) -> (Detector, Vec<String>) {
            let rules = ProfileCatalog::bundled()
                .director_profile(backend)
                .expect("a Director backend declares Director delivery")
                .rule_ids()
                .to_vec();
            (
                Detector::new(ProfileCatalog::bundled(), backend, None),
                rules,
            )
        }

        /// The ids of `backend`'s bundled cursor-free herdr screens: those with no composer
        /// record, and those holding a typed prompt literal.
        fn herdr_director_screens(backend: CodingAgent) -> (Vec<String>, Vec<String>) {
            let files = crate::coding_agent::catalog::test_support::bundled_files();
            let screens = files[backend.name()]["screens"].as_object().unwrap();
            let cursor_free = screens
                .iter()
                .filter(|(_, screen)| screen["multiplexer"] == "herdr");
            let (mut idle, mut drafted) = (Vec::new(), Vec::new());
            for (id, screen) in cursor_free {
                let records =
                    crate::coding_agent::catalog::test_support::pre_submit_records(screen).unwrap();
                if screen.get("composer_evidence").is_none() {
                    idle.push(id.clone());
                } else if records
                    .iter()
                    .any(|record| record.operation == ComposerOperation::Prompt)
                {
                    drafted.push(id.clone());
                }
            }
            (idle, drafted)
        }

        #[test]
        fn every_director_screen_an_empty_composer_rule_cites_classifies_empty_through_director_rules()
         {
            let files = crate::coding_agent::catalog::test_support::bundled_files();
            let mut misclassified = Vec::new();
            for &backend in CodingAgent::all() {
                if ProfileCatalog::bundled()
                    .director_profile(backend)
                    .is_none()
                {
                    continue;
                }
                let (detector, rules) = director_detector(backend);
                let profile = &files[backend.name()]["profile"];
                for rule in profile["rules"].as_array().unwrap() {
                    let id = rule["id"].as_str().unwrap();
                    if rule["observation"] != "composer_empty" || !rules.iter().any(|r| r == id) {
                        continue;
                    }
                    for fixture in rule["fixture_ids"].as_array().into_iter().flatten() {
                        let fixture = fixture.as_str().unwrap();
                        let screen = replay_as_captured(fixture, |_| {}, None);
                        let observation = detector.observe_director(&screen, &rules).unwrap();
                        if observation.kind != ObservationKind::ComposerEmpty {
                            misclassified.push(format!(
                                "{fixture} (cited by {id}): {:?} {} {:?}",
                                observation.kind, observation.rule_id, observation.matched_region
                            ));
                        }
                    }
                }
            }
            assert!(
                misclassified.is_empty(),
                "an empty Director composer classifies empty: {misclassified:#?}"
            );
        }

        #[test]
        fn a_drafted_director_composer_below_an_empty_shaped_box_classifies_not_empty() {
            for &backend in CodingAgent::all() {
                if ProfileCatalog::bundled()
                    .director_profile(backend)
                    .is_none()
                {
                    continue;
                }
                let (detector, rules) = director_detector(backend);
                let (idle, drafted) = herdr_director_screens(backend);
                let mut empty_boxes = std::collections::BTreeMap::<String, Vec<String>>::new();
                for id in &idle {
                    let screen = replay_as_captured(id, |_| {}, None);
                    let observation = detector.observe_director(&screen, &rules).unwrap();
                    if observation.kind != ObservationKind::ComposerEmpty {
                        continue;
                    }
                    let Some(rule) = detector.selected_composer_text_rule(&screen).unwrap() else {
                        continue;
                    };
                    let region = observation.matched_region.expect("an empty region");
                    empty_boxes.entry(rule).or_insert_with(|| {
                        fixture_lines(id)[usize::from(region.top)..usize::from(region.bottom)]
                            .to_vec()
                    });
                }
                assert!(
                    !drafted.is_empty(),
                    "{backend:?}: a drafted Director screen"
                );
                const NO_BOX_OF_ITS_RULE: &str =
                    "no idle screen of its composer.text rule classifies empty";
                const BOX_OVERWRITES_THE_DRAFT: &str = "the screen is too short for the box, or an overlaid row shows the drafted literal";
                let files = crate::coding_agent::catalog::test_support::bundled_files();
                let mut skipped = Vec::new();
                let mut paired = Vec::new();
                for id in drafted {
                    let alone = replay_as_captured(&id, |_| {}, None);
                    assert_ne!(
                        detector.observe_director(&alone, &rules).unwrap().kind,
                        ObservationKind::ComposerEmpty,
                        "{id}: the drafted composer is not empty"
                    );
                    let Some(empty_box) = detector
                        .selected_composer_text_rule(&alone)
                        .unwrap()
                        .and_then(|rule| empty_boxes.get(&rule))
                    else {
                        skipped.push((id, NO_BOX_OF_ITS_RULE));
                        continue;
                    };
                    let records = crate::coding_agent::catalog::test_support::pre_submit_records(
                        &files[backend.name()]["screens"][&id],
                    )
                    .unwrap();
                    let literal = &records
                        .iter()
                        .find(|record| record.operation == ComposerOperation::Prompt)
                        .unwrap_or_else(|| panic!("{id}: a drafted prompt literal"))
                        .literal;
                    let head = literal.trim_start().chars().take(8).collect::<String>();
                    let lines = fixture_lines(&id);
                    let overlaid = lines.get(1..=empty_box.len());
                    if overlaid.is_some_and(|rows| !rows.iter().any(|row| row.contains(&head))) {
                        paired.push((id, empty_box.clone()));
                    } else {
                        skipped.push((id, BOX_OVERWRITES_THE_DRAFT));
                    }
                }
                assert!(
                    !paired.is_empty(),
                    "{backend:?}: a drafted Director screen paired with an empty box of its rule; skipped: {skipped:?}"
                );
                for (id, empty_box) in paired {
                    let boxed = replay_as_captured(
                        &id,
                        |lines| {
                            for (row, line) in empty_box.iter().enumerate() {
                                lines[row + 1] = line.clone();
                            }
                        },
                        None,
                    );
                    assert!(
                        boxed.cursor.is_none(),
                        "{id}: a herdr screen replays cursor-free"
                    );
                    assert_ne!(
                        detector.observe_director(&boxed, &rules).unwrap().kind,
                        ObservationKind::ComposerEmpty,
                        "{id}: an empty-shaped box {empty_box:?} above the drafted composer"
                    );
                }
            }
        }

        #[test]
        fn a_capture_with_a_cursor_keeps_uniqueness_before_the_matchers() {
            let detector = detector(&prompt_row_definition("any"));
            assert_ne!(
                detector
                    .observe(&prompt_rows("history entry"))
                    .unwrap()
                    .rule_id,
                EMPTY_RULE,
                "two qualifying candidates match nothing when the cursor is known"
            );
        }

        struct BundledComposer {
            backend: CodingAgent,
            idle: &'static str,
            draft: &'static str,
        }

        const BUNDLED_COMPOSERS: &[BundledComposer] = &[
            BundledComposer {
                backend: CodingAgent::Claude,
                idle: "claude-2.1.337-composer-259-herdr-director-warm-119",
                draft: "claude-2.1.337-composer-259-herdr-director-first-blank-home-119",
            },
            BundledComposer {
                backend: CodingAgent::Codex,
                idle: "codex-0.177.3-composer-259-herdr-director-clear-119",
                draft: "codex-0.177.3-composer-259-herdr-director-draft-119",
            },
            BundledComposer {
                backend: CodingAgent::Opencode,
                idle: "opencode-2.4.5-composer-259-herdr-director-warm-119",
                draft: "opencode-2.4.5-composer-259-herdr-director-newline-119",
            },
        ];

        fn bundled_cursor_free(fixture: &str) -> ScreenSnapshot {
            cursor_free(replay_as_captured(fixture, |_| {}, None))
        }

        #[test]
        fn bundled_idle_composers_stay_empty_and_drafts_stay_not_empty_without_a_cursor() {
            for case in BUNDLED_COMPOSERS {
                let detector = Detector::new(ProfileCatalog::bundled(), case.backend, None);
                let idle = detector.observe(&bundled_cursor_free(case.idle)).unwrap();
                assert_eq!(
                    idle.kind,
                    ObservationKind::ComposerEmpty,
                    "{}: idle composer",
                    case.idle
                );
                let drafted = detector.observe(&bundled_cursor_free(case.draft)).unwrap();
                assert_eq!(
                    drafted.kind,
                    ObservationKind::ComposerText,
                    "{}: measured draft",
                    case.draft
                );
            }
        }

        #[test]
        fn an_observation_without_a_native_version_records_a_null_version() {
            for case in BUNDLED_COMPOSERS {
                let observation = Detector::new(ProfileCatalog::bundled(), case.backend, None)
                    .observe(&bundled_cursor_free(case.idle))
                    .unwrap();
                assert_eq!(
                    observation.raw_evidence["native_version"],
                    Value::Null,
                    "{}",
                    case.idle
                );
            }
        }
    }

    mod composer_geometry {
        use crate::coding_agent::detector::tests::*;
        use crate::coding_agent::geometry::Headroom;

        const BOX_EMPTY: &str = "geometry-box-empty";
        const BOX_TEXT: &str = "geometry-box-text";

        fn box_rule(id: &str, observation: &str, matcher: &str) -> Value {
            json!({
                "id":id,"priority":if observation == "composer_text" { 40 } else { 50 },
                "observation":observation,
                "region":{"screen":"either","start_pattern":"^> ","end_pattern":"^-- footer$","max_rows":6,"cursor":"any"},
                "matchers":[{"id":"prompt","scope":"line","pattern":matcher}],
                "extract":{"operation":null,"choices":[]},
                "verified_noninteraction":true
            })
        }

        /// A `> ` composer above a `-- footer` row whose two rules both read composer text: the
        /// empty rule fits with a 12-cell margin and the text rule's `text_geometry` narrows it
        /// to 2 cells.
        fn box_definition(text_matcher: &str) -> Value {
            let mut value = definition(Some("0d"), Some("0d"));
            let mut text = box_rule(BOX_TEXT, "composer_text", text_matcher);
            text["text_geometry"] = json!({"margin_columns":2});
            value["codex"]["profile"]["rules"] =
                json!([box_rule(BOX_EMPTY, "composer_empty", "^> *$"), text]);
            let composer = &mut value["codex"]["profile"]["capabilities"]["composer"];
            composer["rule_ids"] = json!([BOX_EMPTY, BOX_TEXT]);
            composer["text"] = json!({
                "rule_ids":[BOX_EMPTY, BOX_TEXT],"first_prefix":"^> ","continuation_prefix":"^  ",
                "wrap":"char","placeholders":[]
            });
            composer["geometry"] = json!({
                "margin_columns":12,"first_row_margin_columns":0,
                "text_window":{"fraction":0,"offset":0,"min":3},
                "reserved_rows":{"steps":[[3,2]]},
                "transient_rows":1,"wrap_slack_rows":0,"carried_space":false,"fit_wrap":"char","collapsed_paste":null,
                "min_rows":4,"min_columns":20
            });
            value
        }

        fn catalog(text_matcher: &str) -> ProfileCatalog {
            crate::coding_agent::catalog::test_support::load(&box_definition(text_matcher))
                .unwrap_or_else(|error| panic!("{}", error.message()))
        }

        /// A `rows` x `cols` screen holding the composer row `composer` above the footer row.
        fn box_screen(rows: u16, cols: u16, composer: &str) -> ScreenSnapshot {
            let mut state = TerminalState::new(TerminalSize { rows, cols }).unwrap();
            state
                .feed(
                    format!(
                        "\x1b[2J\x1b[{};1H{composer}\x1b[{};1H-- footer",
                        rows - 1,
                        rows
                    )
                    .as_bytes(),
                )
                .unwrap();
            state.snapshot()
        }

        struct SizeCase {
            rows: u16,
            cols: u16,
            visible: usize,
            empty_columns: Option<usize>,
            text_columns: Option<usize>,
        }

        const SIZE_CASES: &[SizeCase] = &[
            SizeCase {
                rows: 9,
                cols: 80,
                visible: 3,
                empty_columns: Some(68),
                text_columns: Some(78),
            },
            SizeCase {
                rows: 9,
                cols: 120,
                visible: 3,
                empty_columns: Some(108),
                text_columns: Some(118),
            },
            SizeCase {
                rows: 12,
                cols: 80,
                visible: 3,
                empty_columns: Some(68),
                text_columns: Some(78),
            },
            SizeCase {
                rows: 12,
                cols: 120,
                visible: 3,
                empty_columns: Some(108),
                text_columns: Some(118),
            },
            SizeCase {
                rows: 4,
                cols: 20,
                visible: 2,
                empty_columns: Some(8),
                text_columns: Some(18),
            },
            SizeCase {
                rows: 5,
                cols: 40,
                visible: 3,
                empty_columns: Some(28),
                text_columns: Some(38),
            },
            SizeCase {
                rows: 2,
                cols: 10,
                visible: 0,
                empty_columns: None,
                text_columns: Some(8),
            },
        ];

        #[test]
        fn the_selected_rule_supplies_the_live_size_and_its_effective_geometry() {
            let catalog = catalog("^> [^ ]");
            let detector = Detector::new(&catalog, CodingAgent::Codex, Some(VERSION));
            for case in SIZE_CASES {
                let size = format!("{}x{}", case.rows, case.cols);
                for (state, composer, rule, columns) in [
                    ("empty", "> ", BOX_EMPTY, case.empty_columns),
                    ("typed", "> abc", BOX_TEXT, case.text_columns),
                ] {
                    let label = format!("{state} {size}");
                    let live = detector
                        .composer_geometry(&box_screen(case.rows, case.cols, composer))
                        .unwrap()
                        .unwrap_or_else(|| panic!("{label}: one composer.text rule matches"));
                    assert_eq!((live.rows, live.cols), (case.rows, case.cols), "{label}");
                    assert_eq!(
                        Some(&live.geometry),
                        catalog.composer_geometry(CodingAgent::Codex, rule).as_ref(),
                        "{label}: the {rule} geometry"
                    );
                    assert_eq!(
                        live.geometry.text_columns(live.cols),
                        columns,
                        "{label}: text columns"
                    );
                    assert_eq!(
                        live.geometry
                            .fit_rows("abc", live.cols, LiteralFraming::Plain),
                        columns.map(|_| 1),
                        "{label}: a one-row literal"
                    );
                }
                let live = detector
                    .composer_geometry(&box_screen(case.rows, case.cols, "> "))
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    live.geometry.visible_text_rows(live.rows, Headroom::Zero),
                    case.visible,
                    "{size}: visible text rows"
                );
            }
        }

        #[test]
        fn no_geometry_is_selected_when_no_rule_or_several_rules_match() {
            let unmatched = Detector::new(&catalog("^> [^ ]"), CodingAgent::Codex, Some(VERSION));
            assert!(
                unmatched
                    .composer_geometry(&box_screen(12, 80, "plain output"))
                    .unwrap()
                    .is_none(),
                "no composer.text rule matches"
            );
            let ambiguous = Detector::new(&catalog("^>"), CodingAgent::Codex, Some(VERSION));
            assert!(
                ambiguous
                    .composer_geometry(&box_screen(12, 80, "> "))
                    .unwrap()
                    .is_none(),
                "both composer.text rules match"
            );
        }

        #[test]
        fn a_profile_without_composer_text_offers_no_geometry() {
            let detector = Detector::new(&synthetic_catalog(), CodingAgent::Codex, Some(VERSION));
            assert!(
                detector
                    .composer_geometry(&box_screen(12, 80, "> "))
                    .unwrap()
                    .is_none()
            );
        }
    }
}
