use crate::error::CafleetError;
use crate::multiplexer::{ColumnSplit, MultiplexerError, MuxBackend};
use std::collections::BTreeSet;

pub(crate) const DEFAULT_MIN_ROWS: i64 = 14;
pub(crate) const MAX_PANES_PER_COLUMN: i64 = 8;

use crate::broker::stored_enum;

stored_enum!(ColumnSide, "member_placements.column_side", {Left => "left", Right => "right"});

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowOccupancy {
    pub(crate) ordinal: i64,
    pub(crate) window_id: String,
    pub(crate) window_name: String,
    pub(crate) height: i64,
    pub(crate) left: Vec<String>,
    pub(crate) right: Vec<String>,
    pub(crate) director_pane: Option<String>,
    pub(crate) shared: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SlotChoice {
    Existing {
        window: WindowOccupancy,
        side: ColumnSide,
    },
    NewWindow {
        ordinal: i64,
        window_name: String,
    },
}

pub(crate) fn fleet_window_name(fleet_id: i64, ordinal: i64) -> String {
    format!("cafleet-{fleet_id}-{ordinal}")
}

fn eligible_side(
    height: i64,
    left: usize,
    right: usize,
    director: bool,
    backend: MuxBackend,
) -> Option<ColumnSide> {
    let chrome = match backend {
        MuxBackend::Tmux => 1,
        MuxBackend::Herdr => 2,
    };
    let fits = |count: usize| {
        let resulting = i64::try_from(count).expect("pane count fits i64") + 1;
        resulting <= MAX_PANES_PER_COLUMN && height / resulting >= DEFAULT_MIN_ROWS + chrome
    };
    if director {
        return fits(right).then_some(ColumnSide::Right);
    }
    if left == 1 && right == 0 {
        return Some(ColumnSide::Right);
    }
    let left_fits = fits(left);
    let right_fits = right > 0 && fits(right);
    if left_fits && (!right_fits || left <= right) {
        Some(ColumnSide::Left)
    } else {
        right_fits.then_some(ColumnSide::Right)
    }
}

pub(crate) fn choose_slot(
    fleet_id: i64,
    windows: impl Iterator<Item = Result<WindowOccupancy, CafleetError>>,
    last_window_ordinal: i64,
    multiplexer: MuxBackend,
) -> Result<SlotChoice, CafleetError> {
    let mut previous = None;
    let mut choice = None;
    for window in windows {
        let window = window?;
        match previous {
            Some(ordinal) => assert!(ordinal < window.ordinal, "window ordinals increase"),
            None => assert_eq!(window.ordinal, 0, "the Director window comes first"),
        }
        previous = Some(window.ordinal);
        if choice.is_none()
            && !window.shared
            && let Some(side) = eligible_side(
                window.height,
                window.left.len(),
                window.right.len(),
                window.ordinal == 0,
                multiplexer,
            )
        {
            choice = Some(SlotChoice::Existing { window, side });
        }
    }
    assert!(
        previous.is_some(),
        "slot selection requires a Director window"
    );
    let ordinal = last_window_ordinal + 1;
    Ok(choice.unwrap_or_else(|| SlotChoice::NewWindow {
        ordinal,
        window_name: fleet_window_name(fleet_id, ordinal),
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Rect {
    pub(crate) x: i64,
    pub(crate) y: i64,
    pub(crate) width: i64,
    pub(crate) height: i64,
}

impl Rect {
    pub(crate) fn new(x: i64, y: i64, width: i64, height: i64) -> Result<Self, MultiplexerError> {
        if [x, y, width, height]
            .into_iter()
            .all(|n| u32::try_from(n).is_ok())
            && width > 0
            && height > 0
        {
            Ok(Self {
                x,
                y,
                width,
                height,
            })
        } else {
            Err(MultiplexerError::new("invalid pane layout rectangle"))
        }
    }

    pub(crate) fn right(self) -> i64 {
        self.x + self.width
    }

    pub(crate) fn bottom(self) -> i64 {
        self.y + self.height
    }
}

#[derive(Debug)]
pub(crate) struct PaneRect {
    pub(crate) pane_id: String,
    pub(crate) rect: Rect,
}

#[derive(Debug)]
pub(crate) struct WindowLayout {
    pub(crate) area: Rect,
    pub(crate) panes: Vec<PaneRect>,
    pub(crate) gap: i64,
}

impl WindowLayout {
    pub(crate) fn shared(&self, managed: &[String]) -> Result<bool, MultiplexerError> {
        let mut live = BTreeSet::new();
        for pane in &self.panes {
            if pane.pane_id.is_empty() || !live.insert(pane.pane_id.as_str()) {
                return Err(MultiplexerError::new(
                    "invalid or repeated pane ID in live layout",
                ));
            }
        }
        let mut expected = BTreeSet::new();
        for pane in managed {
            if !expected.insert(pane.as_str()) {
                return Err(MultiplexerError::new(format!(
                    "managed pane {pane} is recorded more than once"
                )));
            }
            if !live.contains(pane.as_str()) {
                return Err(MultiplexerError::new(format!(
                    "managed pane {pane} is missing from the expected live window"
                )));
            }
        }
        Ok(live.len() > managed.len())
    }

    pub(crate) fn columns(
        &self,
        director_pane: Option<&str>,
    ) -> Result<Vec<Vec<&PaneRect>>, MultiplexerError> {
        let unsupported = || MultiplexerError::new("unsupported full-height stack geometry");
        let mut panes: Vec<_> = self.panes.iter().collect();
        panes.sort_unstable_by_key(|pane| (pane.rect.x, pane.rect.width, pane.rect.y));
        let columns: Vec<Vec<_>> = panes
            .chunk_by(|a, b| a.rect.x == b.rect.x && a.rect.width == b.rect.width)
            .map(<[_]>::to_vec)
            .collect();
        if !(1..=2).contains(&columns.len()) {
            return Err(unsupported());
        }
        let mut x = self.area.x;
        for column in &columns {
            let first = column[0].rect;
            if first.x != x {
                return Err(unsupported());
            }
            let mut y = self.area.y;
            for pane in column {
                if pane.rect.y != y {
                    return Err(unsupported());
                }
                y = pane.rect.bottom() + self.gap;
            }
            if y - self.gap != self.area.bottom() {
                return Err(unsupported());
            }
            x = first.right() + self.gap;
        }
        if x - self.gap != self.area.right() {
            return Err(unsupported());
        }
        if let Some(director_pane) = director_pane
            && !matches!(columns[0].as_slice(), [pane] if pane.pane_id == director_pane)
        {
            return Err(MultiplexerError::new(
                "Director is not the sole pane of the left column",
            ));
        }
        Ok(columns)
    }

    pub(crate) fn fully_managed(&self, managed: &[String]) -> Result<(), MultiplexerError> {
        if self.shared(managed)? {
            return Err(MultiplexerError::new(
                "live window contains unrelated panes",
            ));
        }
        Ok(())
    }

    pub(crate) fn validate_split(
        &self,
        managed: &[String],
        director: Option<&str>,
        split: &ColumnSplit,
        backend: MuxBackend,
    ) -> Result<(), MultiplexerError> {
        self.fully_managed(managed)?;
        let columns = self.columns(director)?;
        let left = column_ids(&columns[0]);
        let right = columns
            .get(1)
            .map_or_else(Vec::new, |column| column_ids(column));
        if eligible_side(
            self.area.height,
            left.len(),
            right.len(),
            director.is_some(),
            backend,
        )
        .is_some_and(|side| column_split(&left, &right, side) == *split)
        {
            Ok(())
        } else {
            Err(MultiplexerError::new(
                "live window no longer admits the selected split",
            ))
        }
    }
}

impl WindowOccupancy {
    pub(crate) fn split(&self, side: ColumnSide) -> ColumnSplit {
        column_split(&self.left, &self.right, side)
    }
}

fn column_split(left: &[String], right: &[String], side: ColumnSide) -> ColumnSplit {
    match side {
        ColumnSide::Left => ColumnSplit::Below(left.last().expect("live left stack").clone()),
        ColumnSide::Right => match right.last() {
            Some(bottom) => ColumnSplit::Below(bottom.clone()),
            None => {
                let [singleton] = left else {
                    panic!("opening the right column requires a singleton");
                };
                ColumnSplit::RightOf(singleton.clone())
            }
        },
    }
}

pub(crate) fn column_ids(column: &[&PaneRect]) -> Vec<String> {
    column.iter().map(|pane| pane.pane_id.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding_agent::CodingAgent;
    use ColumnSide::{Left, Right};
    use MuxBackend::{Herdr, Tmux};

    #[test]
    fn every_supported_composer_fits_the_placement_row_budget() {
        for &agent in CodingAgent::all() {
            let (rows, _) = agent.composer_minimum();
            assert!(rows <= 14, "{} needs {rows} rows", agent.name());
        }
    }

    fn window(ordinal: i64, height: i64, left: &[&str], right: &[&str]) -> WindowOccupancy {
        WindowOccupancy {
            ordinal,
            window_id: format!("@{ordinal}"),
            window_name: fleet_window_name(3, ordinal),
            height,
            left: left.iter().map(|pane| (*pane).into()).collect(),
            right: right.iter().map(|pane| (*pane).into()).collect(),
            director_pane: (ordinal == 0).then(|| "director".into()),
            shared: false,
        }
    }

    #[test]
    fn admission_uses_the_backend_chrome_and_caps_stack_size() {
        let existing = ["a", "b", "c", "d", "e", "f", "g", "h"];
        for (mux, height, count, expected) in [
            (Tmux, 29, 1, false),
            (Tmux, 30, 1, true),
            (Herdr, 31, 1, false),
            (Herdr, 32, 1, true),
            (Tmux, 150, 7, true),
            (Tmux, 150, 8, false),
            (Herdr, 150, 7, true),
            (Herdr, 150, 8, false),
        ] {
            let director = window(0, height, &["director"], &existing[..count]);
            let selected = choose_slot(3, [Ok(director)].into_iter(), 0, mux).unwrap();
            assert_eq!(
                matches!(selected, SlotChoice::Existing { side: Right, .. }),
                expected,
                "{mux:?}, {height} rows, {count} existing panes"
            );
        }
    }

    #[test]
    fn overflow_balances_refills_and_opens_a_right_column_beside_a_singleton() {
        let director = window(0, 50, &["director"], &["p", "q", "r"]);
        for mux in [Tmux, Herdr] {
            for (label, height, left, right, side) in [
                ("B opens right", 50, &["A"][..], &[][..], Some(Right)),
                ("C takes the left tie", 50, &["A"], &["B"], Some(Left)),
                (
                    "D takes the shorter right",
                    50,
                    &["A", "C"],
                    &["B"],
                    Some(Right),
                ),
                ("E refills the left", 50, &["A"], &["B", "D"], Some(Left)),
                ("F refills the sole stack", 50, &["B", "D"], &[], Some(Left)),
                ("G needs a later window", 50, &["B", "D", "F"], &[], None),
                ("H opens right beside B", 50, &["B"], &[], Some(Right)),
                (
                    "a short singleton admits its first neighbor",
                    10,
                    &["A"],
                    &[],
                    Some(Right),
                ),
            ] {
                let overflow = window(1, height, left, right);
                let windows = [Ok(director.clone()), Ok(overflow.clone())];
                let expected = match side {
                    Some(side) => SlotChoice::Existing {
                        window: overflow,
                        side,
                    },
                    None => SlotChoice::NewWindow {
                        ordinal: 5,
                        window_name: fleet_window_name(3, 5),
                    },
                };
                assert_eq!(
                    choose_slot(3, windows.into_iter(), 4, mux).unwrap(),
                    expected,
                    "{mux:?}: {label}"
                );
            }
        }
    }
}
