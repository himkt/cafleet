use crate::broker::stored_enum;
use crate::coding_agent::CodingAgent;
use crate::error::CafleetError;
use crate::multiplexer::MuxBackend;

/// The slot floor reserves room for a member even when its editor needs fewer rows.
pub(crate) const DEFAULT_MIN_ROWS: i64 = 14;
pub(crate) const MAX_PANES_PER_COLUMN: i64 = 8;

stored_enum!(ColumnSide, "member_placements.column_side", { Left => "left", Right => "right" });

/// The rows a pane's border or separator takes on `multiplexer`.
fn pane_chrome_rows(multiplexer: MuxBackend) -> i64 {
    match multiplexer {
        MuxBackend::Tmux => 1,
        MuxBackend::Herdr => 2,
    }
}

/// The larger of the slot floor and measured editor minimum, plus the pane chrome.
fn slot_rows_for_minimum(minimum: Option<(u16, u16)>, multiplexer: MuxBackend) -> i64 {
    let minimum = minimum.map_or(DEFAULT_MIN_ROWS, |(min_rows, _)| i64::from(min_rows));
    DEFAULT_MIN_ROWS.max(minimum) + pane_chrome_rows(multiplexer)
}

/// One concrete member pane of a column and the backend it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ColumnMember {
    pub(crate) pane: String,
    pub(crate) backend: CodingAgent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowOccupancy {
    pub(crate) ordinal: i64,
    pub(crate) window_id: String,
    pub(crate) window_name: String,
    pub(crate) height: i64,
    pub(crate) left: Vec<ColumnMember>,
    pub(crate) right: Vec<ColumnMember>,
    pub(crate) director_pane: Option<String>,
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

/// Whether a column `height` rows high holding `members` admits one more member of `creating`:
/// at most [`MAX_PANES_PER_COLUMN`] panes, each keeping the largest slot among them.
fn admits(
    height: i64,
    members: &[ColumnMember],
    minimum: &impl Fn(CodingAgent) -> Option<(u16, u16)>,
    creating: CodingAgent,
    multiplexer: MuxBackend,
) -> bool {
    let count = i64::try_from(members.len()).expect("a column's member count fits i64") + 1;
    let largest = members
        .iter()
        .map(|member| slot_rows_for_minimum(minimum(member.backend), multiplexer))
        .chain(std::iter::once(slot_rows_for_minimum(
            minimum(creating),
            multiplexer,
        )))
        .max()
        .expect("the creating member has a slot");
    count <= MAX_PANES_PER_COLUMN && height.div_euclid(count) >= largest
}

pub(crate) fn choose_slot(
    fleet_id: i64,
    windows: impl Iterator<Item = Result<WindowOccupancy, CafleetError>>,
    last_window_ordinal: i64,
    creating: CodingAgent,
    multiplexer: MuxBackend,
) -> Result<SlotChoice, CafleetError> {
    choose_slot_with_minimum(
        fleet_id,
        windows,
        last_window_ordinal,
        CodingAgent::composer_minimum,
        creating,
        multiplexer,
    )
}

fn choose_slot_with_minimum(
    fleet_id: i64,
    mut windows: impl Iterator<Item = Result<WindowOccupancy, CafleetError>>,
    last_window_ordinal: i64,
    minimum: impl Fn(CodingAgent) -> Option<(u16, u16)>,
    creating: CodingAgent,
    multiplexer: MuxBackend,
) -> Result<SlotChoice, CafleetError> {
    let mut window = windows
        .next()
        .expect("slot selection requires a Director window")?;
    assert_eq!(
        window.ordinal, 0,
        "slot selection starts at the Director window"
    );
    loop {
        let fits = |members: &[ColumnMember]| {
            (window.ordinal > 0 && members.is_empty())
                || admits(window.height, members, &minimum, creating, multiplexer)
        };
        if window.ordinal > 0 && fits(&window.left) {
            return Ok(SlotChoice::Existing {
                window,
                side: ColumnSide::Left,
            });
        }
        if fits(&window.right) {
            return Ok(SlotChoice::Existing {
                window,
                side: ColumnSide::Right,
            });
        }
        let Some(next) = windows.next() else { break };
        let next = next?;
        assert!(
            next.ordinal > window.ordinal,
            "window ordinals are strictly ascending"
        );
        window = next;
    }
    let ordinal = last_window_ordinal + 1;
    Ok(SlotChoice::NewWindow {
        ordinal,
        window_name: fleet_window_name(fleet_id, ordinal),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use CodingAgent::{Claude, Codex};
    use MuxBackend::{Herdr, Tmux};

    fn member(backend: CodingAgent) -> ColumnMember {
        ColumnMember {
            pane: "p".into(),
            backend,
        }
    }

    #[test]
    fn admission_caps_pane_count_and_reserves_the_largest_slot_with_chrome() {
        let minimum = |agent| Some((if agent == Codex { 20 } else { 10 }, 18));
        let cases = [
            ("last pane", 7, Claude, Claude, Tmux, 150, true),
            ("full column", 8, Claude, Claude, Tmux, 150, false),
            ("tmux short", 1, Claude, Claude, Tmux, 29, false),
            ("tmux floor", 1, Claude, Claude, Tmux, 30, true),
            ("herdr short", 1, Claude, Claude, Herdr, 31, false),
            ("herdr floor", 1, Claude, Claude, Herdr, 32, true),
            ("larger incoming", 1, Claude, Codex, Tmux, 41, false),
            ("larger resident", 1, Codex, Claude, Tmux, 41, false),
            ("exact fit", 1, Codex, Claude, Tmux, 42, true),
        ];
        for (name, count, resident, creating, mux, height, expected) in cases {
            let members = vec![member(resident); count];
            assert_eq!(
                admits(height, &members, &minimum, creating, mux),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn a_short_overflow_accepts_the_first_member_in_its_empty_column() {
        let window = |ordinal, left| WindowOccupancy {
            ordinal,
            window_id: format!("@{ordinal}"),
            window_name: fleet_window_name(3, ordinal),
            height: 10,
            left,
            right: vec![],
            director_pane: (ordinal == 0).then(|| "%0".into()),
        };
        let overflow = window(1, vec![member(Claude)]);
        let windows = [Ok(window(0, vec![])), Ok(overflow.clone())];
        assert_eq!(
            choose_slot(3, windows.into_iter(), 1, Claude, Herdr).unwrap(),
            SlotChoice::Existing {
                window: overflow,
                side: ColumnSide::Right
            }
        );
    }
}
