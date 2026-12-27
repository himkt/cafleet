use super::CodingAgent;
#[cfg(test)]
use super::detector::typed_row;
use super::detector::{
    ComposerLayout, ComposerSource, DirectorEditor, DirectorRows, NativeEditor, ObservationKind,
    ScreenRegion, prompt_mode,
};
use super::geometry::{ComposerGeometry, ReservedRows, TextWindow};
use super::native_match::{
    Bounds, FocusStyle, NativeMatch, Region, ScreenLines, displayed_operation, native_pattern,
    region_capture,
};
use super::native_plan::{answer, decision_answers, scalars, submission};
use super::terminal::{
    AnswerKey, AnswerPlan, ChoiceScope, ComposerOperation, ComposerPlan, ComposerTextSpec,
    CursorRule, DirectorComposerLocator, DirectorPty, LiteralFraming, ScreenSelector, StageGate,
    SuggestionStyle, TextWrap,
};
use crate::broker::runtime::InteractionClass;
use crate::error::Result;
use crate::runtime::ScreenSnapshot;
use cafleet_terminal::screen::Color;
use regex::Regex;
use std::sync::LazyLock;

impl DirectorRows<'_> {
    pub(super) fn claude_menu(&self) -> bool {
        self.range().any(|row| {
            self.at(row).starts_with("  ←/→ to adjust · ")
                && self.at(row).ends_with("Enter to save · Esc to cancel")
        })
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

    pub(super) fn claude_editors(&self, max_rows: u16) -> Vec<DirectorEditor> {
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

    pub(super) fn claude_reserved_rows_for(
        &self,
        editable: ScreenRegion,
        source: ComposerSource<'_>,
    ) -> u16 {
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

    pub(super) fn claude_competing_prompt(&self, edit: ScreenRegion, clipped: bool) -> bool {
        let opening = edit.top - u16::from(clipped);
        self.range().any(|row| {
            !(opening..edit.bottom).contains(&row)
                && (self.claude_prompt(row) || self.claude_border(row, true))
        })
    }
}

const BACKEND: CodingAgent = CodingAgent::Claude;

const TEXT_RULE: &str = "claude-composer-text";
const SUGGESTION_STYLE: SuggestionStyle = SuggestionStyle::Faint;

pub(super) fn composer_geometry() -> ComposerGeometry {
    ComposerGeometry {
        margin_columns: 4,
        first_row_margin_columns: 0,
        text_window: TextWindow::Fraction {
            fraction: 0.5,
            offset: 5,
            min: 3,
        },
        reserved_rows: ReservedRows::Steps(std::borrow::Cow::Borrowed(&[(9, 8), (12, 4)])),
        transient_rows: 4,
        wrap_slack_rows: 0,
        carried_space: false,
        fit_wrap: TextWrap::Word,
        collapsed_paste: None,
        min_rows: 9,
        min_columns: 80,
    }
}

fn prompt() -> &'static Regex {
    native_pattern!(r"^❯\x{a0}")
}
fn draft_start() -> &'static Regex {
    native_pattern!(r"^(?:[❯!]\x{a0}|─+ ↑ [0-9]+ more ─)")
}
fn draft_end() -> &'static Regex {
    native_pattern!(r"^─+$")
}

pub(super) fn editor() -> &'static NativeEditor {
    static EDITOR: LazyLock<NativeEditor> = LazyLock::new(|| NativeEditor {
        locator: DirectorComposerLocator::ClaudeFrame,
        empty: super::detector::EmptyComposer {
            idle_rule: "claude-idle-composer",
            suggestion_rule: "claude-suggestion-composer",
            prompt: prompt(),
            idle: native_pattern!(r"^❯\x{a0} *$"),
            idle_cursor: CursorRule::AtEnd,
        },
        text_rule: TEXT_RULE,
        bounds: Bounds {
            screen: ScreenSelector::Either,
            start: draft_start(),
            end: draft_end(),
            max_rows: 60,
            cursor: CursorRule::Inside,
        },
        chat_footer: None,
        suggestion: SUGGESTION_STYLE,
        spec: ComposerTextSpec::native(
            TEXT_RULE,
            native_pattern!(r"^[❯!]\x{a0}"),
            native_pattern!(r"^  "),
            false,
            None,
        ),
        scroll_marker: Some(native_pattern!(r"^─+ ↑ [0-9]+ more ─.*$")),
        geometry: composer_geometry(),
    });
    &EDITOR
}

#[cfg(test)]
pub(super) fn draft_match(screen: &ScreenSnapshot) -> Result<Option<NativeMatch>> {
    let lines = ScreenLines::new(screen, None)?;
    let mut matched = lines.composer(
        Bounds {
            screen: ScreenSelector::Either,
            start: draft_start(),
            end: draft_end(),
            max_rows: 60,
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
    submission(operation, LiteralFraming::Plain, scalars(456))
}

pub(super) fn interactions(screen: &ScreenSnapshot) -> Result<Vec<NativeMatch>> {
    let lines = ScreenLines::new(screen, Some('│'))?;
    let mut matches = Vec::new();
    matches.extend(auto_check_notice(&lines));
    matches.extend(auto_check_permission(&lines));
    matches.extend(tabbed_question(&lines));
    matches.extend(
        NumberedForm::ORDER
            .into_iter()
            .filter_map(|form| form.observe(&lines)),
    );
    matches.extend(auto_startup(&lines));
    matches.extend(auto_env_setup_wizard(&lines));
    matches.extend(auto_default_nudge(&lines));
    matches.extend(question_pending_notice(&lines));
    matches.extend(ask_user_question(&lines));
    matches.extend(ask_user_question_review(&lines));
    Ok(matches)
}

macro_rules! permission_footer_text {
    () => {
        r" (?:Esc to cancel · Tab to amend|tab to amend · (?:ctrl\+x r to report unwanted prompt · )?esc to cancel)"
    };
}

fn permission_footer() -> &'static Regex {
    native_pattern!(concat!(r"^", permission_footer_text!(), r"\s*$"))
}

fn auto_check_notice(lines: &ScreenLines<'_>) -> Option<NativeMatch> {
    let start = native_pattern!(r"^  Auto mode can't check actions in this session\s*$");
    let end = native_pattern!(
        r"^  enter to stay in auto mode · shift\+tab to leave for accept edits mode and stop · esc to cancel\s*$"
    );
    lines.form(
        Bounds {
            screen: ScreenSelector::Either,
            start,
            end,
            max_rows: 24,
            cursor: CursorRule::Inside,
        },
        |region| {
            region.line(start)?;
            region.line(native_pattern!(r"^  You can stay in auto mode and approve each action that needs the check yourself\.\s*$"))?;
            region.line(end)?;
            Some(NativeMatch::new(
                "claude-auto-check-notice",
                100,
                ObservationKind::Interaction(InteractionClass::Question),
                region,
            ))
        },
    )
}

fn auto_check_permission(lines: &ScreenLines<'_>) -> Option<NativeMatch> {
    let start = native_pattern!(r"^ Bash command\s*$");
    lines.form(
        Bounds {
            screen: ScreenSelector::Either,
            start,
            end: permission_footer(),
            max_rows: 24,
            cursor: CursorRule::Inside,
        },
        |region| {
            region.line(start)?;
            let text = region.text();
            let request = region_capture(native_pattern!(concat!(
                r"(?m)^╌{3,}\n(?P<operation> [^\n]+(?:\n [^\n]+)*)\n╌{3,}\n",
                r"(?:[^\S\n]*\n)* Auto mode can't check actions in this session, so this one needs your approval[^\S\n]*\n",
                r"(?:[^\S\n]*\n)* Do you want to proceed\?[^\S\n]*\n",
                r" [❯ ] No[^\S\n]*\n [❯ ] Yes[^\S\n]*\n",
                r"(?:[^\S\n]*\n)*", permission_footer_text!(), r"[^\S\n]*\z",
            )), &text)?;
            let operation = displayed_operation(&request["operation"], Some(" "), false, None)?;
            if operation.trim().is_empty() {
                return None;
            }
            let focus = region.line(native_pattern!(r"^ ❯ "))?.focus(FocusStyle::Marker);
            let deny = region.line(native_pattern!(r"^ [❯ ] (?P<label>No)\s*$"))?.choice("deny-once")?;
            let allow = region.line(native_pattern!(r"^ [❯ ] (?P<label>Yes)\s*$"))?.choice("allow-once")?;
            if focus.line != allow.line && focus.line != deny.line {
                return None;
            }
            let mut found = NativeMatch::new(
                "claude-auto-check-permission",
                100,
                ObservationKind::Interaction(InteractionClass::PermissionRequest),
                region,
            );
            found.operation = Some(operation);
            found.choices = vec![allow, deny];
            found.focus = Some(focus);
            Some(found)
        },
    )
}

fn tabbed_question(lines: &ScreenLines<'_>) -> Option<NativeMatch> {
    if lines.contains(native_pattern!(
        r"^(?:❯\x{a0}|  Showing detailed transcript · ctrl\+o to toggle)"
    )) {
        return None;
    }
    let start = native_pattern!(r"^  Ask  \S.*  Submit\s*$");
    let end = native_pattern!(
        r"^  ↑/↓ to navigate · ←/→ to switch · enter to select · esc to cancel\s*$"
    );
    lines.form(
        Bounds {
            screen: ScreenSelector::Either,
            start,
            end,
            max_rows: 60,
            cursor: CursorRule::Any,
        },
        |region| {
            region.line(start)?;
            region.line(end)?;
            region.line(native_pattern!(r"^  ❯ [1-9]\. \S"))?;
            let id = if region
                .line(native_pattern!(r"^  [❯ ] [1-9]\. Type something else\s*$"))
                .is_some()
            {
                "claude-ask-user-question"
            } else {
                region_capture(
                    native_pattern!(
                        r"(?m)^  [❯ ] 1\. Submit answers[^\S\n]*\n  [❯ ] 2\. Cancel[^\S\n]*$"
                    ),
                    &region.text(),
                )?;
                "claude-ask-user-question-review"
            };
            Some(NativeMatch::new(
                id,
                100,
                ObservationKind::Interaction(InteractionClass::Question),
                region,
            ))
        },
    )
}

#[derive(Clone, Copy)]
enum NumberedForm {
    Bash,
    Ask,
    AutoTip,
    ReadOutside,
    NoTip,
    ReadFile,
    EditFile,
    CreateFile,
}

impl NumberedForm {
    const ORDER: [Self; 8] = [
        Self::Bash,
        Self::Ask,
        Self::AutoTip,
        Self::ReadOutside,
        Self::NoTip,
        Self::ReadFile,
        Self::EditFile,
        Self::CreateFile,
    ];

    fn observe(self, lines: &ScreenLines<'_>) -> Option<NativeMatch> {
        let (rule, start) = match self {
            Self::Bash => ("claude-bash-permission", bash_title()),
            Self::Ask => ("claude-auto-ask-permission", bash_title()),
            Self::AutoTip => ("claude-bash-permission-auto-tip", bash_title()),
            Self::ReadOutside => (
                "claude-read-outside-permission",
                native_pattern!(
                    r"^ Read outside the working directories[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
                ),
            ),
            Self::NoTip => ("claude-bash-permission-no-tip", bash_title()),
            Self::ReadFile => (
                "claude-read-file-permission",
                native_pattern!(
                    r"^ Read file(?:[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]+[0-9]+ of [0-9]+)?[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
                ),
            ),
            Self::EditFile => (
                "claude-edit-file-permission",
                native_pattern!(
                    r"^ Edit file(?:[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]+[0-9]+ of [0-9]+)?[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
                ),
            ),
            Self::CreateFile => (
                "claude-create-file-permission",
                native_pattern!(
                    r"^ Create file(?:[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]+[0-9]+ of [0-9]+)?[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
                ),
            ),
        };
        lines.form(Bounds { screen: ScreenSelector::Either, start, end: permission_footer(), max_rows: 24, cursor: CursorRule::Inside }, |region| {
            region.line(start)?;
            let (operation, bounded_focus) = self.operation(&region)?;
            let focus = region.line(native_pattern!(r"^ ❯ [1-9]\. "))?.focus(FocusStyle::Independent);
            let (yes, no) = match self {
                Self::ReadOutside => (native_pattern!(r"^ [❯ ] 4\. (?P<label>Yes, but ask again next time)[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"), native_pattern!(r"^ [❯ ] 3\. (?P<label>No, and ask again next time)[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$")),
                Self::Ask => (yes_once(), native_pattern!(r"^ [❯ ] 2\. (?P<label>No)[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$")),
                Self::Bash | Self::AutoTip => (yes_once(), native_pattern!(r"^ [❯ ] 4\. (?P<label>No)[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$")),
                _ => (yes_once(), native_pattern!(r"^ [❯ ] 3\. (?P<label>No)[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$")),
            };
            let allow = region.line(yes)?.choice("allow-once")?;
            let deny = region.line(no)?.choice("deny-once")?;
            if bounded_focus && !(allow.line..=deny.line).contains(&focus.line) {
                return None;
            }
            let mut found = NativeMatch::new(rule, 100, ObservationKind::Interaction(InteractionClass::PermissionRequest), region);
            found.operation = Some(operation);
            found.choices = vec![allow, deny];
            found.focus = Some(focus);
            Some(found)
        })
    }

    fn operation(self, region: &Region<'_>) -> Option<(String, bool)> {
        let text = region.text();
        let text = text.as_str();
        match self {
            Self::Bash => {
                let operation = delimited_operation(text)?;
                region.line(native_pattern!(r"^ This command requires approval[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?;
                region.line(proceed_prompt())?;
                Some((operation, false))
            }
            Self::Ask => {
                let gutter_ask = region.line(native_pattern!(r"^ │ Ask rule [^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]")).is_some()
                    && region.line(native_pattern!(r"^ /permissions to let auto mode decide[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$")).is_some();
                let request = if gutter_ask {
                    delimited_operation_pattern()
                } else {
                    native_pattern!(concat!(
                        r"(?m)^╌{3,}\n(?P<operation> [^\n]+(?:\n [^\n]+)*)\n╌{3,}\n",
                        r"(?:[\s&&[^\n]]*\n)* (?:",
                        r"Rule Bash(?:\([^\s()][^()\n]*\))? from user settings (?:",
                        r"says to ask\.[\s&&[^\n]]*\n /permissions to update rules|",
                        r"overrides auto mode\.[\s&&[^\n]]*\n /permissions to let auto mode decide)|",
                        r"Ask rule Bash\([^\s()][^()\n]*\) overrides auto mode for this command\.[\s&&[^\n]]*\n",
                        r" /permissions to let auto mode decide",
                        r")[\s&&[^\n]]*\n",
                        r"(?:[\s&&[^\n]]*\n)* Do you want to proceed\?[\s&&[^\n]]*\n",
                        r" [❯ ] 1\. Yes[\s&&[^\n]]*\n",
                        r" [❯ ] 2\. No[\s&&[^\n]]*\n",
                        r"(?:[\s&&[^\n]]*\n)*",
                        permission_footer_text!(),
                        r"[\s&&[^\n]]*\z",
                    ))
                };
                let operation = region_capture(request, text)?
                    .name("operation")
                    .expect("both Bash Ask forms capture the operation")
                    .as_str();
                let operation = displayed_operation(operation, Some(" "), false, None)?;
                region.line(proceed_prompt())?;
                Some((operation, !gutter_ask))
            }
            Self::AutoTip => {
                let request = region_capture(
                    native_pattern!(concat!(
                        r"(?m)^╌{3,}\n(?P<operation> [^\n]+(?:\n [^\n]+)*)\n╌{3,}\n",
                        r"(?:[\s&&[^\n]]*\n)* Do you want to proceed\?[\s&&[^\n]]*\n",
                        r"^ [❯ ] 1\. Yes[\s&&[^\n]]*\n",
                        r"^ [❯ ] 2\. Yes, and (?:always allow access to \S.* from this project|",
                        r"don’t ask again for: (?:\S.* \*|(?P<exact>\S.*)(?:\n {6}(?P<continuation>\S.*))?))[\s&&[^\n]]*\n",
                        r"^ [❯ ] 3\. Yes, and switch to auto mode · auto mode handles",
                        r"(?: these |[^\S\n]*\n {6}these | these[^\S\n]*\n {6})prompts for you[^\S\n]*\n",
                        r"^ [❯ ] 4\. No[\s&&[^\n]]*\n",
                        r"(?:[\s&&[^\n]]*\n)*",
                        permission_footer_text!(),
                        r"[\s&&[^\n]]*\z",
                    )),
                    text,
                )?;
                let operation = request
                    .name("operation")
                    .expect("Bash auto-tip request captures its operation")
                    .as_str();
                let operation = displayed_operation(operation, Some(" "), false, None)?;
                if operation.trim().is_empty() {
                    return None;
                }
                if let Some(exact) = request.name("exact") {
                    let first_row = exact.as_str().trim_end();
                    let matches_operation = match request.name("continuation") {
                        Some(row) => operation
                            .strip_prefix(first_row)
                            .and_then(|rest| rest.strip_prefix(' '))
                            .is_some_and(|rest| rest == row.as_str().trim_end()),
                        None => operation == first_row,
                    };
                    if !matches_operation {
                        return None;
                    }
                }
                Some((operation, true))
            }
            Self::ReadOutside => {
                let operation = delimited_operation(text)?;
                region.line(native_pattern!(r"^ Allow this read outside the working directories\?[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?;
                region.line(native_pattern!(r"^ [❯ ] 1\. Yes, and keep allowing any reads outside the working directories[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?;
                region.line(native_pattern!(r"^ [❯ ] 2\. No, and block reads outside the working directories from now on[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?;
                Some((operation, false))
            }
            Self::NoTip => {
                let operation = delimited_operation(text)?;
                region.line(proceed_prompt())?;
                region.line(native_pattern!(r"^ [❯ ] 2\. Yes, and (?:always allow access to [^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}].* from this project|don’t ask again for: [^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}].*)[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?;
                Some((operation, false))
            }
            Self::ReadFile => {
                let operation = delimited_operation(text)?;
                region.line(proceed_prompt())?;
                region.line(native_pattern!(r"^ [❯ ] 2\. "))?;
                let directory_access = region
                    .line(native_pattern!(r"^ [❯ ] 2\. Yes, allow reading from \S"))
                    .is_some();
                if !directory_access {
                    region_capture(
                        native_pattern!(concat!(
                            r"(?m)^╌{3,}\n Read\(\S[^\n]*\)[\s&&[^\n]]*\n╌{3,}\n",
                            r"(?:[\s&&[^\n]]*\n)* Do you want to proceed\?[\s&&[^\n]]*\n",
                            r"^ [❯ ] 1\. Yes[\s&&[^\n]]*\n",
                            r"^ [❯ ] 2\. Yes, and switch to accept edits \(auto-approve file edits and common file commands\) for this session[\s&&[^\n]]*\n",
                            r"^ [❯ ] 3\. No[\s&&[^\n]]*\n",
                            r"(?:[\s&&[^\n]]*\n)*",
                            permission_footer_text!(),
                            r"[\s&&[^\n]]*\z",
                        )),
                        text,
                    )?;
                }
                Some((operation, !directory_access))
            }
            Self::EditFile | Self::CreateFile => {
                let (operation, prompt) = if matches!(self, Self::EditFile) {
                    (
                        native_pattern!(
                            r"(?m)^ Edit file(?:[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]+[0-9]+ of [0-9]+)?[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*\n (?P<operation>[^\n]*[^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}])[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*\n╌{3,}$"
                        ),
                        native_pattern!(
                            r"^ Do you want to make this edit to [^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}].*\?[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
                        ),
                    )
                } else {
                    (
                        native_pattern!(
                            r"(?m)^ Create file(?:[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]+[0-9]+ of [0-9]+)?[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*\n (?P<operation>[^\n]*[^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}])[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*\n╌{3,}$"
                        ),
                        native_pattern!(
                            r"^ Do you want to create [^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}].*\?[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
                        ),
                    )
                };
                let path = region_capture(operation, text)?.name("operation")?.as_str();
                region.line(prompt)?;
                region.line(native_pattern!(r"^ [❯ ] 2\. Yes, and switch to accept edits [^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]"))?;
                Some((path.to_owned(), false))
            }
        }
    }
}

fn bash_title() -> &'static Regex {
    native_pattern!(
        r"^ Bash command(?:[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]+[0-9]+ of [0-9]+)?[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    )
}

fn yes_once() -> &'static Regex {
    native_pattern!(
        r"^ [❯ ] 1\. (?P<label>Yes)[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    )
}

fn proceed_prompt() -> &'static Regex {
    native_pattern!(
        r"^ Do you want to proceed\?[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    )
}

fn delimited_operation_pattern() -> &'static Regex {
    native_pattern!(r"(?m)^╌{3,}\n(?P<operation> [^\n]+(?:\n [^\n]+)*)\n╌{3,}$")
}

fn delimited_operation(text: &str) -> Option<String> {
    let operation = region_capture(delimited_operation_pattern(), text)?
        .name("operation")?
        .as_str();
    displayed_operation(operation, Some(" "), false, None)
}

fn auto_startup(lines: &ScreenLines<'_>) -> Option<NativeMatch> {
    let start = native_pattern!(
        r"^  Teach auto mode about your environment\?[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    let end = native_pattern!(
        r"^  Enter to confirm · Esc to cancel[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    lines.form(Bounds { screen: ScreenSelector::Either, start, end, max_rows: 14, cursor: CursorRule::Inside }, |region| {
        region.line(start)?;
        let focus = region.line(native_pattern!(r"^  ❯ [1-9]\. "))?.focus(FocusStyle::Independent);
        region.line(native_pattern!(r"^  [❯ ] 1\. Yes[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?;
        let not_now = region.line(native_pattern!(r"^  [❯ ] 2\. (?P<label>Not now)[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?.choice("not-now")?;
        let dont_show = region.line(native_pattern!(r"^  [❯ ] 3\. (?P<label>Don't show again)[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?.choice("dont-show-again")?;
        region.line(end)?;
        let mut found = NativeMatch::new("claude-auto-startup", 100, ObservationKind::Interaction(InteractionClass::Question), region);
        found.choices = vec![not_now, dont_show];
        found.focus = Some(focus);
        Some(found)
    })
}

fn auto_env_setup_wizard(lines: &ScreenLines<'_>) -> Option<NativeMatch> {
    let start = native_pattern!(
        r"^   Teach auto mode about your environment\?[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    let end = native_pattern!(
        r"^   ←/→ to change · Enter to continue · Esc to cancel[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    lines.form(Bounds { screen: ScreenSelector::Either, start, end, max_rows: 14, cursor: CursorRule::Inside }, |region| {
        region.line(start)?;
        region.line(native_pattern!(r"^   ❯ [^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]"))?;
        region.line(end)?;
        Some(NativeMatch::new("claude-auto-env-setup-wizard", 100, ObservationKind::Interaction(InteractionClass::Question), region))
    })
}

fn auto_default_nudge(lines: &ScreenLines<'_>) -> Option<NativeMatch> {
    if lines.contains(native_pattern!(r"^❯\x{a0}")) {
        return None;
    }
    let start = native_pattern!(
        r"^ Make auto mode your default permission mode\?[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    let end = native_pattern!(
        r"^   (?:❯ |  )No, keep [^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}].*$"
    );
    lines.form(Bounds { screen: ScreenSelector::Either, start, end, max_rows: 10, cursor: CursorRule::Inside }, |region| {
        region.line(start)?;
        let focus = region.line(native_pattern!(r"^   ❯ [^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]"))?.focus(FocusStyle::Marker);
        let accept = region.line(native_pattern!(r"^   (?:❯ |  )(?P<label>Yes, set auto mode as my default permission mode)[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?.choice("accept")?;
        let decline = region.line(native_pattern!(r"^   (?:❯ |  )(?P<label>No, keep [^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}].*?)[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?.choice("decline")?;
        let mut found = NativeMatch::new("claude-auto-default-nudge", 100, ObservationKind::Interaction(InteractionClass::Question), region);
        found.choices = vec![accept, decline];
        found.focus = Some(focus);
        Some(found)
    })
}

fn question_pending_notice(lines: &ScreenLines<'_>) -> Option<NativeMatch> {
    if !lines.contains(native_pattern!(r"^❯\x{a0}")) {
        return None;
    }
    if lines.contains(native_pattern!(
        r"^  Showing detailed transcript · ctrl\+o to toggle"
    )) {
        return None;
    }
    let start = native_pattern!(
        r"^Claude has a question for you — it shows once you send or clear what you're typing\.[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    let end = start;
    lines.form(
        Bounds {
            screen: ScreenSelector::Either,
            start,
            end,
            max_rows: 1,
            cursor: CursorRule::Any,
        },
        |region| {
            region.line(start)?;
            Some(NativeMatch::new(
                "claude-question-pending-notice",
                100,
                ObservationKind::Interaction(InteractionClass::Question),
                region,
            ))
        },
    )
}

fn ask_user_question(lines: &ScreenLines<'_>) -> Option<NativeMatch> {
    if lines.contains(native_pattern!(r"^❯\x{a0}")) {
        return None;
    }
    if lines.contains(native_pattern!(
        r"^  Showing detailed transcript · ctrl\+o to toggle"
    )) {
        return None;
    }
    let start = native_pattern!(
        r"^(?: |←[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]+)[☐☒✔][\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}][^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]"
    );
    let end = native_pattern!(
        r"^Enter to select · (?:[^·]+ · )+Esc to cancel[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    lines.form(Bounds { screen: ScreenSelector::Either, start, end, max_rows: 60, cursor: CursorRule::Any }, |region| {
        region.line(start)?;
        region.line(native_pattern!(r"^(?:❯ |  )[1-9]\. Chat about this[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?;
        region.line(end)?;
        Some(NativeMatch::new("claude-ask-user-question", 100, ObservationKind::Interaction(InteractionClass::Question), region))
    })
}

fn ask_user_question_review(lines: &ScreenLines<'_>) -> Option<NativeMatch> {
    if lines.contains(native_pattern!(r"^❯\x{a0}")) {
        return None;
    }
    if lines.contains(native_pattern!(
        r"^  Showing detailed transcript · ctrl\+o to toggle"
    )) {
        return None;
    }
    let start = native_pattern!(
        r"^(?: |←[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]+)[☐☒✔][\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}][^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]"
    );
    let end = native_pattern!(
        r"^(?:❯ |  )[1-9]\. Cancel[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    lines.form(Bounds { screen: ScreenSelector::Either, start, end, max_rows: 60, cursor: CursorRule::Any }, |region| {
        region.line(start)?;
        region.line(native_pattern!(r"^Review your answers[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?;
        region.line(native_pattern!(r"^(?:❯ |  )[1-9]\. Submit answers[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?;
        region.line(end)?;
        Some(NativeMatch::new("claude-ask-user-question-review", 100, ObservationKind::Interaction(InteractionClass::Question), region))
    })
}

pub(super) fn director_pty() -> &'static DirectorPty {
    static PTY: LazyLock<DirectorPty> = LazyLock::new(|| {
        DirectorPty::native(
            DirectorComposerLocator::ClaudeFrame,
            semver::Version::new(2, 1, 337),
            "claude-idle-composer",
            "claude-suggestion-composer",
            "claude-composer-text",
            LiteralFraming::Plain,
            Some(scalars(456)),
        )
    });
    &PTY
}

pub(super) const ANSWER_REQUESTS: &[&str] = &[
    "claude-auto-check-permission",
    "claude-bash-permission",
    "claude-auto-ask-permission",
    "claude-bash-permission-auto-tip",
    "claude-read-outside-permission",
    "claude-read-file-permission",
    "claude-edit-file-permission",
    "claude-create-file-permission",
    "claude-bash-permission-no-tip",
    "claude-auto-default-nudge",
    "claude-auto-startup",
];

pub(super) fn plans_for_request(request: &str) -> Vec<AnswerPlan> {
    match request {
        "claude-auto-check-permission" => decision_answers(
            BACKEND,
            request,
            (
                "claude-auto-check-allow",
                &[
                    (0x0e, Some(StageGate::Focus("deny-once".into()))),
                    (b'\r', Some(StageGate::Focus("allow-once".into()))),
                ],
            ),
            (
                "claude-auto-check-deny",
                &[(b'\r', Some(StageGate::Focus("deny-once".into())))],
            ),
        )
        .into(),
        "claude-auto-default-nudge" => vec![answer(
            BACKEND,
            request,
            "claude-auto-default-decline",
            AnswerKey::Choice("decline".into()),
            "decline",
            ChoiceScope::Persistent,
            &[
                (0x0e, Some(StageGate::Focus("accept".into()))),
                (b'\r', Some(StageGate::Focus("decline".into()))),
            ],
        )],
        "claude-auto-startup" => vec![
            answer(
                BACKEND,
                request,
                "claude-auto-env-setup-not-now-digit",
                AnswerKey::Choice("not-now".into()),
                "not-now",
                ChoiceScope::Persistent,
                &[(b'2', None)],
            ),
            answer(
                BACKEND,
                request,
                "claude-auto-env-setup-dont-show-again-digit",
                AnswerKey::Choice("dont-show-again".into()),
                "dont-show-again",
                ChoiceScope::Persistent,
                &[(b'3', None)],
            ),
        ],
        request => {
            let (stem, allow, deny) = match request {
                "claude-bash-permission" => ("claude-bash", b'1', b'4'),
                "claude-auto-ask-permission" => ("claude-auto-ask", b'1', b'2'),
                "claude-bash-permission-auto-tip" => ("claude-bash-auto-tip", b'1', b'4'),
                "claude-read-outside-permission" => ("claude-read-outside", b'4', b'3'),
                "claude-read-file-permission" => ("claude-read-file", b'1', b'3'),
                "claude-edit-file-permission" => ("claude-edit-file", b'1', b'3'),
                "claude-create-file-permission" => ("claude-create-file", b'1', b'3'),
                "claude-bash-permission-no-tip" => ("claude-bash-no-tip", b'1', b'3'),
                _ => unreachable!("the request has native answer plans"),
            };
            decision_answers(
                BACKEND,
                request,
                (&format!("{stem}-allow-digit"), &[(allow, None)]),
                (&format!("{stem}-deny-digit"), &[(deny, None)]),
            )
            .into()
        }
    }
}
