use crate::broker;
use crate::broker::MemberKind;
use crate::broker::MemberRecord;
use crate::config::Settings;
use crate::db::with_database_budget;
use crate::error::CafleetError;
use crate::multiplexer::Multiplexer;
use crate::multiplexer::PressKeys;
use crate::time::Deadline;
use rusqlite::Connection;

pub(crate) struct KeyAcknowledgment {
    pub(crate) member_id: i64,
    pub(crate) pane_id: String,
    pub(crate) keys: Vec<String>,
}

fn effect_error(member_id: i64, cause: CafleetError, started: bool) -> CafleetError {
    let diagnostic = if started {
        format!(
            "key delivery to member {member_id} is uncertain; any prefix may have been handled. Inspect the pane before an explicit retry."
        )
    } else {
        format!("keys were not dispatched to member {member_id}.")
    };
    cause.with_diagnostic(diagnostic)
}

pub(crate) fn press_member(
    conn: &mut Connection,
    settings: &Settings,
    member_id: i64,
    keys: &PressKeys,
    deadline: Deadline,
    clock: &dyn crate::time::Clock,
) -> Result<KeyAcknowledgment, CafleetError> {
    deadline
        .remaining_at(clock.now())
        .map_err(|cause| effect_error(member_id, cause, false))?;
    let (member, mux) = with_database_budget(conn, deadline, |conn| {
        let member = broker::active_member(conn, member_id)?;
        let mux = crate::runtime::mux_for_fleet(conn, member.fleet_id, Some(deadline))?;
        Ok((member, mux))
    })
    .map_err(|cause| effect_error(member_id, cause, false))?;
    press_member_with_mux(conn, settings, member, keys, deadline, &*mux, clock)
}

pub(crate) fn press_member_with_mux(
    conn: &mut Connection,
    settings: &Settings,
    member: MemberRecord,
    keys: &PressKeys,
    deadline: Deadline,
    mux: &dyn Multiplexer,
    clock: &dyn crate::time::Clock,
) -> Result<KeyAcknowledgment, CafleetError> {
    let member_id = member.member_id;
    let mut started = false;
    let result = (|| {
        if member.kind == MemberKind::Director {
            return Err(CafleetError::App(
                "cannot press keys in the Director's own pane".into(),
            ));
        }
        let placement = &member.placement;
        let pane_id = placement.mux_pane_id.as_ref().ok_or_else(|| {
            CafleetError::App(format!(
                "member {member_id} has no pane yet (pending placement) — nothing to press."
            ))
        })?;
        let _span = crate::time::DeferTermination::begin()?;
        let locked =
            crate::pane_lock::lock_member_with_reservation(conn, settings, &member, deadline)?
                .ok_or_else(|| {
                    CafleetError::App(format!("member {member_id}'s pane input remained busy"))
                })?;
        mux.validate_key_target(placement, deadline)
            .map_err(|cause| CafleetError::App(cause.to_string()))?;
        deadline.remaining_at(clock.now())?;
        let current = with_database_budget(conn, deadline, |conn| {
            broker::active_member(conn, member_id)
        })?;
        if current.fleet_id != member.fleet_id
            || current.kind != member.kind
            || current.placement != member.placement
        {
            return Err(CafleetError::App(format!(
                "member {member_id} placement changed before key dispatch"
            )));
        }
        locked.pane_lock(&settings.database_url)?;
        deadline.remaining_at(clock.now())?;
        mux.send_keys(pane_id, keys, deadline).map_err(|cause| {
            started = cause.submission_started();
            CafleetError::App(cause.to_string())
        })?;
        Ok(KeyAcknowledgment {
            keys: keys.canonical(),
            member_id,
            pane_id: pane_id.clone(),
        })
    })();
    result.map_err(|cause| effect_error(member_id, cause, started))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::multiplexer::{CommandRunner, RunError, multiplexer_for_server};
    use crate::pane_lock::PaneLock;
    use crate::runtime::test_support::Fixture;
    use crate::time::test_support::TestClock;
    use nix::sys::signal::{SigSet, Signal};
    use std::cell::Cell;
    use std::path::Path;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        Director,
        Busy,
        Moved,
        Expired,
        Prelaunch,
        Started,
        Success,
    }

    struct Probe {
        case: Case,
        database: String,
        member: MemberRecord,
        clock: TestClock,
        validated: Cell<bool>,
        sends: Cell<usize>,
    }

    impl CommandRunner for Probe {
        fn binary_exists(&self, name: &str) -> bool {
            name == "tmux"
        }

        fn run(&self, _: &[String]) -> Result<String, RunError> {
            panic!("press requires a deadline")
        }

        fn run_for(&self, args: &[String], timeout: Duration) -> Result<String, RunError> {
            let case = self.case;
            assert!(
                !timeout.is_zero() && timeout <= Duration::from_secs(5),
                "{case:?}"
            );
            let competing = PaneLock::try_acquire(&self.database, &self.member.placement).unwrap();
            assert!(competing.is_none(), "{case:?}: {args:?}");
            let mask = SigSet::thread_get_mask().unwrap();
            for signal in [Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP] {
                assert!(
                    mask.contains(signal),
                    "{case:?}: {signal:?} during {args:?}"
                );
            }
            match args[3].as_str() {
                "display-message" => {
                    self.validated.set(true);
                    if case == Case::Moved {
                        let conn = crate::db::connect(&self.database).unwrap();
                        let changed = conn.execute(
                            "UPDATE member_placements SET coding_agent='claude' WHERE member_id=?1",
                            [self.member.member_id],
                        ).unwrap();
                        assert_eq!(changed, 1, "{case:?}");
                    } else if case == Case::Expired {
                        self.clock.advance(Duration::from_secs(5));
                    }
                    Ok("%2|@1|main\n".into())
                }
                "send-keys" => {
                    assert!(self.validated.get(), "{case:?}");
                    assert_eq!(&args[3..], ["send-keys", "-t", "%2", "Tab"], "{case:?}");
                    self.sends.set(self.sends.get() + 1);
                    match case {
                        Case::Prelaunch => Err(RunError::NotStarted("prelaunch refusal".into())),
                        Case::Started => Err(RunError::Failed {
                            stderr: "can't find pane: %2".into(),
                        }),
                        Case::Success => Ok(String::new()),
                        _ => panic!("{case:?} must refuse before dispatch"),
                    }
                }
                _ => panic!("{case:?}: unexpected command {args:?}"),
            }
        }
    }

    #[test]
    fn press_holds_the_pane_lock_and_defers_termination_only_during_dispatch() {
        use Case::*;
        for (case, sends, detail) in [
            (Director, 0, "Director's own pane"),
            (Busy, 0, "pane input remained busy"),
            (Moved, 0, "placement changed before key dispatch"),
            (Expired, 0, "operation exceeded its deadline"),
            (Prelaunch, 1, "prelaunch refusal"),
            (Started, 1, "can't find pane"),
            (Success, 1, ""),
        ] {
            let mut fixture = Fixture::new();
            let settings = Settings::for_database(Path::new(fixture.conn.path().unwrap()));
            let id = if case == Director {
                fixture.run.director_member_id
            } else {
                fixture.run.member_id
            };
            let member = broker::active_member(&fixture.conn, id).unwrap();
            let before = broker::runtime::get_run(&fixture.conn, fixture.run.run_id).unwrap();
            let database = &settings.database_url;
            let held = (case == Busy).then(|| {
                PaneLock::try_acquire(database, &member.placement)
                    .unwrap()
                    .unwrap()
            });
            let start = Instant::now();
            let probe = Rc::new(Probe {
                case,
                database: database.clone(),
                member,
                clock: TestClock::starting_at(start),
                validated: Cell::new(false),
                sends: Cell::new(0),
            });
            let mux =
                multiplexer_for_server("tmux", "/owned/tmux-fixture.sock", probe.clone()).unwrap();
            let budget = if case == Busy { 1100 } else { 5000 };
            let mask = SigSet::thread_get_mask().unwrap();
            let result = press_member_with_mux(
                &mut fixture.conn,
                &settings,
                probe.member.clone(),
                &PressKeys::parse(&["tAb".into()]).unwrap(),
                Deadline::until(start + Duration::from_millis(budget)),
                &*mux,
                &probe.clock,
            );
            assert_eq!(SigSet::thread_get_mask().unwrap(), mask, "{case:?}");
            drop(held);
            PaneLock::acquire_released(database, &probe.member.placement)
                .unwrap()
                .expect("pane lock released");
            assert_eq!(
                probe.validated.get(),
                !matches!(case, Director | Busy),
                "{case:?}"
            );
            assert_eq!(probe.sends.get(), sends, "{case:?}");
            if case == Success {
                let ack = result.unwrap();
                assert_eq!(ack.member_id, id, "{case:?}");
                assert_eq!(ack.pane_id, "%2", "{case:?}");
            } else {
                let Err(error) = result else {
                    panic!("{case:?} was accepted")
                };
                let text = error.message();
                assert!(text.contains(detail), "{case:?}: {text}");
                let effect = if case == Started {
                    format!(
                        "key delivery to member {id} is uncertain; any prefix may have been handled. Inspect the pane before an explicit retry."
                    )
                } else {
                    format!("keys were not dispatched to member {id}.")
                };
                assert!(text.ends_with(&effect), "{case:?}: {text}");
            }
            let after = broker::runtime::get_run(&fixture.conn, fixture.run.run_id).unwrap();
            assert_eq!(after, before, "{case:?}");
            let receipts: i64 = fixture
                .conn
                .query_row("SELECT COUNT(*) FROM member_input_operations", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(receipts, 0, "{case:?}");
        }
    }
}
