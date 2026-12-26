use super::CodingAgent;
#[cfg(test)]
use super::detector::typed_row;
use super::detector::{
    ComposerLayout, DirectorEditor, DirectorRows, NativeEditor, ObservationKind, ScreenRegion,
};
use super::geometry::{ComposerGeometry, ReservedRows, TextWindow};
use super::native_match::{
    Bounds, FocusStyle, NativeMatch, ScreenLines, displayed_operation, native_pattern,
    region_capture,
};
use super::native_plan::{decision_answers, scalars, submission};
use super::terminal::{
    AnswerPlan, ComposerMode, ComposerOperation, ComposerPlan, ComposerTextSpec, CursorRule,
    DirectorComposerLocator, DirectorPty, LiteralFraming, ScreenSelector, StageGate,
    SuggestionStyle, TextWrap,
};
use crate::broker::runtime::InteractionClass;
use crate::error::Result;
use crate::runtime::ScreenSnapshot;
use cafleet_terminal::screen::{Cell, Color};
use regex::Regex;
use std::sync::LazyLock;

impl DirectorRows<'_> {
    pub(super) fn opencode_menu(&self) -> bool {
        self.range().any(|row| {
            let title = self.at(row).trim();
            matches!(title, "Commands" | "Select model")
                && self
                    .cell_at_text(row, title)
                    .is_some_and(|cell| cell.bold() && cell.bgcolor() != Color::Default)
        })
    }

    pub(super) fn opencode_editors(
        &self,
        max_rows: u16,
        footer_rows: u16,
        chat_footer: &regex::Regex,
    ) -> Vec<DirectorEditor> {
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
                    || footer - (bottom - 1) >= footer_rows
                    || (top..bottom).any(|row| self.cell(row, 0).fgcolor() != gutter)
                {
                    return None;
                }
                let mode = if self.opencode_mode_line(footer, chat_footer, gutter) {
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
    pub(super) fn opencode_mode_line(&self, row: u16, mode: &regex::Regex, gutter: Color) -> bool {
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
        const MAX_COLUMNS_WITHOUT_COST: u16 = 57;
        const MAX_COLUMNS_WITH_COST: u16 = 61;
        static USAGE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"\A[0-9]+(?:\.[0-9]+)?[KMB]? \([0-9]+%\)\z")
                .expect("valid OpenCode usage format")
        });
        if self.screen.painted_cols > MAX_COLUMNS_WITH_COST {
            return false;
        }
        let text = self.at(row);
        let model_start = agent.len() + SEPARATOR.len();
        let mut fields = text[model_start..].split(SEPARATOR);
        let (Some(model), Some(usage), Some(provider)) =
            (fields.next(), fields.next(), fields.next())
        else {
            return false;
        };
        let usage_with_percent = USAGE.is_match(usage);
        let measured_layout = match fields.next() {
            None => self.screen.painted_cols <= MAX_COLUMNS_WITHOUT_COST && usage_with_percent,
            Some(cost) => {
                fields.next().is_none()
                    && native_pattern!(r"\A\$[0-9]+\.[0-9]{2}\z").is_match(cost)
                    && (usage_with_percent || native_pattern!(r"\A[0-9]+\z").is_match(usage))
            }
        };
        measured_layout
            && !model.is_empty()
            && !provider.is_empty()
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

    pub(super) fn opencode_placeholder(&self, row: u16, footer: u16) -> bool {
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

    pub(super) fn opencode_empty_padding(&self, row: u16) -> bool {
        let margin = self.cell(row, 1).fgcolor();
        let mut padding = 2..self.screen.painted_cols;
        !padding.is_empty()
            && padding.all(|column| {
                let cell = self.cell(row, column);
                cell.contents().trim().is_empty() && cell.fgcolor() == margin
            })
    }
}

const SHELL_PERMISSION: &str = "opencode-shell-permission";
const SHELL_PERMISSION_COMPACT: &str = "opencode-shell-permission-compact";
const REJECT: &str = "opencode-reject-reason";
const REJECT_COMPACT: &str = "opencode-reject-reason-compact";
#[cfg(test)]
pub(super) const CONTINUATION_RULES: &[&str] = &[REJECT, REJECT_COMPACT];

const BACKEND: CodingAgent = CodingAgent::Opencode;

const TEXT_RULE: &str = "opencode-composer-text";
const SUGGESTION_STYLE: SuggestionStyle = SuggestionStyle::Foreground(Color::Rgb(128, 128, 128));

pub(super) fn composer_geometry() -> ComposerGeometry {
    ComposerGeometry {
        margin_columns: 4,
        first_row_margin_columns: 0,
        text_window: TextWindow::Fraction {
            fraction: 0.0,
            offset: 0,
            min: 6,
        },
        reserved_rows: ReservedRows::Fixed(3),
        transient_rows: 0,
        wrap_slack_rows: 0,
        carried_space: false,
        fit_wrap: TextWrap::Word,
        collapsed_paste: None,
        min_rows: 4,
        min_columns: 40,
    }
}

fn prompt() -> &'static Regex {
    native_pattern!(r"^┃ ")
}
fn chat_footer() -> &'static Regex {
    native_pattern!(
        r"^(?:[^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}] esc (?:interrupt|stop) · )?(?:ctrl\+x q [0-9]+ pending · )?(?:[A-RT-Za-df-z0-9][^·]*|S(?:[^h·][^·]*)?|Sh(?:[^e·][^·]*)?|She(?:[^l·][^·]*)?|Shel(?:[^l·][^·]*)?|Shell[^·]+|e(?:[^s·][^·]*)?|es(?:[^c·][^·]*)?|esc(?:[^ ·][^·]*)?|esc (?:[^n·][^·]*)?|esc n(?:[^o·][^·]*)?|esc no(?:[^r·][^·]*)?|esc nor(?:[^m·][^·]*)?|esc norm(?:[^a·][^·]*)?|esc norma(?:[^l·][^·]*)?|esc normal[^·]+) · "
    )
}
fn draft_start() -> &'static Regex {
    native_pattern!(r"^(?:[^┃].*)?$")
}
fn draft_end() -> &'static Regex {
    native_pattern!(r"^(?:[^┃]|$)")
}

pub(super) fn editor() -> &'static NativeEditor {
    static EDITOR: LazyLock<NativeEditor> = LazyLock::new(|| NativeEditor {
        locator: DirectorComposerLocator::OpencodeMini,
        text_rule: TEXT_RULE,
        bounds: Bounds {
            screen: ScreenSelector::Primary,
            start: draft_start(),
            end: draft_end(),
            max_rows: 40,
            cursor: CursorRule::Inside,
        },
        chat_footer: Some((3, chat_footer())),
        suggestion: SUGGESTION_STYLE,
        spec: ComposerTextSpec::native(
            TEXT_RULE,
            native_pattern!(r"^┃ "),
            native_pattern!(r"^┃ "),
            true,
            None,
        ),
        scroll_marker: None,
        geometry: composer_geometry(),
    });
    &EDITOR
}

pub(super) fn empty_matches(screen: &ScreenSnapshot) -> Result<Vec<NativeMatch>> {
    let lines = ScreenLines::new(screen, None)?;
    let idle = lines.composer(
        Bounds {
            screen: ScreenSelector::Primary,
            start: prompt(),
            end: chat_footer(),
            max_rows: 3,
            cursor: CursorRule::AfterPrompt,
        },
        None,
        false,
        |region| {
            region.line(native_pattern!(r"^┃  *$"))?;
            let mut found = NativeMatch::new(
                "opencode-idle-composer",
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
            screen: ScreenSelector::Primary,
            start: prompt(),
            end: chat_footer(),
            max_rows: 3,
            cursor: CursorRule::AfterPrompt,
        },
        Some(SUGGESTION_STYLE),
        false,
        |region| {
            region.line(prompt())?;
            let mut found = NativeMatch::new(
                "opencode-suggestion-composer",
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
            screen: ScreenSelector::Primary,
            start: draft_start(),
            end: draft_end(),
            max_rows: 40,
            cursor: CursorRule::Inside,
        },
        None,
        true,
        |region| {
            region_capture(native_pattern!(r"\A[^\n]*\n┃ "), &region.text())?;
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
    submission(operation, LiteralFraming::Plain, scalars(380))
}

pub(super) fn interactions(screen: &ScreenSnapshot) -> Result<Vec<NativeMatch>> {
    let lines = ScreenLines::new(screen, None)?;
    let mut matches = Vec::new();
    matches.extend(shell_permission(&lines));
    matches.extend(reject_reason(&lines));
    if screen.painted_cols >= 36 {
        matches.extend(shell_permission_compact(&lines));
        matches.extend(reject_reason_compact(&lines));
    }
    Ok(matches)
}

fn shell_permission(lines: &ScreenLines<'_>) -> Option<NativeMatch> {
    let start = native_pattern!(
        r"^  △ Permission required[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    let end = native_pattern!(
        r"  ⇆ select  enter confirm  esc reject[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    lines.form(Bounds { screen: ScreenSelector::Primary, start, end, max_rows: 24, cursor: CursorRule::Any }, |region| {
        let text = region.text();
        region.line(start)?;
        region.line(native_pattern!(r"^   # Shell command(?:[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]|$)"))?;
        let operation = region_capture(native_pattern!(r"(?m)^  \$ (?P<operation>[^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}][^\n]*(?:\n  [^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}][^\n]*)*)(?:\n *(?:█ *)?)*\n   Allow once   "), &text)?.name("operation")?.as_str();
        let operation = displayed_operation(operation, Some("  "), true, Some("█"))?;
        region_capture(native_pattern!(r"(?m)^   # Shell command +█ *\n(?: *█ *\n)*  \$ [^\n]*█ *(?:\n  [^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}][^\n]*█ *)*(?:\n *(?:█ *)?)*\n   Allow once   "), &text)?;
        region_capture(native_pattern!(r"(?m)^   Allow once   (?:Always allow   )?Reject(?: +⇆ select  enter confirm  esc reject *| *(?:\n *)*\n  ⇆ select  enter confirm  esc reject *)\z"), &text)?;
        let focus = region.line(native_pattern!(r"^   Allow once   (?:Always allow   )?Reject(?: +⇆ select  enter confirm  esc reject)?[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?.focus(FocusStyle::Background);
        let allow = region.line(native_pattern!(r"^   (?P<label>Allow once)   "))?.choice("allow-once")?;
        let deny = region.line(native_pattern!(r"(?:Allow once|Always allow)   (?P<label>Reject)(?: |$)"))?.choice("deny-once")?;
        let mut found = NativeMatch::new(SHELL_PERMISSION, 100, ObservationKind::Interaction(InteractionClass::PermissionRequest), region);
        found.operation = Some(operation);
        found.choices = vec![allow, deny];
        found.focus = Some(focus);
        Some(found)
    })
}

fn reject_reason(lines: &ScreenLines<'_>) -> Option<NativeMatch> {
    let start = native_pattern!(
        r"^  △ Reject permission[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    let end = native_pattern!(
        r"  enter confirm  esc cancel[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    lines.form(Bounds { screen: ScreenSelector::Primary, start, end, max_rows: 24, cursor: CursorRule::Any }, |region| {
        let text = region.text();
        region.line(start)?;
        region_capture(native_pattern!(r"(?m)^  △ Reject permission *(?:\n *)*\n  Tell OpenCode what to do differently *(?:\n *)*\n  Tell OpenCode what to do differently(?: {2,}enter confirm  esc cancel *| *(?:\n *)*\n  enter confirm  esc cancel *)\z"), &text)?;
        let mut found = NativeMatch::new(REJECT, 100, ObservationKind::PermissionContinuation, region);
        found.continues = Some(SHELL_PERMISSION);
        Some(found)
    })
}

fn shell_permission_compact(lines: &ScreenLines<'_>) -> Option<NativeMatch> {
    let start = native_pattern!(
        r"^△ Permission required[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    let end = native_pattern!(
        r"pgup/pgdn scroll[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    lines.form(Bounds { screen: ScreenSelector::Primary, start, end, max_rows: 24, cursor: CursorRule::Any }, |region| {
        let text = region.text();
        region.line(start)?;
        region.line(native_pattern!(r"^# Shell command(?:[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]|$)"))?;
        let operation = region_capture(native_pattern!(r"(?m)^\$ (?P<operation>[^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}][^\n]*(?:\n[^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}][^\n]*)*)(?:\n *(?:█ *)?)*\n Allow once   "), &text)?.name("operation")?.as_str();
        let operation = displayed_operation(operation, None, false, Some("█"))?;
        region_capture(native_pattern!(r"(?m)^# Shell command +█ *\n(?: *█ *\n)*\$ [^\n]*█ *(?:\n[^\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}][^\n]*█ *)*(?:\n *(?:█ *)?)*\n Allow once   "), &text)?;
        region_capture(native_pattern!(r"(?m)^ Allow once   (?:Always allow   )?Reject(?: +pgup/pgdn scroll *| *(?:\n *)*\npgup/pgdn scroll *)\z"), &text)?;
        let focus = region.line(native_pattern!(r"^ Allow once   (?:Always allow   )?Reject(?: +pgup/pgdn scroll)?[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"))?.focus(FocusStyle::Background);
        let allow = region.line(native_pattern!(r"^ (?P<label>Allow once)   "))?.choice("allow-once")?;
        let deny = region.line(native_pattern!(r"(?:Allow once|Always allow)   (?P<label>Reject)(?: |$)"))?.choice("deny-once")?;
        let mut found = NativeMatch::new(SHELL_PERMISSION_COMPACT, 100, ObservationKind::Interaction(InteractionClass::PermissionRequest), region);
        found.operation = Some(operation);
        found.choices = vec![allow, deny];
        found.focus = Some(focus);
        Some(found)
    })
}

fn reject_reason_compact(lines: &ScreenLines<'_>) -> Option<NativeMatch> {
    let start = native_pattern!(
        r"^△ Reject permission[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    let end = native_pattern!(
        r"^enter reject esc back[\t-\r \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}]*$"
    );
    lines.form(Bounds { screen: ScreenSelector::Primary, start, end, max_rows: 24, cursor: CursorRule::Any }, |region| {
        let text = region.text();
        region.line(start)?;
        region_capture(native_pattern!(r"(?m)^△ Reject permission *(?:\n *)*\nTell OpenCode what to do differently *(?:\n *)*\nenter reject esc back *\z"), &text)?;
        let mut found = NativeMatch::new(REJECT_COMPACT, 100, ObservationKind::PermissionContinuation, region);
        found.continues = Some(SHELL_PERMISSION_COMPACT);
        Some(found)
    })
}

pub(super) fn director_pty() -> &'static DirectorPty {
    static PTY: LazyLock<DirectorPty> = LazyLock::new(|| {
        DirectorPty::native(
            DirectorComposerLocator::OpencodeMini,
            semver::Version::new(2, 4, 5),
            "opencode-idle-composer",
            "opencode-suggestion-composer",
            "opencode-composer-text",
            LiteralFraming::Plain,
            Some(scalars(380)),
        )
    });
    &PTY
}

const ANSWER_REQUESTS: &[&str] = &[SHELL_PERMISSION, SHELL_PERMISSION_COMPACT];

pub(super) fn equivalent_permission_layouts(opening: &str, live: &str) -> bool {
    matches!(
        (opening, live),
        (SHELL_PERMISSION, SHELL_PERMISSION_COMPACT) | (SHELL_PERMISSION_COMPACT, SHELL_PERMISSION)
    )
}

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
        SHELL_PERMISSION => decision_answers(
            BACKEND,
            request,
            (
                "opencode-shell-allow-once",
                &[(b'\r', Some(StageGate::Focus("allow-once".into())))],
            ),
            (
                "opencode-shell-deny-once",
                &[
                    (b'h', Some(StageGate::Focus("allow-once".into()))),
                    (b'\r', Some(StageGate::Focus("deny-once".into()))),
                    (b'\r', Some(StageGate::Screen(REJECT.into()))),
                ],
            ),
        )
        .into(),
        SHELL_PERMISSION_COMPACT => decision_answers(
            BACKEND,
            request,
            (
                "opencode-shell-compact-allow-once",
                &[(b'\r', Some(StageGate::Focus("allow-once".into())))],
            ),
            (
                "opencode-shell-compact-deny-once",
                &[
                    (b'h', Some(StageGate::Focus("allow-once".into()))),
                    (b'\r', Some(StageGate::Focus("deny-once".into()))),
                    (b'\r', Some(StageGate::Screen(REJECT_COMPACT.into()))),
                ],
            ),
        )
        .into(),
        _ => unreachable!("the request has native answer plans"),
    }
}

#[cfg(test)]
mod tests {
    use super::{REJECT_COMPACT, SHELL_PERMISSION_COMPACT, interactions};
    use crate::runtime::{TerminalSize, TerminalState};

    #[test]
    fn compact_permission_forms_require_36_painted_columns() {
        let cases = [
            (
                SHELL_PERMISSION_COMPACT,
                "△ Permission required\r\n# Shell command █\r\n$ true █\r\n \x1b[44mAllow once\x1b[0m   Reject\r\npgup/pgdn scroll",
            ),
            (
                REJECT_COMPACT,
                "△ Reject permission\r\nTell OpenCode what to do differently\r\nenter reject esc back",
            ),
        ];
        for (rule, paint) in cases {
            let mut terminal = TerminalState::new(TerminalSize { rows: 24, cols: 80 }).unwrap();
            terminal.feed(paint.as_bytes()).unwrap();
            let mut screen = terminal.snapshot();
            for painted in [36, 35] {
                screen.painted_cols = painted;
                let matches = interactions(&screen).unwrap();
                let ids: Vec<_> = matches.iter().map(|found| found.id).collect();
                let expected: &[_] = if painted == 36 { &[rule] } else { &[] };
                assert_eq!(ids, expected, "{rule} at {painted} painted columns");
            }
        }
    }
}
