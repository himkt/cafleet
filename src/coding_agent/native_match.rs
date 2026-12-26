use super::detector::{
    Candidate, LogicalLine, ObservationKind, ScreenRegion, clipped_logical_lines, cursor_free,
    panel_clips, region_candidates,
};
use super::terminal::{CursorRule, ScreenSelector, SuggestionStyle};
use crate::error::Result;
use crate::runtime::ScreenSnapshot;
use regex::{Captures, Regex};
use std::collections::BTreeMap;

macro_rules! native_pattern {
    ($pattern:expr) => {{
        static PATTERN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new($pattern).expect("native terminal pattern must compile")
        });
        &*PATTERN
    }};
}
pub(super) use native_pattern;

pub(super) struct ScreenLines<'a> {
    pub(super) screen: &'a ScreenSnapshot,
    lines: Vec<LogicalLine>,
}

impl<'a> ScreenLines<'a> {
    pub(super) fn new(screen: &'a ScreenSnapshot, separator: Option<char>) -> Result<Self> {
        let clips = separator.map_or_else(BTreeMap::new, |glyph| panel_clips(screen, glyph));
        Ok(Self {
            screen,
            lines: clipped_logical_lines(screen, &clips)?,
        })
    }

    pub(super) fn contains(&self, pattern: &Regex) -> bool {
        self.lines.iter().any(|line| pattern.is_match(&line.text))
    }

    pub(super) fn form(
        &self,
        bounds: Bounds<'_>,
        read: impl Fn(Region<'_>) -> Option<NativeMatch>,
    ) -> Option<NativeMatch> {
        let candidates = self.candidates(bounds, None, false);
        if cursor_free(self.screen) {
            unique(
                candidates
                    .into_iter()
                    .filter_map(|candidate| read(self.region(candidate))),
            )
        } else {
            read(self.region(unique(candidates.into_iter())?))
        }
    }

    pub(super) fn composer(
        &self,
        bounds: Bounds<'_>,
        style: Option<SuggestionStyle>,
        text: bool,
        read: impl Fn(Region<'_>) -> Option<NativeMatch>,
    ) -> Option<NativeMatch> {
        let candidates = self.candidates(bounds, style, text);
        if text || cursor_free(self.screen) {
            candidates
                .into_iter()
                .rev()
                .find_map(|candidate| read(self.region(candidate)))
        } else {
            read(self.region(unique(candidates.into_iter())?))
        }
    }

    fn candidates(
        &self,
        bounds: Bounds<'_>,
        style: Option<SuggestionStyle>,
        text: bool,
    ) -> Vec<Candidate> {
        region_candidates(bounds, style, text, self.screen, &self.lines)
    }

    fn region(&self, (first, last, bounds): Candidate) -> Region<'_> {
        Region {
            lines: &self.lines[first..=last],
            bounds,
        }
    }
}

pub(super) fn unique<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    let item = items.next()?;
    items.next().is_none().then_some(item)
}

#[derive(Clone, Copy)]
pub(super) struct Bounds<'a> {
    pub(super) screen: ScreenSelector,
    pub(super) start: &'a Regex,
    pub(super) end: &'a Regex,
    pub(super) max_rows: u16,
    pub(super) cursor: CursorRule,
}

pub(super) struct Region<'a> {
    lines: &'a [LogicalLine],
    pub(super) bounds: ScreenRegion,
}

impl<'a> Region<'a> {
    pub(super) fn line<'r>(&self, regex: &'r Regex) -> Option<LineMatch<'a, 'r>> {
        unique(self.lines.iter().enumerate().flat_map(|(index, line)| {
            regex
                .captures_iter(&line.text)
                .map(move |captures| LineMatch {
                    index,
                    line,
                    captures,
                    regex,
                })
        }))
    }

    pub(super) fn text(&self) -> String {
        self.lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub(super) struct LineMatch<'a, 'r> {
    index: usize,
    line: &'a LogicalLine,
    captures: Captures<'a>,
    regex: &'r Regex,
}

impl<'a> LineMatch<'a, '_> {
    #[cfg(test)]
    pub(super) fn operation(&self) -> Option<&'a str> {
        self.captures
            .name("operation")
            .map(|m| m.as_str())
            .filter(|value| !value.is_empty())
    }

    pub(super) fn choice(&self, id: &'static str) -> Option<NativeChoice> {
        let label = self.captures.name("label").filter(|m| !m.is_empty())?;
        let mut cells = self.line.boundaries[label.range()].to_vec();
        cells.dedup();
        Some(NativeChoice {
            id,
            label: label.as_str().into(),
            line: self.index,
            cells,
        })
    }

    pub(super) fn focus(self, style: FocusStyle) -> NativeFocus {
        NativeFocus {
            line: self.index,
            full: self.captures[0].to_owned(),
            captures: self
                .regex
                .capture_names()
                .flatten()
                .filter_map(|name| {
                    self.captures
                        .name(name)
                        .map(|value| (name.to_owned(), value.as_str().to_owned()))
                })
                .collect(),
            style,
        }
    }
}

pub(super) fn region_capture<'a>(regex: &Regex, text: &'a str) -> Option<Captures<'a>> {
    unique(regex.captures_iter(text))
}

pub(super) fn displayed_operation(
    value: &str,
    margin: Option<&str>,
    continuation_only: bool,
    trailer: Option<&str>,
) -> Option<String> {
    let rows = value
        .split('\n')
        .enumerate()
        .map(|(index, row)| {
            let row = trailer
                .and_then(|trailer| row.trim_end().strip_suffix(trailer))
                .map_or(row, str::trim_end);
            let row = match margin.filter(|_| index > 0 || !continuation_only) {
                Some(margin) => row.strip_prefix(margin)?,
                None => row,
            };
            Some(row.trim_end())
        })
        .collect::<Option<Vec<_>>>()?;
    Some(rows.join("\n"))
}

pub(super) struct NativeChoice {
    pub(super) id: &'static str,
    pub(super) label: String,
    pub(super) line: usize,
    pub(super) cells: Vec<(u16, u16)>,
}

#[derive(Clone, Copy)]
pub(super) enum FocusStyle {
    Independent,
    Marker,
    Background,
}

pub(super) struct NativeFocus {
    pub(super) line: usize,
    full: String,
    captures: BTreeMap<String, String>,
    pub(super) style: FocusStyle,
}

impl NativeFocus {
    pub(super) fn capture(&self, matcher: &str) -> String {
        serde_json::to_string(&(matcher, &self.full, &self.captures))
            .expect("focus strings serialize")
    }
}

pub(super) struct NativeMatch {
    pub(super) id: &'static str,
    pub(super) priority: i64,
    pub(super) kind: ObservationKind,
    pub(super) region: ScreenRegion,
    pub(super) operation: Option<String>,
    pub(super) choices: Vec<NativeChoice>,
    #[cfg(test)]
    pub(super) excerpt: String,
    pub(super) focus: Option<NativeFocus>,
    pub(super) continues: Option<&'static str>,
    pub(super) verified_noninteraction: bool,
    pub(super) composer_bottom: Option<u16>,
}

impl NativeMatch {
    pub(super) fn new(
        id: &'static str,
        priority: i64,
        kind: ObservationKind,
        region: Region<'_>,
    ) -> Self {
        Self {
            id,
            priority,
            kind,
            region: region.bounds,
            #[cfg(test)]
            excerpt: region.text(),
            operation: None,
            choices: Vec::new(),
            focus: None,
            continues: None,
            verified_noninteraction: matches!(
                kind,
                ObservationKind::ComposerEmpty | ObservationKind::ComposerText
            ),
            composer_bottom: None,
        }
    }
}
