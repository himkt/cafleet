use super::CodingAgent;
#[cfg(test)]
use super::detector::typed_row;
use super::detector::{
    ComposerLayout, DirectorEditor, DirectorRows, NativeEditor, ObservationKind, ScreenRegion,
    prompt_mode,
};
use super::geometry::{ComposerGeometry, ReservedRows, TextWindow};
use super::native_match::{
    Bounds, FocusStyle, NativeMatch, ScreenLines, displayed_operation, native_pattern,
    region_capture,
};
use super::native_plan::{bytes, decision_answers, submission};
use super::terminal::{
    AnswerPlan, ComposerMode, ComposerOperation, ComposerPlan, ComposerTextSpec, CursorRule,
    DirectorComposerLocator, DirectorPty, LiteralFraming, ScreenSelector, SuggestionStyle,
    TextWrap,
};
use crate::broker::runtime::InteractionClass;
use crate::error::Result;
use crate::runtime::ScreenSnapshot;
use cafleet_terminal::screen::{Cell, Color};
use regex::Regex;
use std::sync::LazyLock;

const CODEX_MODAL_TAIL_ROWS: u16 = 24;

pub(super) fn codex_visible_rows_cap(rows: u16) -> u16 {
    // The native cap includes the textarea's two insets.
    let composer_rows = ((u32::from(rows) * 2 / 3) as u16).max(8).min(rows);
    composer_rows.saturating_sub(2)
}

impl DirectorRows<'_> {
    pub(super) fn codex_menu(&self, check_partial_approval: bool) -> bool {
        let rows = self.range();
        let bottom_controls = rows.end.saturating_sub(CODEX_MODAL_TAIL_ROWS);
        let first = self.screen.cursor.map_or(rows.start, |(cursor, _)| {
            bottom_controls.min(cursor.saturating_sub(CODEX_MODAL_TAIL_ROWS - 1))
        });
        let mut controls = rows.start.max(first)..rows.end;
        (check_partial_approval && self.codex_partial_approval(controls.clone()))
            || controls.any(|row| {
                let text = self.at(row).trim_start();
                ((text == "Select Model and Effort" || text.starts_with("Select Reasoning Effort"))
                    && self.cell_at_text(row, "Select").is_some_and(Cell::bold))
                    || (text.starts_with("enter select · esc back")
                        && self.cell_at_text(row, "enter").is_some_and(Cell::bold))
            })
    }

    pub(super) fn scroll_gutter(&self, row: u16) -> bool {
        self.scroll_arrow(row).is_some()
    }

    pub(super) fn scroll_arrow(&self, row: u16) -> Option<&str> {
        self.screen
            .painted_cols
            .checked_sub(1)
            .and_then(|col| self.screen.view().cell(row, col))
            .filter(|cell| cell.dim() && matches!(cell.contents(), "↑" | "↓"))
            .map(Cell::contents)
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

    pub(super) fn codex_queue_hint(&self, row: u16) -> Option<bool> {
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

    fn codex_wrapped_status_title(&self, row: u16, horizontal_chat: bool) -> bool {
        const SEPARATOR: &str = " · ";
        let next = row + 1;
        if !self.range().contains(&next) {
            return false;
        }
        let anchored = self.codex_footer_anchor(next) == Some(true);
        let blank_at_bottom =
            horizontal_chat && next + 1 == self.screen.rows && self.at(next).is_empty();
        let shell_label =
            next + 1 == self.screen.rows && self.at(next).trim_start_matches(' ') == "Shell mode";
        if !(anchored || blank_at_bottom || shell_label) {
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

    fn codex_footer(
        &self,
        first: u16,
        shell_prompt: Option<Cell<'_>>,
        horizontal_chat: bool,
    ) -> bool {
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
                || !(self.codex_status_continuation(row)
                    || self.codex_wrapped_status_title(row, horizontal_chat))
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

    pub(super) fn codex_prompt(&self, row: u16) -> bool {
        let prompt = self.cell(row, 0);
        matches!(prompt.contents(), "›" | "!")
            && prompt.bold()
            && !prompt.dim()
            && !prompt.inverse()
            && self.cell(row, 1).contents().trim().is_empty()
    }

    pub(super) fn codex_editors(
        &self,
        selector: ScreenSelector,
        max_rows: u16,
        styles: &[SuggestionStyle],
    ) -> Vec<DirectorEditor> {
        if matches!(
            (selector, self.screen.alternate_screen),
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
            .filter(|&row| self.at(row).is_empty() && self.codex_footer(row + 1, None, false))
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
                            || bottom - top > max_rows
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
                    .min(top.saturating_add(max_rows).saturating_add(1)))
                .find(|&row| !self.edit_continuation(row))
            else {
                continue;
            };
            let mode = prompt_mode(self.cell(top, 0));
            let shell = (mode == ComposerMode::Shell).then(|| self.cell(top, 0));
            let horizontal_chat = prompt && mode == ComposerMode::Chat;
            if self.codex_rule_color(bottom) == Some(opening)
                && self.codex_footer(bottom + 1, shell, horizontal_chat)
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

    pub(super) fn codex_partial_approval(&self, mut rows: std::ops::Range<u16>) -> bool {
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
}

const BACKEND: CodingAgent = CodingAgent::Codex;

const TEXT_RULE: &str = "codex-composer-text";
const SUGGESTION_STYLE: SuggestionStyle = SuggestionStyle::Faint;

pub(super) fn composer_geometry() -> ComposerGeometry {
    ComposerGeometry {
        margin_columns: 3,
        first_row_margin_columns: 0,
        text_window: TextWindow::Steps {
            steps: std::borrow::Cow::Borrowed(&[
                (5, 3),
                (6, 4),
                (7, 5),
                (8, 6),
                (14, 7),
                (15, 8),
                (18, 10),
            ]),
            uncapped_from: Some(21),
        },
        reserved_rows: ReservedRows::Fixed(2),
        transient_rows: 2,
        wrap_slack_rows: 0,
        carried_space: false,
        fit_wrap: TextWrap::Word,
        collapsed_paste: None,
        min_rows: 5,
        min_columns: 40,
    }
}

fn prompt() -> &'static Regex {
    native_pattern!(r"^› ")
}
fn draft_start() -> &'static Regex {
    native_pattern!(r"^[›!] ")
}
fn draft_end() -> &'static Regex {
    native_pattern!(r"^ *$")
}

pub(super) fn editor() -> &'static NativeEditor {
    static EDITOR: LazyLock<NativeEditor> = LazyLock::new(|| NativeEditor {
        locator: DirectorComposerLocator::CodexEditor,
        text_rule: TEXT_RULE,
        bounds: Bounds {
            screen: ScreenSelector::Alternate,
            start: draft_start(),
            end: draft_end(),
            max_rows: 40,
            cursor: CursorRule::Inside,
        },
        chat_footer: None,
        suggestion: SUGGESTION_STYLE,
        spec: ComposerTextSpec::native(
            TEXT_RULE,
            native_pattern!(r"^[›!] "),
            native_pattern!(r"^  "),
            false,
            Some(native_pattern!(
                r"\[Pasted Content (?P<count>[0-9]+) chars\]"
            )),
        ),
        scroll_marker: Some(native_pattern!(r" *[↑↓]$")),
        geometry: composer_geometry(),
    });
    &EDITOR
}

pub(super) fn empty_matches(screen: &ScreenSnapshot) -> Result<Vec<NativeMatch>> {
    let lines = ScreenLines::new(screen, None)?;
    let idle = lines.composer(
        Bounds {
            screen: ScreenSelector::Alternate,
            start: prompt(),
            end: prompt(),
            max_rows: 1,
            cursor: CursorRule::AtEnd,
        },
        None,
        false,
        |region| {
            region.line(native_pattern!(r"^›  *$"))?;
            let mut found = NativeMatch::new(
                "codex-idle-composer",
                50,
                ObservationKind::ComposerEmpty,
                region,
            );
            found.composer_bottom = Some(found.region.bottom);
            Some(found)
        },
    );
    let suggestion = lines.composer(
        Bounds {
            screen: ScreenSelector::Alternate,
            start: prompt(),
            end: prompt(),
            max_rows: 1,
            cursor: CursorRule::AfterPrompt,
        },
        Some(SUGGESTION_STYLE),
        false,
        |region| {
            region.line(prompt())?;
            let mut found = NativeMatch::new(
                "codex-suggestion-composer",
                50,
                ObservationKind::ComposerEmpty,
                region,
            );
            found.composer_bottom = Some(found.region.bottom);
            Some(found)
        },
    );
    Ok(idle.into_iter().chain(suggestion).collect())
}

#[cfg(test)]
pub(super) fn draft_match(screen: &ScreenSnapshot) -> Result<Option<NativeMatch>> {
    let lines = ScreenLines::new(screen, None)?;
    let mut matched = lines.composer(
        Bounds {
            screen: ScreenSelector::Alternate,
            start: draft_start(),
            end: draft_end(),
            max_rows: 40,
            cursor: CursorRule::Inside,
        },
        None,
        true,
        |region| {
            region.line(draft_start())?;
            Some(NativeMatch::new(
                TEXT_RULE,
                40,
                ObservationKind::ComposerText,
                region,
            ))
        },
    );
    if let Some(found) = &mut matched {
        let last = typed_row(screen, found.region.bottom - 1, &[])?;
        found.composer_bottom = Some(found.region.bottom - u16::from(draft_end().is_match(&last)));
    }
    Ok(matched)
}

pub(super) fn composer_plan(operation: ComposerOperation) -> ComposerPlan {
    submission(
        operation,
        LiteralFraming::BracketedPaste,
        bytes(match operation {
            ComposerOperation::Prompt => 1024,
            ComposerOperation::Exec => 1000,
        }),
    )
}

pub(super) fn interactions(screen: &ScreenSnapshot) -> Result<Vec<NativeMatch>> {
    let lines = ScreenLines::new(screen, None)?;
    let mut matches = Vec::new();
    matches.extend(exec_approval(&lines));
    Ok(matches)
}

fn exec_approval(lines: &ScreenLines<'_>) -> Option<NativeMatch> {
    let start = native_pattern!(
        r"^  Would you like to run the following command\?[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    let end = native_pattern!(
        r"^  Press enter to confirm or esc to cancel[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    lines.form(Bounds { screen: ScreenSelector::Alternate, start, end, max_rows: 24, cursor: CursorRule::Inside }, |region| {
        region.line(start)?;
        region.line(native_pattern!(r"^  Environment: [^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]+[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?;
        region.line(native_pattern!(r"^  Reason: [^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]"))?;
        region.line(native_pattern!(r"^  \$ "))?;
        let text = region.text();
        let request = region_capture(native_pattern!(concat!(
            r"(?m)^  Reason: \S[^\n]*\n(?:[^\n]*\n)*?",
            r"^  \$ (?P<operation>\S[^\n]*(?:\n {2}[\s&&[^\n]]*\S[^\n]*)*)\n",
            r"(?:[\s&&[^\n]]*\n){2}",
            r"^[› ] 1\. Yes, proceed \(y\)[\s&&[^\n]]*$",
        )), &text)?;
        let operation = request.name("operation")
            .expect("Codex exec approval captures its operation")
            .as_str();
        let operation = displayed_operation(operation, Some("  "), true, None)?;
        let focus = region.line(native_pattern!(r"^› [1-9]\. "))?.focus(FocusStyle::Independent);
        let allow = region.line(native_pattern!(r"^[› ] 1\. (?P<label>Yes, proceed) \(y\)[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?.choice("allow-once")?;
        let deny = region.line(native_pattern!(r"^[› ] 3\. (?P<label>No, and tell Codex what to do differently) \(esc\)[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?.choice("deny-once")?;
        let mut found = NativeMatch::new("codex-exec-approval", 100, ObservationKind::Interaction(InteractionClass::PermissionRequest), region);
        found.operation = Some(operation);
        found.choices = vec![allow, deny];
        found.focus = Some(focus);
        Some(found)
    })
}

pub(super) fn director_pty() -> &'static DirectorPty {
    static PTY: LazyLock<DirectorPty> = LazyLock::new(|| {
        DirectorPty::native(
            DirectorComposerLocator::CodexEditor,
            semver::Version::new(0, 177, 3),
            "codex-idle-composer",
            "codex-suggestion-composer",
            "codex-composer-text",
            LiteralFraming::BracketedPaste,
            None,
        )
    });
    &PTY
}

const ANSWER_REQUESTS: &[&str] = &["codex-exec-approval"];

pub(super) fn answer_plans(request: &str) -> Vec<AnswerPlan> {
    if !ANSWER_REQUESTS.contains(&request) {
        return Vec::new();
    }
    plans_for_request(request)
}

#[cfg(test)]
pub(super) fn all_answer_plans() -> impl Iterator<Item = AnswerPlan> {
    ANSWER_REQUESTS
        .iter()
        .flat_map(|request| plans_for_request(request))
}

fn plans_for_request(request: &str) -> Vec<AnswerPlan> {
    match request {
        "codex-exec-approval" => decision_answers(
            BACKEND,
            request,
            ("codex-exec-allow-y", &[(b'y', None)]),
            ("codex-exec-deny-digit", &[(b'3', None)]),
        )
        .into(),
        _ => unreachable!("the request has native answer plans"),
    }
}
