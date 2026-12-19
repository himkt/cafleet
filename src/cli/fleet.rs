use crate::broker;
use crate::broker::DeletedFleet;
use crate::broker::DeletedMember;
use crate::broker::MemberRecord;
use crate::broker::PLACEMENT_COLUMNS;
use crate::broker::Placement;
use crate::broker::fleets::RegistrationFailure;
use crate::broker::members::NewPlacement;
use crate::broker::members::PlacementPane;
use crate::broker::members::active_member;
use crate::cli::emit;
use crate::coding_agent::CodingAgent;
use crate::config::Settings;
use crate::db::with_database_budget;
use crate::error::CafleetError;
use crate::multiplexer::CommandRunner;
use crate::multiplexer::Multiplexer;
use crate::multiplexer::MultiplexerContext;
use crate::multiplexer::MuxBackend;
use crate::multiplexer::layout::fleet_window_name;
use crate::output::format_fleet_delete;
use crate::output::format_fleet_list;
use crate::output::format_fleet_show;
use crate::pane_lock::PaneLock;
use crate::pane_lock::lock_deletion;
use crate::pane_lock::lock_path;
use crate::runtime::director_session::Session;
use crate::runtime::registration;
use crate::time::Deadline;
use clap::Subcommand;
use rusqlite::Connection;
use serde_json::Value;
use std::path::PathBuf;
use std::rc::Rc;

#[derive(Subcommand)]
pub(crate) enum FleetCommand {
    /// Register the calling Director in a new fleet.
    Create {
        /// Fleet name.
        #[arg(long)]
        name: String,
        /// Director's coding agent.
        #[arg(long = "coding-agent", value_enum)]
        coding_agent: CodingAgent,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
    /// List non-deleted fleets.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Show one fleet.
    Show {
        #[arg(value_name = "FLEET_ID")]
        fleet_id: i64,
        #[arg(long)]
        json: bool,
    },
    /// End a fleet's ordinary members, then deregister the fleet.
    Delete {
        #[arg(value_name = "FLEET_ID")]
        fleet_id: i64,
        #[arg(long)]
        json: bool,
    },
}

pub(crate) fn run(
    conn: &mut Connection,
    settings: &Settings,
    command: FleetCommand,
    deadline: crate::time::Deadline,
) -> Result<(), CafleetError> {
    match command {
        FleetCommand::Create { .. } => unreachable!("fleet create uses the registration channel"),
        FleetCommand::List { json } => {
            let fleets = broker::list_fleets(conn)?;
            emit(
                json,
                || {
                    Value::Array(
                        fleets
                            .iter()
                            .map(crate::output::json::fleet_summary)
                            .collect(),
                    )
                },
                || format_fleet_list(&fleets),
            )
        }
        FleetCommand::Show { fleet_id, json } => {
            let fleet = broker::require_fleet(conn, fleet_id)?;
            emit(
                json,
                || crate::output::json::fleet(&fleet),
                || format_fleet_show(&fleet),
            )
        }
        FleetCommand::Delete { fleet_id, json } => {
            let result = crate::cli::fleet::delete_fleet(conn, settings, fleet_id, deadline)?;
            emit(
                json,
                || crate::output::json::deleted_fleet(&result),
                || format_fleet_delete(&result),
            )
        }
    }
}

fn pane_context_text(context: Option<&MultiplexerContext>) -> String {
    match context {
        Some(context) => format!(
            "session={:?} window_id={:?} pane_id={:?}",
            context.session, context.window_id, context.pane_id
        ),
        None => "none".into(),
    }
}

pub(crate) fn register_director(
    conn: &mut Connection,
    name: &str,
    session: &Session,
    runner: Rc<dyn CommandRunner>,
    deadline: Deadline,
    verify: impl Fn(&Connection) -> crate::error::Result<()>,
) -> Result<Vec<u8>, RegistrationFailure> {
    use RegistrationFailure::{Reconcile, RolledBack};

    deadline.remaining().map_err(RolledBack)?;
    let backend = MuxBackend::parse(&session.backend).map_err(|error| RolledBack(error.into()))?;
    let mux = backend
        .for_server(&session.server, runner)
        .bounded(deadline);
    mux.ensure_available()
        .map_err(|error| RolledBack(error.into()))?;
    let context = &session.context;
    let pane = &context.pane_id;
    let mut attempted_fleet_id = None;
    let mut reconcile = false;
    let result = with_database_budget(conn, deadline, |conn| {
        let result = broker::register_fleet(
            conn,
            name,
            |tx, fleet_id| {
                verify(tx)?;
                let window_name = fleet_window_name(fleet_id, 0);
                deadline.remaining()?;
                attempted_fleet_id = Some(fleet_id);
                mux.rename_window(&context.window_id, &window_name)?;
                let actual_name = mux.window_name(&context.window_id)?;
                if actual_name != window_name {
                    return Err(CafleetError::App(format!(
                        "Director window name verification failed: expected {window_name:?}, found {actual_name:?}"
                    )));
                }
                let actual_context = mux.pane_context(pane)?;
                if actual_context.as_ref() != Some(context) {
                    return Err(CafleetError::App(format!(
                        "Director pane context changed during window naming: expected {}, found {}",
                        pane_context_text(Some(context)),
                        pane_context_text(actual_context.as_ref())
                    )));
                }
                deadline.remaining()?;
                session.insert_bound(tx, fleet_id)?;
                Ok(NewPlacement::director(
                    backend.name().into(),
                    context.session.clone(),
                    session.agent.name().into(),
                    session.server.clone(),
                    PlacementPane {
                        mux_window_id: context.window_id.clone(),
                        mux_window_name: window_name,
                        mux_pane_id: context.pane_id.clone(),
                    },
                ))
            },
            |tx, created| {
                let reply = registration::success(&created)?;
                deadline.remaining()?;
                verify(tx)?;
                Ok(reply)
            },
        );
        reconcile = !matches!(&result, Err(RolledBack(_)));
        result.map_err(RegistrationFailure::into_error)
    });
    let result = result.map_err(|error| {
        let Some(fleet_id) = attempted_fleet_id else {
            return error;
        };
        let inspection = match backend {
            MuxBackend::Tmux => format!(
                "tmux -S {:?} display-message -p -t {:?} '#{{window_id}}|#{{window_name}}'",
                session.server, context.window_id
            ),
            MuxBackend::Herdr => format!(
                "herdr --session {:?} tab get {:?}",
                session.server, context.window_id
            ),
        };
        error.with_diagnostic(format!(
            "fleet create naming attempt: fleet_id={fleet_id} backend={} server={:?} window_id={:?} pane_id={:?} requested_name={:?}; the terminal name may have changed. Inspect 'cafleet fleet list' and `{inspection}`. The attempted fleet ID can be reused after rollback.",
            backend.name(),
            session.server,
            context.window_id,
            context.pane_id,
            fleet_window_name(fleet_id, 0)
        ))
    });
    if reconcile {
        result.map_err(Reconcile)
    } else {
        result.map_err(RolledBack)
    }
}

#[derive(PartialEq, Eq)]
pub(crate) struct DeletionPlacement {
    member_id: i64,
    placement: Placement,
    path: PathBuf,
    run_identity: Option<serde_json::Value>,
}

pub(crate) fn deletion_placements(
    conn: &Connection,
    settings: &Settings,
    fleet_id: i64,
) -> Result<Vec<DeletionPlacement>, CafleetError> {
    let mut statement = conn.prepare(&format!(
        "SELECT m.member_id, {PLACEMENT_COLUMNS}
             FROM members m JOIN member_placements p ON p.member_id=m.member_id
             WHERE m.fleet_id=?1 AND m.status='active' AND p.mux_pane_id IS NOT NULL"
    ))?;
    let rows = statement.query_map([fleet_id], |row| {
        Ok((row.get::<_, i64>(0)?, Placement::from_row(row, 1)?))
    })?;
    let mut placements = Vec::new();
    for row in rows {
        let (member_id, placement) = row?;
        let path = lock_path(&settings.database_url, &placement)
            .map_err(crate::pane_lock::member_pane_input_error(member_id))?;
        let run_identity = crate::broker::runtime::member_runtime(conn, member_id)?
            .map(|runtime| crate::runtime::stable_run_identity(&runtime.run));
        placements.push(DeletionPlacement {
            member_id,
            placement,
            path,
            run_identity,
        });
    }
    placements
        .sort_by(|left, right| (&left.path, left.member_id).cmp(&(&right.path, right.member_id)));
    Ok(placements)
}

pub(crate) const PENDING_PANE_STATUS: &str = "(pending — no pane)";

pub(crate) trait DeletionHost {
    fn recover(
        &mut self,
        conn: &mut Connection,
        settings: &Settings,
        expected_run: &crate::broker::runtime::RunRecord,
        expected_placement: &Placement,
        held: &PaneLock,
        deadline: Deadline,
    ) -> Result<crate::runtime::RecoveryCompletion, CafleetError> {
        crate::runtime::recover_member_under_pane_lock(
            conn,
            settings,
            expected_run,
            expected_placement,
            deadline.instant(),
            held,
        )
    }
    fn shutdown(
        &mut self,
        conn: &mut Connection,
        run: &crate::broker::runtime::RunRecord,
        deadline: Deadline,
    ) -> Result<crate::runtime::ShutdownOutcome, CafleetError> {
        crate::runtime::request_shutdown(conn, run, deadline.instant(), &crate::time::SystemClock)
    }
    fn close_pane(&mut self, placement: &Placement, deadline: Deadline)
    -> Result<(), CafleetError>;
    /// Restores the layout after the preceding `close_pane`.
    fn restore_layout(&mut self) -> Result<(), CafleetError>;
}

pub(crate) struct MultiplexerDeletionHost<M> {
    mux: M,
    closing: Option<(Box<dyn Multiplexer>, String)>,
}

impl<M: std::ops::Deref<Target: Multiplexer>> MultiplexerDeletionHost<M> {
    pub(crate) fn new(mux: M) -> Self {
        Self { mux, closing: None }
    }
}

impl<M: std::ops::Deref<Target: Multiplexer>> DeletionHost for MultiplexerDeletionHost<M> {
    fn close_pane(
        &mut self,
        placement: &Placement,
        deadline: Deadline,
    ) -> Result<(), CafleetError> {
        let pane = placement
            .mux_pane_id
            .as_deref()
            .expect("deletion target has a concrete pane");
        let window = placement.concrete_window_id();
        let mux = self.mux.bounded(deadline);
        mux.close_pane(pane)?;
        self.closing = Some((mux, window.to_owned()));
        Ok(())
    }

    fn restore_layout(&mut self) -> Result<(), CafleetError> {
        let (mux, window) = self
            .closing
            .take()
            .expect("layout restoration follows a pane close");
        Ok(mux.restore_after_close(&window)?)
    }
}

struct NativeFleetDeletionHost {
    /// Read before deletion removes the placement rows; its error surfaces only when a pane
    /// actually needs the multiplexer.
    director: Result<Placement, CafleetError>,
    host: Option<MultiplexerDeletionHost<Box<dyn Multiplexer>>>,
}

impl NativeFleetDeletionHost {
    fn host(&mut self) -> Result<&mut MultiplexerDeletionHost<Box<dyn Multiplexer>>, CafleetError> {
        if self.host.is_none() {
            let director = self.director.as_ref().map_err(Clone::clone)?;
            let mux = crate::runtime::mux_for_placement(director, None)?;
            self.host = Some(MultiplexerDeletionHost::new(mux));
        }
        Ok(self
            .host
            .as_mut()
            .expect("the multiplexer was resolved above"))
    }
}

impl DeletionHost for NativeFleetDeletionHost {
    fn close_pane(
        &mut self,
        placement: &Placement,
        deadline: Deadline,
    ) -> Result<(), CafleetError> {
        self.host()?.close_pane(placement, deadline)
    }

    fn restore_layout(&mut self) -> Result<(), CafleetError> {
        self.host()?.restore_layout()
    }
}

pub(crate) fn member_deletion_matches(expected: &MemberRecord, current: &MemberRecord) -> bool {
    expected.member_id == current.member_id
        && expected.fleet_id == current.fleet_id
        && expected.kind == current.kind
        && expected.placement == current.placement
        && expected
            .runtime
            .as_ref()
            .map(|runtime| crate::runtime::stable_run_identity(&runtime.run))
            == current
                .runtime
                .as_ref()
                .map(|runtime| crate::runtime::stable_run_identity(&runtime.run))
}

fn revalidate_member(
    conn: &Connection,
    expected: &MemberRecord,
    stage: &str,
) -> Result<(), CafleetError> {
    if member_deletion_matches(expected, &active_member(conn, expected.member_id)?) {
        Ok(())
    } else {
        Err(CafleetError::App(format!(
            "member placement or runtime ownership changed {stage}"
        )))
    }
}

/// `scope` revalidates the caller's wider deletion state, such as a fleet's
/// placement set, before each irreversible step up to the pane close. The caller holds the
/// fleet layout lock for the whole call.
#[allow(clippy::too_many_arguments)]
pub(crate) fn end_member(
    conn: &mut Connection,
    settings: &Settings,
    snapshot: &mut MemberRecord,
    held: &PaneLock,
    _layout: &crate::pane_lock::LayoutLock,
    host: &mut impl DeletionHost,
    deadline: Deadline,
    scope: &mut dyn FnMut(&Connection) -> Result<(), CafleetError>,
) -> Result<String, CafleetError> {
    use crate::broker::runtime::CleanupState;
    let member_id = snapshot.member_id;
    let placement = snapshot.placement.clone();
    let pane_id = placement
        .mux_pane_id
        .clone()
        .expect("an ended member has a concrete pane");
    with_database_budget(conn, deadline, |conn| {
        revalidate_member(conn, snapshot, "before cleanup")?;
        scope(conn)?;
        if let Some(runtime) = crate::broker::runtime::member_runtime(conn, member_id)?
            && !runtime.run.status.terminal()
            && runtime.run.owner_process().is_alive()?
        {
            let outcome = host.shutdown(conn, &runtime.run, deadline)?;
            if outcome.cleanup_state != CleanupState::Complete {
                return Err(CafleetError::App(format!(
                    "member {member_id} child cleanup remains unconfirmed: {}; inspect with cafleet doctor",
                    outcome.diagnostics.join("; ")
                )));
            }
        }
        if let Some(expected) = snapshot.runtime.as_ref().map(|runtime| runtime.run.clone()) {
            scope(conn)?;
            let current = crate::broker::runtime::get_run(conn, expected.run_id)?;
            if crate::runtime::stable_run_identity(&current)
                != crate::runtime::stable_run_identity(&expected)
            {
                return Err(CafleetError::App(
                    "member runtime ownership changed during cleanup".into(),
                ));
            }
            deadline.remaining()?;
            let completion = host.recover(conn, settings, &current, &placement, held, deadline)?;
            crate::runtime::validate_recovery_completion(&expected, &completion)?;
            if !matches!(
                completion.report.outcome,
                crate::runtime::RecoveryOutcome::Recovered
            ) {
                return Err(CafleetError::App(
                    "member recovery remains incomplete; inspect with cafleet doctor".into(),
                ));
            }
            snapshot.runtime.as_mut().expect("captured runtime").run = completion.run;
        }
        revalidate_member(conn, snapshot, "before pane close")?;
        scope(conn)
    })?;
    deadline.remaining()?;
    host.close_pane(&placement, deadline).map_err(|error| {
        CafleetError::App(format!(
            "pane {pane_id} could not be closed: {}. Verify with 'cafleet doctor'.",
            error.message()
        ))
    })?;
    crate::db::complete_database_budget(conn, deadline, |conn| {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        revalidate_member(&tx, snapshot, "after pane close")?;
        let changed = crate::broker::members::deregister_member_rows(&tx, member_id)?;
        assert!(
            changed,
            "the input-locked member stays active until deregistration"
        );
        tx.commit().map_err(crate::error::CafleetError::from)
    })
    .map_err(|error| {
        CafleetError::App(format!(
            "pane {pane_id} was closed, but deregister failed: {}",
            error.message()
        ))
    })?;
    if let Err(error) = host.restore_layout() {
        eprintln!(
            "Member {member_id} was deregistered; optional layout restoration failed: {}",
            error.message()
        );
    }
    Ok(format!("{pane_id} (killed)"))
}

/// Acquires the fleet layout lock for a deletion of `subject` ("member" or "fleet"), moving the
/// deletion deadline later by the wait.
pub(crate) fn acquire_deletion_layout(
    settings: &Settings,
    fleet_id: i64,
    deadline: Deadline,
    layout_wait: std::time::Duration,
    subject: &str,
) -> Result<(crate::pane_lock::LayoutLock, Deadline), CafleetError> {
    let started = std::time::Instant::now();
    let lock = crate::pane_lock::LayoutLock::acquire_within(
        &settings.database_url,
        fleet_id,
        Deadline::until(started + layout_wait),
    )?
    .ok_or_else(|| {
        CafleetError::App(format!(
            "fleet {fleet_id} pane layout remained busy for 60 seconds; {subject} was not deleted."
        ))
    })?;
    Ok((
        lock,
        Deadline::until(deadline.instant() + started.elapsed()),
    ))
}

pub(crate) fn delete_fleet(
    conn: &mut Connection,
    settings: &Settings,
    fleet_id: i64,
    deadline: Deadline,
) -> Result<DeletedFleet, CafleetError> {
    delete_fleet_with_host(
        conn,
        settings,
        fleet_id,
        deadline,
        &mut NativeFleetDeletionHost {
            director: broker::director_placement(conn, fleet_id),
            host: None,
        },
    )
}

pub(crate) fn delete_fleet_with_host(
    conn: &mut Connection,
    settings: &Settings,
    fleet_id: i64,
    deadline: Deadline,
    host: &mut impl DeletionHost,
) -> Result<DeletedFleet, CafleetError> {
    delete_fleet_with_layout_wait(
        conn,
        settings,
        fleet_id,
        deadline,
        crate::pane_lock::LAYOUT_LOCK_WAIT,
        host,
    )
}

pub(crate) fn delete_fleet_with_layout_wait(
    conn: &mut Connection,
    settings: &Settings,
    fleet_id: i64,
    deadline: Deadline,
    layout_wait: std::time::Duration,
    host: &mut impl DeletionHost,
) -> Result<DeletedFleet, CafleetError> {
    with_database_budget(conn, deadline, |conn| {
        crate::broker::require_fleet(conn, fleet_id)?;
        Ok(())
    })?;
    let changed_error = || {
        CafleetError::App(format!(
            "fleet {fleet_id} placement or runtime ownership changed during cleanup; fleet was not deleted."
        ))
    };
    let mut locked = lock_deletion(
        conn,
        settings,
        deadline,
        |conn| {
            let snapshot = deletion_placements(conn, settings, fleet_id)?;
            let targets = snapshot
                .iter()
                .map(|target| (target.member_id, target.placement.clone()))
                .collect();
            Ok((snapshot, targets))
        },
        |conn, snapshot| {
            if deletion_placements(conn, settings, fleet_id)? != *snapshot {
                return Ok(None);
            }
            let mut members = Vec::new();
            for target in snapshot {
                let member = active_member(conn, target.member_id)?;
                if member.kind != crate::broker::MemberKind::Director {
                    members.push(member);
                }
            }
            Ok(Some(members))
        },
        |member| {
            CafleetError::App(format!(
                "fleet {fleet_id} pane input remained busy for 5 seconds at member {member}; fleet was not deleted."
            ))
        },
    )?;
    let (layout, deadline) =
        acquire_deletion_layout(settings, fleet_id, deadline, layout_wait, "fleet")?;
    let mut remaining = std::mem::take(&mut locked.snapshot);
    let mut members = std::mem::take(&mut locked.value);
    let mut ended = Vec::new();
    for member in &mut members {
        let member_id = member.member_id;
        let placement = member.placement.clone();
        let held = locked.pane_lock(&settings.database_url, &placement)?;
        let mut scope_changed = false;
        let mut scope = |conn: &Connection| {
            if same_placements(&deletion_placements(conn, settings, fleet_id)?, &remaining) {
                Ok(())
            } else {
                scope_changed = true;
                Err(changed_error())
            }
        };
        match end_member(
            conn, settings, member, held, &layout, host, deadline, &mut scope,
        ) {
            Ok(pane_status) => {
                ended.push(DeletedMember {
                    member_id,
                    pane_status,
                });
                remaining.retain(|target| target.member_id != member_id);
            }
            Err(error) if scope_changed => return Err(error),
            Err(error) => return Err(member_not_ended(fleet_id, member_id, &error, &ended)),
        }
    }
    let (deregistered_count, unplaced) = with_database_budget(conn, deadline, |conn| {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if !same_placements(&deletion_placements(&tx, settings, fleet_id)?, &remaining) {
            return Err(changed_error());
        }
        let unplaced = unplaced_member_outcomes(&tx, fleet_id)?;
        let deregistered_count = crate::broker::fleets::delete_fleet_rows(&tx, fleet_id)?;
        deadline.remaining()?;
        tx.commit()?;
        Ok((deregistered_count, unplaced))
    })?;
    drop(layout);
    drop(locked);
    let deregistered_count = deregistered_count + ended.len();
    ended.extend(unplaced);
    ended.sort_by_key(|member| member.member_id);
    Ok(DeletedFleet {
        fleet_id,
        deregistered_count,
        members: ended,
    })
}

fn same_placements(current: &[DeletionPlacement], expected: &[DeletionPlacement]) -> bool {
    current.len() == expected.len()
        && current.iter().zip(expected).all(|(current, expected)| {
            current.member_id == expected.member_id && current.placement == expected.placement
        })
}

fn member_not_ended(
    fleet_id: i64,
    member_id: i64,
    cause: &CafleetError,
    ended: &[DeletedMember],
) -> CafleetError {
    let ended = if ended.is_empty() {
        "none".to_owned()
    } else {
        ended
            .iter()
            .map(|member| member.member_id.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    CafleetError::App(format!(
        "fleet {fleet_id} was not deleted: member {member_id}: {}. Members already deleted: {ended}.",
        cause.message().trim_end_matches('.')
    ))
}

fn unplaced_member_outcomes(
    conn: &Connection,
    fleet_id: i64,
) -> Result<Vec<DeletedMember>, CafleetError> {
    let mut statement = conn.prepare(
        "SELECT m.member_id
             FROM members m JOIN member_placements p ON p.member_id=m.member_id
             WHERE m.fleet_id=?1 AND m.status='active' AND p.mux_pane_id IS NULL
               AND m.member_id IS NOT (SELECT director_member_id FROM fleets WHERE fleet_id=?1)",
    )?;
    let rows = statement.query_map([fleet_id], |row| {
        Ok(DeletedMember {
            member_id: row.get(0)?,
            pane_status: PENDING_PANE_STATUS.to_owned(),
        })
    })?;
    rows.collect::<Result<_, _>>()
        .map_err(crate::error::CafleetError::from)
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::time::Duration;
    use std::time::Instant;

    use rusqlite::Connection;

    use crate::broker::DeletedFleet;
    use crate::broker::Placement;
    use crate::broker::runtime as storage;
    use crate::broker::runtime::RunRecord;
    use crate::config::Settings;
    use crate::error::CafleetError;
    use crate::pane_lock::PaneLock;
    use crate::runtime::ChildExit;
    use crate::runtime::RecoveryCompletion;
    use crate::runtime::ShutdownOutcome;
    use crate::runtime::recover_member_with_held_pane_lock;
    use crate::runtime::recovery::test_support::Case;
    use crate::runtime::recovery::test_support::Host as RecoveryHost;
    use crate::runtime::test_support::Fixture;

    #[derive(Clone, Copy)]
    pub(crate) enum Mutation {
        None,
        AfterShutdown,
        BeforeRecovery,
        AfterRecovery,
        AfterClose,
        OtherPlacement(i64),
    }

    /// `Fleet` ends each run itself and keeps production recovery; `Recovery`
    /// leaves the run for the recovery coordinator and replays it through
    /// `recovery` on the deleting connection.
    enum Mode {
        Fleet,
        Recovery {
            connection: usize,
            host: Box<RecoveryHost>,
        },
    }

    pub(crate) struct Host {
        mode: Mode,
        pub(crate) settings: Settings,
        pub(crate) deadline: Instant,
        pub(crate) run_id: i64,
        pub(crate) mutation: Mutation,
        pub(crate) calls: Vec<&'static str>,
        pub(crate) owners: Vec<(i64, i64)>,
        pub(crate) panes: Vec<Placement>,
        pub(crate) failing_pane: Option<String>,
        pub(crate) restored: usize,
        pub(crate) recovered: Option<RunRecord>,
        pub(crate) runner_gone: bool,
        layout_waited: bool,
    }

    impl Host {
        pub(crate) fn fleet(
            settings: Settings,
            run_id: i64,
            deadline: crate::cli::fleet::Deadline,
        ) -> Self {
            Self::with_mode(Mode::Fleet, settings, run_id, deadline)
        }

        pub(crate) fn recovering(case: &Case, deadline: crate::cli::fleet::Deadline) -> Self {
            let mode = Mode::Recovery {
                connection: std::ptr::from_ref(&case.fixture.conn).addr(),
                host: Box::new(RecoveryHost::new(deadline.instant())),
            };
            Self::with_mode(
                mode,
                case.settings.clone(),
                case.fixture.run.run_id,
                deadline,
            )
        }

        pub(crate) fn recovery(&mut self) -> &mut RecoveryHost {
            match &mut self.mode {
                Mode::Recovery { host, .. } => host,
                Mode::Fleet => panic!("fleet deletion hosts use production recovery"),
            }
        }

        fn with_mode(
            mode: Mode,
            settings: Settings,
            run_id: i64,
            deadline: crate::cli::fleet::Deadline,
        ) -> Self {
            Self {
                mode,
                settings,
                deadline: deadline.instant(),
                run_id,
                mutation: Mutation::None,
                calls: Vec::new(),
                owners: Vec::new(),
                panes: Vec::new(),
                failing_pane: None,
                restored: 0,
                recovered: None,
                runner_gone: false,
                layout_waited: false,
            }
        }

        fn assert_deadline(&mut self, deadline: Instant) {
            if !std::mem::replace(&mut self.layout_waited, true) {
                let extension = deadline.saturating_duration_since(self.deadline);
                assert!(extension < Duration::from_secs(1), "{extension:?}");
                self.deadline = deadline;
                if let Mode::Recovery { host, .. } = &mut self.mode {
                    host.deadline = deadline;
                }
            }
            assert_eq!(deadline, self.deadline);
        }

        fn assert_pane_owned(&self, placement: &Placement) {
            assert!(
                PaneLock::try_acquire(&self.settings.database_url, placement)
                    .unwrap()
                    .is_none()
            );
        }

        fn assert_connection(&self, conn: &Connection) {
            if let Mode::Recovery { connection, .. } = self.mode {
                assert_eq!(std::ptr::from_ref(conn).addr(), connection);
            }
        }

        fn bump_epoch(conn: &Connection, run_id: i64) {
            conn.execute(
                "UPDATE member_runs SET owner_epoch=owner_epoch+1 WHERE run_id=?1",
                [run_id],
            )
            .unwrap();
        }
    }

    impl crate::cli::fleet::DeletionHost for Host {
        fn shutdown(
            &mut self,
            conn: &mut Connection,
            run: &RunRecord,
            deadline: crate::cli::fleet::Deadline,
        ) -> Result<ShutdownOutcome, CafleetError> {
            self.assert_connection(conn);
            self.assert_deadline(deadline.instant());
            let placement = crate::broker::get_member(conn, run.member_id, run.fleet_id)
                .unwrap()
                .unwrap()
                .placement;
            self.assert_pane_owned(&placement);
            self.calls.push("shutdown");
            if self.runner_gone {
                return Err(CafleetError::App(
                    "member runtime: ECONNREFUSED: Connection refused".into(),
                ));
            }
            let native_exit = match self.mode {
                Mode::Fleet => {
                    self.owners.push((run.run_id, run.owner_epoch));
                    self.run_id = run.run_id;
                    conn.execute("UPDATE member_runs SET status='exited',cleanup_state='complete',exit_code=0,ended_at='2026-10-26T13:00:00Z',last_health_at='2026-10-26T13:00:00Z' WHERE run_id=?1", [run.run_id]).unwrap();
                    Some(ChildExit::Code(0))
                }
                Mode::Recovery { .. } => {
                    conn.execute(
                        "UPDATE member_runs SET cleanup_state='complete' WHERE run_id=?1",
                        [run.run_id],
                    )
                    .unwrap();
                    None
                }
            };
            if matches!(self.mutation, Mutation::AfterShutdown) {
                Self::bump_epoch(conn, run.run_id);
            }
            Ok(ShutdownOutcome::complete(native_exit))
        }

        fn recover(
            &mut self,
            conn: &mut Connection,
            settings: &Settings,
            expected_run: &RunRecord,
            expected_placement: &Placement,
            held: &PaneLock,
            deadline: crate::cli::fleet::Deadline,
        ) -> Result<RecoveryCompletion, CafleetError> {
            if matches!(self.mode, Mode::Fleet) {
                return crate::runtime::recover_member_under_pane_lock(
                    conn,
                    settings,
                    expected_run,
                    expected_placement,
                    deadline.instant(),
                    held,
                );
            }
            self.assert_connection(conn);
            self.assert_deadline(deadline.instant());
            self.assert_pane_owned(expected_placement);
            held.validate_binding(&settings.database_url, expected_placement)
                .unwrap();
            self.calls.push("recover");
            if matches!(self.mutation, Mutation::BeforeRecovery) {
                Self::bump_epoch(conn, expected_run.run_id);
            }
            let completion = recover_member_with_held_pane_lock(
                conn,
                settings,
                expected_run,
                expected_placement,
                deadline.instant(),
                held,
                self.recovery(),
            )?;
            assert_eq!(
                completion.run,
                storage::get_run(conn, expected_run.run_id).unwrap()
            );
            self.recovered = Some(completion.run.clone());
            match self.mutation {
                Mutation::AfterRecovery => Self::bump_epoch(conn, expected_run.run_id),
                Mutation::OtherPlacement(member) => {
                    conn.execute(
                        "UPDATE member_placements SET mux_pane_id='%foreign', mux_window_id=COALESCE(mux_window_id, '@1'), mux_window_name=COALESCE(mux_window_name, 'main') WHERE member_id=?1",
                        [member],
                    )
                    .unwrap();
                }
                _ => {}
            }
            Ok(completion)
        }

        fn close_pane(
            &mut self,
            placement: &Placement,
            deadline: crate::cli::fleet::Deadline,
        ) -> Result<(), CafleetError> {
            self.assert_deadline(deadline.instant());
            self.assert_pane_owned(placement);
            self.calls.push("close");
            self.panes.push(placement.clone());
            if self.failing_pane.is_some() && self.failing_pane == placement.mux_pane_id {
                return Err(CafleetError::App("pane vanished".into()));
            }
            if matches!(self.mutation, Mutation::AfterClose) {
                let run_id = match self.mode {
                    Mode::Fleet => self.run_id,
                    Mode::Recovery { .. } => {
                        self.recovered
                            .as_ref()
                            .expect("close follows proven recovery")
                            .run_id
                    }
                };
                Self::bump_epoch(
                    &crate::db::connect(&self.settings.database_url).unwrap(),
                    run_id,
                );
            }
            Ok(())
        }

        fn restore_layout(&mut self) -> Result<(), CafleetError> {
            self.restored += 1;
            Ok(())
        }
    }

    pub(crate) fn fleet_deleted(fixture: &Fixture) -> bool {
        crate::broker::get_fleet(&fixture.conn, fixture.run.fleet_id)
            .unwrap()
            .unwrap()
            .deleted_at
            .is_some()
    }

    pub(crate) fn assert_registry_active(fixture: &Fixture) {
        assert!(!fleet_deleted(fixture));
        assert!(
            crate::broker::get_member(&fixture.conn, fixture.run.member_id, fixture.run.fleet_id)
                .unwrap()
                .is_some()
        );
    }

    pub(crate) struct FixtureDeletionHost;

    impl crate::cli::fleet::DeletionHost for FixtureDeletionHost {
        fn shutdown(
            &mut self,
            _: &mut Connection,
            _: &RunRecord,
            _: crate::cli::fleet::Deadline,
        ) -> Result<ShutdownOutcome, CafleetError> {
            unreachable!("broker fixtures register no member runs")
        }

        fn close_pane(
            &mut self,
            _: &Placement,
            _: crate::cli::fleet::Deadline,
        ) -> Result<(), CafleetError> {
            Ok(())
        }

        fn restore_layout(&mut self) -> Result<(), CafleetError> {
            Ok(())
        }
    }

    pub(crate) fn guarded_delete_fleet(
        conn: &mut Connection,
        fleet: i64,
    ) -> Result<DeletedFleet, CafleetError> {
        let path = conn
            .path()
            .expect("fleet deletion has a file-backed fixture");
        assert!(
            !path.is_empty(),
            "fleet deletion has a concrete database path"
        );
        let settings = crate::config::Settings::for_database(std::path::Path::new(path));
        crate::cli::fleet::delete_fleet_with_host(
            conn,
            &settings,
            fleet,
            crate::cli::fleet::Deadline::new(),
            &mut FixtureDeletionHost,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::result::Result;
    use std::sync::Arc;
    use std::time::Duration;
    use std::time::Instant;

    use rusqlite::Connection;

    use crate::broker::members::test_support::register;
    use crate::broker::runtime as storage;
    use crate::broker::runtime::*;
    use crate::pane_lock::PaneLock;
    use crate::runtime::recovery::test_support::*;
    use crate::runtime::test_support::*;
    use crate::runtime::*;
    use crate::time::Deadline;

    mod deletion_rows {
        use crate::broker;
        use crate::broker::fleets::get_fleet;
        use crate::broker::fleets::test_support::create_fleet_fixture;
        use crate::broker::members::test_support::register;
        use crate::cli::fleet::test_support::guarded_delete_fleet;
        use crate::db::test_support::initialized_file_conn;
        use rusqlite::Connection;

        fn row_count(conn: &Connection, table: &str) -> i64 {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
        }

        #[test]
        fn fleet_deletion_is_atomic_soft_idempotent_and_preserves_messages() {
            let trigger = "BEFORE DELETE ON member_placements";
            let dir = tempfile::tempdir().unwrap();
            let mut conn = initialized_file_conn(&dir);
            let (fleet, director) = create_fleet_fixture(&mut conn, "alpha");
            let worker = register(&mut conn, fleet, "worker", None);
            let message =
                broker::send_message(&mut conn, director, worker, "retained history").unwrap();
            let before = get_fleet(&conn, fleet).unwrap();
            let members =
                [director, worker].map(|id| broker::get_member(&conn, id, fleet).unwrap());
            conn.execute_batch(&format!("CREATE TRIGGER fail_deletion {trigger} BEGIN SELECT RAISE(ABORT, 'deletion failure'); END;")).unwrap();
            assert!(
                guarded_delete_fleet(&mut conn, fleet)
                    .unwrap_err()
                    .message()
                    .contains("deletion failure")
            );
            assert_eq!(get_fleet(&conn, fleet).unwrap(), before);
            for (id, member) in [director, worker].into_iter().zip(members) {
                assert_eq!(broker::get_member(&conn, id, fleet).unwrap(), member);
                assert_eq!(
                    conn.query_row(
                        "SELECT status FROM members WHERE member_id=?1",
                        [id],
                        |row| row.get::<_, String>(0)
                    )
                    .unwrap(),
                    "active"
                );
            }
            conn.execute_batch("DROP TRIGGER fail_deletion").unwrap();
            assert_eq!(
                guarded_delete_fleet(&mut conn, fleet)
                    .unwrap()
                    .deregistered_count,
                2
            );
            assert_eq!(row_count(&conn, "member_placements"), 0);
            let deleted = get_fleet(&conn, fleet).unwrap();
            assert_eq!(
                guarded_delete_fleet(&mut conn, fleet)
                    .unwrap()
                    .deregistered_count,
                0
            );
            assert_eq!(get_fleet(&conn, fleet).unwrap(), deleted);
            assert_eq!(
                broker::get_message(&conn, message.message_id).unwrap(),
                message
            );
            assert!(guarded_delete_fleet(&mut conn, 999).is_err());
        }
    }

    #[test]
    fn fleet_create_accepts_every_registered_backend() {
        use clap::Parser;
        for &agent in crate::coding_agent::CodingAgent::all() {
            let parsed = crate::cli::CliArgs::try_parse_from([
                "cafleet",
                "fleet",
                "create",
                "--name",
                "fixture",
                "--coding-agent",
                agent.name(),
            ]);
            assert!(parsed.is_ok(), "{agent:?}");
        }
    }

    mod fleet {
        use crate::broker::Placement;
        use crate::cli::fleet::delete_fleet_with_host;
        use crate::cli::fleet::test_support::Host;
        use crate::cli::fleet::test_support::Mutation;
        use crate::cli::fleet::test_support::assert_registry_active;
        use crate::cli::fleet::test_support::fleet_deleted;
        use crate::cli::fleet::tests::*;
        use crate::config::Settings;
        use crate::error::CafleetError;
        use std::time::Duration;
        use std::time::Instant;

        fn settings(fixture: &Fixture) -> Settings {
            Settings::for_database(std::path::Path::new(fixture.conn.path().unwrap()))
        }

        fn while_locks_are_acquired(
            fixture: &mut Fixture,
            change: impl FnOnce(&mut Fixture, &Settings) -> Option<PaneLock>,
        ) -> (Result<crate::broker::DeletedFleet, CafleetError>, Host) {
            let configuration = settings(fixture);
            let mut placements = crate::broker::list_members(&fixture.conn, fixture.run.fleet_id)
                .unwrap()
                .into_iter()
                .map(|activity| activity.member.placement)
                .filter(|placement| placement.mux_pane_id.is_some())
                .collect::<Vec<_>>();
            placements.sort_by_key(|placement| {
                crate::pane_lock::lock_path(&configuration.database_url, placement).unwrap()
            });
            assert!(placements.len() >= 2);
            let first = placements.first().unwrap().clone();
            let last =
                PaneLock::try_acquire(&configuration.database_url, placements.last().unwrap())
                    .unwrap()
                    .unwrap();
            let path = fixture.conn.path().unwrap().to_owned();
            let fleet_id = fixture.run.fleet_id;
            let run_id = fixture.run.run_id;
            let worker_settings = configuration.clone();
            let started = Instant::now();
            let deadline = Deadline::until(started + Duration::from_secs(1));
            std::thread::scope(|scope| {
                let deletion = scope.spawn(move || {
                    let mut conn = Connection::open(path).unwrap();
                    let mut host = Host::fleet(worker_settings.clone(), run_id, deadline);
                    let result = delete_fleet_with_host(
                        &mut conn,
                        &worker_settings,
                        fleet_id,
                        deadline,
                        &mut host,
                    );
                    (result, host)
                });
                while PaneLock::try_acquire(&configuration.database_url, &first)
                    .unwrap()
                    .is_some()
                {
                    assert!(
                        started.elapsed() < Duration::from_millis(700),
                        "deletion did not acquire its first physical lock"
                    );
                    std::thread::sleep(Duration::from_millis(2));
                }
                let changed_lock = change(fixture, &configuration);
                drop(last);
                let result = deletion.join().unwrap();
                drop(changed_lock);
                assert!(started.elapsed() < Duration::from_millis(1750));
                result
            })
        }

        #[test]
        fn runner_review_fleet_changed_placement_is_relocked_before_any_destructive_effect() {
            let mut fixture = Fixture::new();
            let (result, host) = while_locks_are_acquired(&mut fixture, |fixture, settings| {
                fixture
                    .conn
                    .execute(
                        "UPDATE member_placements SET mux_pane_id='%changed' WHERE member_id=?1",
                        [fixture.run.member_id],
                    )
                    .unwrap();
                let placement = crate::broker::get_member(
                    &fixture.conn,
                    fixture.run.member_id,
                    fixture.run.fleet_id,
                )
                .unwrap()
                .unwrap()
                .placement;
                Some(
                    PaneLock::try_acquire(&settings.database_url, &placement)
                        .unwrap()
                        .unwrap(),
                )
            });
            assert!(result.is_err());
            assert!(
                host.calls.is_empty(),
                "stale deletion effects: {:?}",
                host.calls
            );
            assert_registry_active(&fixture);
        }

        #[test]
        fn runner_review_fleet_changed_run_on_the_same_pane_preserves_the_new_run_identity() {
            let mut fixture = Fixture::new();
            let old_run = fixture.run.clone();
            let mut new_run_id = None;
            let (result, host) = while_locks_are_acquired(&mut fixture, |fixture, _| {
                fixture.conn.execute("UPDATE member_runs SET status='exited',cleanup_state='complete',exit_code=0 WHERE run_id=?1", [old_run.run_id]).unwrap();
                let process = crate::runtime::ProcessIdentity::current().unwrap();
                let spec = NewRun {
                    launch_nonce: "b".repeat(64),
                    runtime_path: fixture
                        ._dir
                        .path()
                        .join("replacement-run")
                        .to_str()
                        .unwrap()
                        .into(),
                    owner_pid: process.pid,
                    owner_start_identity: process.start_identity,
                    ..crate::broker::runtime::test_support::Fixture::spec(
                        &fixture.conn,
                        old_run.fleet_id,
                        old_run.director_member_id,
                        old_run.member_id,
                    )
                };
                let new =
                    crate::broker::runtime::test_support::create_run(&mut fixture.conn, &spec)
                        .unwrap();
                new_run_id = Some(new.run_id);
                None
            });
            result.unwrap();
            assert_eq!(host.owners, [(new_run_id.unwrap(), 1)]);
            assert_ne!(host.owners[0].0, old_run.run_id);
            assert_eq!(host.calls, ["shutdown", "close"]);
        }

        #[test]
        fn runner_review_fleet_owner_change_during_shutdown_stops_before_pane_close() {
            let mut fixture = Fixture::new();
            let settings = settings(&fixture);
            let deadline = Deadline::new();
            let mut host = Host::fleet(settings.clone(), fixture.run.run_id, deadline);
            host.mutation = Mutation::AfterShutdown;
            assert!(
                delete_fleet_with_host(
                    &mut fixture.conn,
                    &settings,
                    fixture.run.fleet_id,
                    deadline,
                    &mut host
                )
                .is_err()
            );
            assert_eq!(host.calls, ["shutdown"]);
            assert_registry_active(&fixture);
        }

        #[test]
        fn runner_review_fleet_final_identity_change_preserves_registry_without_repeating_effects()
        {
            let mut fixture = Fixture::new();
            let settings = settings(&fixture);
            let deadline = Deadline::new();
            let mut host = Host::fleet(settings.clone(), fixture.run.run_id, deadline);
            host.mutation = Mutation::AfterClose;
            assert!(
                delete_fleet_with_host(
                    &mut fixture.conn,
                    &settings,
                    fixture.run.fleet_id,
                    deadline,
                    &mut host
                )
                .is_err()
            );
            assert_eq!(host.calls, ["shutdown", "close"]);
            assert_registry_active(&fixture);
        }

        #[test]
        fn runner_review_fleet_mutable_shutdown_evidence_keeps_one_deadline_and_run_less_teardown()
        {
            let mut fixture = Fixture::new();
            fixture.conn.execute("UPDATE member_runs SET status='exited',cleanup_state='complete',exit_code=0 WHERE run_id=?1", [fixture.run.run_id]).unwrap();
            let settings = settings(&fixture);
            let deadline = Deadline::new();
            let mut host = Host::fleet(settings.clone(), fixture.run.run_id, deadline);
            let deleted = delete_fleet_with_host(
                &mut fixture.conn,
                &settings,
                fixture.run.fleet_id,
                deadline,
                &mut host,
            )
            .unwrap();
            assert_eq!(deleted.deregistered_count, 2);
            assert_eq!(host.calls, ["close"]);
            assert_eq!(host.panes.len(), 1);
            assert_eq!(host.panes[0].mux_pane_id.as_deref(), Some("%2"));
            assert!(fleet_deleted(&fixture));
        }

        fn outcomes(deleted: &crate::broker::DeletedFleet) -> Vec<(i64, String)> {
            deleted
                .members
                .iter()
                .map(|member| (member.member_id, member.pane_status.clone()))
                .collect()
        }

        fn ordinary_placements_in_lock_order(
            fixture: &Fixture,
            settings: &Settings,
        ) -> Vec<(i64, Placement)> {
            let director = crate::broker::get_fleet(&fixture.conn, fixture.run.fleet_id)
                .unwrap()
                .unwrap()
                .director_member_id;
            let mut placements = crate::broker::list_members(&fixture.conn, fixture.run.fleet_id)
                .unwrap()
                .into_iter()
                .filter(|activity| activity.member.member_id != director)
                .map(|activity| (activity.member.member_id, activity.member.placement))
                .filter(|(_, placement)| placement.mux_pane_id.is_some())
                .collect::<Vec<_>>();
            placements.sort_by_key(|(_, placement)| {
                crate::pane_lock::lock_path(&settings.database_url, placement).unwrap()
            });
            placements
        }

        #[test]
        fn fleet_deletion_ends_every_ordinary_member_and_keeps_the_director_pane() {
            let mut fixture = Fixture::new();
            let fleet = fixture.run.fleet_id;
            let pending = register(&mut fixture.conn, fleet, "pending", None);
            let settings = settings(&fixture);
            let deadline = Deadline::new();
            let mut host = Host::fleet(settings.clone(), fixture.run.run_id, deadline);
            let deleted =
                delete_fleet_with_host(&mut fixture.conn, &settings, fleet, deadline, &mut host)
                    .unwrap();
            assert_eq!(deleted.fleet_id, fleet);
            assert_eq!(deleted.deregistered_count, 3);
            let mut expected = vec![
                (fixture.run.member_id, "%2 (killed)".to_owned()),
                (pending, "(pending — no pane)".to_owned()),
            ];
            expected.sort();
            assert_eq!(outcomes(&deleted), expected);
            let mut closed = host
                .panes
                .iter()
                .map(|placement| placement.mux_pane_id.clone().unwrap())
                .collect::<Vec<_>>();
            closed.sort();
            assert_eq!(closed, ["%2"]);
            assert_eq!(host.restored, 1);
            assert!(fleet_deleted(&fixture));
            assert_eq!(
                fixture
                    .conn
                    .query_row(
                        "SELECT COUNT(*) FROM members WHERE fleet_id=?1 AND status='active'",
                        [fleet],
                        |row| row.get::<_, i64>(0)
                    )
                    .unwrap(),
                0
            );
        }

        #[test]
        fn fleet_deletion_stops_at_the_first_failed_member_and_a_rerun_resumes() {
            let mut fixture = Fixture::new();
            let fleet = fixture.run.fleet_id;
            for (name, pane) in [("first", "%5"), ("second", "%6"), ("third", "%7")] {
                register(&mut fixture.conn, fleet, name, Some(pane));
            }
            let settings = settings(&fixture);
            let order = ordinary_placements_in_lock_order(&fixture, &settings);
            assert_eq!(order.len(), 4);
            let failing = if order[1].0 == fixture.run.member_id {
                2
            } else {
                1
            };
            let (failed, failed_placement) = order[failing].clone();
            let failed_pane = failed_placement.mux_pane_id.clone().unwrap();
            let deadline = Deadline::new();
            let mut host = Host::fleet(settings.clone(), fixture.run.run_id, deadline);
            host.failing_pane = Some(failed_pane.clone());
            let error =
                delete_fleet_with_host(&mut fixture.conn, &settings, fleet, deadline, &mut host)
                    .unwrap_err();
            let ended = order[..failing]
                .iter()
                .map(|(member, _)| member.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            assert_eq!(
                error.message(),
                format!(
                    "fleet {fleet} was not deleted: member {failed}: pane {failed_pane} could not be closed: pane vanished. Verify with 'cafleet doctor'. Members already deleted: {ended}."
                )
            );
            assert_eq!(host.panes.len(), failing + 1);
            assert_eq!(host.restored, failing);
            assert!(!fleet_deleted(&fixture));
            for (member, _) in &order[..failing] {
                assert!(
                    crate::broker::get_member(&fixture.conn, *member, fleet)
                        .unwrap()
                        .is_none()
                );
            }
            for (member, placement) in &order[failing..] {
                let current = crate::broker::get_member(&fixture.conn, *member, fleet)
                    .unwrap()
                    .unwrap();
                assert_eq!(&current.placement, placement);
                assert!(
                    PaneLock::acquire_released(&settings.database_url, placement)
                        .unwrap()
                        .is_some()
                );
            }

            let deadline = Deadline::new();
            let mut rerun = Host::fleet(settings.clone(), fixture.run.run_id, deadline);
            let deleted =
                delete_fleet_with_host(&mut fixture.conn, &settings, fleet, deadline, &mut rerun)
                    .unwrap();
            let mut expected = order[failing..]
                .iter()
                .map(|(member, placement)| {
                    (
                        *member,
                        format!("{} (killed)", placement.mux_pane_id.as_deref().unwrap()),
                    )
                })
                .collect::<Vec<_>>();
            expected.sort();
            assert_eq!(outcomes(&deleted), expected);
            assert_eq!(deleted.deregistered_count, order.len() - failing + 1);
            assert_eq!(rerun.panes.len(), order.len() - failing);
            assert!(fleet_deleted(&fixture));
        }
    }

    mod recovery {
        use crate::cli::fleet::delete_fleet_with_host;
        use crate::cli::fleet::test_support::Host as DeletionTestHost;
        use crate::cli::fleet::test_support::Mutation;
        use crate::cli::fleet::test_support::assert_registry_active;
        use crate::cli::fleet::tests::*;
        use crate::db::test_support::SLOW_SUM;
        use std::sync::atomic::AtomicBool;
        use std::sync::atomic::Ordering;
        use std::sync::mpsc;

        #[test]
        fn runner_recovery_deletion_of_an_exited_runner_with_incomplete_cleanup_recovers_without_contacting_it()
         {
            let mut case = Case::new();
            case.fixture
        .conn
        .execute(
            "UPDATE member_runs SET status='exited',cleanup_state='incomplete',exit_code=143,ended_at=?1 WHERE run_id=?2",
            rusqlite::params![NOW, case.fixture.run.run_id],
        )
        .unwrap();
            case.refresh();
            let original = case.fixture.run.clone();
            case.release();
            let deadline = Deadline::until(Instant::now() + Duration::from_secs(2));
            let mut host = DeletionTestHost::recovering(&case, deadline);
            host.runner_gone = true;
            delete_fleet_with_host(
                &mut case.fixture.conn,
                &case.settings,
                original.fleet_id,
                deadline,
                &mut host,
            )
            .unwrap();
            assert_eq!(
                host.calls,
                vec!["recover", "close"],
                "an exited runner is recovered, never asked to shut down"
            );
            let recovered = host.recovered.as_ref().unwrap();
            assert_eq!(recovered.status, RunStatus::Exited);
            assert_eq!(recovered.exit_code, Some(143));
            assert_eq!(recovered.cleanup_state, CleanupState::Complete);
            assert!(events(&case).is_empty());
            let status: String = case
                .fixture
                .conn
                .query_row(
                    "SELECT status FROM members WHERE member_id=?1 AND fleet_id=?2",
                    rusqlite::params![original.member_id, original.fleet_id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(status, "deregistered");
        }

        #[test]
        fn runner_recovery_deletion_of_a_non_terminal_run_requests_shutdown_only_from_a_live_owner()
        {
            enum Outcome {
                RecoveredAsLost,
                ShutdownRefused,
            }
            struct OwnerCase {
                name: &'static str,
                owner: fn() -> crate::runtime::ProcessIdentity,
                outcome: Outcome,
            }
            let cases = [
                OwnerCase {
                    name: "gone_runner",
                    owner: || {
                        let (mut child, identity) = crate::runtime::test_support::zombie();
                        child.wait().unwrap();
                        identity
                    },
                    outcome: Outcome::RecoveredAsLost,
                },
                OwnerCase {
                    name: "live_owner_refuses",
                    owner: || crate::runtime::ProcessIdentity::current().unwrap(),
                    outcome: Outcome::ShutdownRefused,
                },
            ];
            for owner_case in &cases {
                let name = owner_case.name;
                let mut case = Case::new();
                let owner = (owner_case.owner)();
                case.fixture
                    .conn
                    .execute(
                        "UPDATE member_runs SET owner_pid=?1, owner_start_identity=?2 WHERE run_id=?3",
                        rusqlite::params![owner.pid, owner.start_identity, case.fixture.run.run_id],
                    )
                    .unwrap();
                case.refresh();
                let original = case.fixture.run.clone();
                case.release();
                let deadline = Deadline::until(Instant::now() + Duration::from_secs(2));
                let mut host = DeletionTestHost::recovering(&case, deadline);
                host.runner_gone = true;
                let result = delete_fleet_with_host(
                    &mut case.fixture.conn,
                    &case.settings,
                    original.fleet_id,
                    deadline,
                    &mut host,
                );
                match owner_case.outcome {
                    Outcome::RecoveredAsLost => {
                        if let Err(error) = result {
                            panic!(
                                "{name}: deletion of a dead owner's run failed after {:?}: {error:?}",
                                host.calls
                            );
                        }
                        assert_eq!(
                            host.calls,
                            vec!["recover", "close"],
                            "{name}: a dead owner is recovered, never asked to shut down"
                        );
                        let recovered = host
                            .recovered
                            .as_ref()
                            .unwrap_or_else(|| panic!("{name}: recovery ran"));
                        assert_eq!(recovered.status, RunStatus::Lost, "{name}");
                        let lost = events(&case)
                            .iter()
                            .filter(|row| row.event.kind == RuntimeEventKind::RunnerLost)
                            .count();
                        assert_eq!(lost, 1, "{name}: exactly one runner_lost event");
                        let status: String = case
                            .fixture
                            .conn
                            .query_row(
                                "SELECT status FROM members WHERE member_id=?1 AND fleet_id=?2",
                                rusqlite::params![original.member_id, original.fleet_id],
                                |row| row.get(0),
                            )
                            .unwrap();
                        assert_eq!(status, "deregistered", "{name}");
                    }
                    Outcome::ShutdownRefused => {
                        let Err(error) = result else {
                            panic!("{name}: a live owner's refused shutdown keeps the member");
                        };
                        assert!(
                            error.message().contains("ECONNREFUSED"),
                            "{name}: {error:?}"
                        );
                        assert_eq!(
                            host.calls,
                            vec!["shutdown"],
                            "{name}: a live owner is asked to shut down first"
                        );
                        assert_registry_active(&case.fixture);
                        let current =
                            storage::get_run(&case.fixture.conn, original.run_id).unwrap();
                        assert_eq!(current.status, RunStatus::Running, "{name}");
                    }
                }
            }
        }

        #[test]
        fn runner_recovery_deletion_rejects_foreign_pre_entry_post_recovery_and_post_close_owner_changes()
         {
            for mutation in [
                Mutation::BeforeRecovery,
                Mutation::AfterRecovery,
                Mutation::AfterClose,
            ] {
                let mut case = Case::new();
                case.seed(&[opening(&case.fixture.run, 1, 1)]);
                let epoch = case.fixture.run.owner_epoch;
                case.release();
                let deadline = Deadline::until(Instant::now() + Duration::from_secs(2));
                let mut host = DeletionTestHost::recovering(&case, deadline);
                host.mutation = mutation;
                assert!(
                    delete_fleet_with_host(
                        &mut case.fixture.conn,
                        &case.settings,
                        case.fixture.run.fleet_id,
                        deadline,
                        &mut host
                    )
                    .is_err()
                );
                assert_registry_active(&case.fixture);
                let current =
                    storage::get_run(&case.fixture.conn, case.fixture.run.run_id).unwrap();
                match mutation {
                    Mutation::BeforeRecovery => {
                        assert_eq!(host.calls, vec!["shutdown", "recover"]);
                        assert_eq!(events(&case).len(), 1);
                        assert_eq!(current.owner_epoch, epoch + 1);
                    }
                    Mutation::AfterRecovery => {
                        assert_eq!(host.calls, vec!["shutdown", "recover"]);
                        assert_eq!(events(&case).len(), 3);
                        assert_eq!(current.owner_epoch, epoch + 2);
                    }
                    Mutation::AfterClose => {
                        assert_eq!(host.calls, vec!["shutdown", "recover", "close"]);
                        assert_eq!(events(&case).len(), 3);
                        assert_eq!(current.owner_epoch, epoch + 2);
                    }
                    _ => unreachable!(),
                }
            }
        }

        #[test]
        fn runner_recovery_deletion_updates_only_its_proven_target_and_keeps_other_placements_pinned()
         {
            let mut case = Case::new();
            case.seed(&[opening(&case.fixture.run, 1, 1)]);
            let other = register(
                &mut case.fixture.conn,
                case.fixture.run.fleet_id,
                "other-deletion-target",
                None,
            );
            case.release();
            let deadline = Deadline::until(Instant::now() + Duration::from_secs(2));
            let mut host = DeletionTestHost::recovering(&case, deadline);
            host.mutation = Mutation::OtherPlacement(other);
            assert!(
                delete_fleet_with_host(
                    &mut case.fixture.conn,
                    &case.settings,
                    case.fixture.run.fleet_id,
                    deadline,
                    &mut host
                )
                .is_err()
            );
            assert_registry_active(&case.fixture);
            assert!(host.recovered.is_some());
            assert_eq!(host.calls, vec!["shutdown", "recover"]);
            assert_eq!(
                crate::broker::get_member(&case.fixture.conn, other, case.fixture.run.fleet_id)
                    .unwrap()
                    .unwrap()
                    .placement
                    .mux_pane_id
                    .as_deref(),
                Some("%foreign")
            );
        }

        #[test]
        fn runner_recovery_deletion_exhausted_deadline_retains_pending_namespace_and_active_registry()
         {
            let mut case = Case::new();
            case.seed(&[opening(&case.fixture.run, 1, 1)]);
            let before = rows(&case.fixture.conn);
            case.release();
            let deadline = Deadline::until(
                Instant::now()
                    .checked_sub(Duration::from_millis(1))
                    .unwrap(),
            );
            let mut host = DeletionTestHost::recovering(&case, deadline);
            assert!(
                delete_fleet_with_host(
                    &mut case.fixture.conn,
                    &case.settings,
                    case.fixture.run.fleet_id,
                    deadline,
                    &mut host
                )
                .is_err()
            );
            assert_eq!(rows(&case.fixture.conn), before);
            assert_registry_active(&case.fixture);
            assert!(host.calls.is_empty());
        }

        struct EmergencyInterrupt {
            cancellation: Option<mpsc::Sender<()>>,
            worker: Option<std::thread::JoinHandle<()>>,
            fired: Arc<AtomicBool>,
        }
        impl EmergencyInterrupt {
            fn arm(conn: &Connection, deadline: Instant) -> Self {
                let interrupt = conn.get_interrupt_handle();
                let fired = Arc::new(AtomicBool::new(false));
                let observed = fired.clone();
                let (cancellation, cancelled) = mpsc::channel();
                let worker = std::thread::spawn(move || {
                    match cancelled.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    {
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            observed.store(true, Ordering::Release);
                            interrupt.interrupt();
                        }
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
                    }
                });
                Self {
                    cancellation: Some(cancellation),
                    worker: Some(worker),
                    fired,
                }
            }
            fn finish(mut self) -> bool {
                drop(self.cancellation.take());
                self.worker.take().unwrap().join().unwrap();
                self.fired.load(Ordering::Acquire)
            }
        }
        impl Drop for EmergencyInterrupt {
            fn drop(&mut self) {
                drop(self.cancellation.take());
                if let Some(worker) = self.worker.take() {
                    drop(worker.join());
                }
            }
        }

        #[test]
        fn runner_recovery_deletion_unwind_restores_the_still_live_outer_scope() {
            let mut case = Case::new();
            case.seed(&[opening(&case.fixture.run, 1, 1)]);
            case.release();
            let start = Instant::now();
            let inner = start + Duration::from_millis(600);
            let outer = start + Duration::from_millis(1000);
            let emergency =
                EmergencyInterrupt::arm(&case.fixture.conn, start + Duration::from_secs(2));
            let deadline = Deadline::until(inner);
            let mut host = DeletionTestHost::recovering(&case, deadline);
            host.recovery().action = Some(Box::new(move |boundary, _, _| {
                if boundary == "after_commit" {
                    panic!("owned injected recovery unwind");
                }
                Ok(())
            }));
            case.fixture
                .conn
                .busy_timeout(Duration::from_millis(137))
                .unwrap();
            let fleet = case.fixture.run.fleet_id;
            let result = with_database_deadline(&mut case.fixture.conn, outer, |conn| {
                let deletion = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    delete_fleet_with_host(conn, &case.settings, fleet, deadline, &mut host)
                }));
                assert!(deletion.is_err());
                assert!(
                    host.recovery()
                        .calls
                        .iter()
                        .any(|name| name == "after_commit")
                );
                std::thread::sleep(
                    (inner + Duration::from_millis(20)).saturating_duration_since(Instant::now()),
                );
                assert!(Instant::now() > inner && Instant::now() < outer);
                assert_eq!(
                    conn.query_row("SELECT 42", [], |row| row.get::<_, i64>(0))
                        .unwrap(),
                    42
                );
                conn.query_row(SLOW_SUM, [], |row| row.get::<_, i64>(0))
                    .map_err(crate::error::CafleetError::from)
            });
            assert!(
                !emergency.finish(),
                "the original outer deadline cancels SQL"
            );
            assert!(result.is_err());
            assert!(
                Instant::now() >= outer,
                "the retired inner deadline cannot cancel outer work"
            );
            assert!(start.elapsed() < Duration::from_millis(1400));
            assert_eq!(
                case.fixture
                    .conn
                    .query_row("PRAGMA busy_timeout", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                137
            );
            assert_eq!(
                case.fixture
                    .conn
                    .query_row("SELECT 42", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                42
            );
        }
    }

    mod pane_locks {
        use crate::cli::fleet::delete_fleet;
        use crate::cli::fleet::deletion_placements;
        use crate::cli::fleet::tests::*;
        use crate::pane_lock::test_support::LockFixture;
        #[test]
        fn fleet_deletion_contention_preserves_rows_and_releases_preceding_guards() {
            let mut fixture = LockFixture::new();
            let placements =
                deletion_placements(&fixture.conn, &fixture.settings, fixture.member.fleet_id)
                    .unwrap();
            let held = placements.last().unwrap();
            let guard = PaneLock::try_acquire(&fixture.settings.database_url, &held.placement)
                .unwrap()
                .unwrap();
            let before =
                crate::broker::list_members(&fixture.conn, fixture.member.fleet_id).unwrap();
            let started = Instant::now();
            assert!(
                delete_fleet(
                    &mut fixture.conn,
                    &fixture.settings,
                    fixture.member.fleet_id,
                    Deadline::until(started + Duration::from_millis(160))
                )
                .is_err()
            );
            assert!(started.elapsed() < Duration::from_millis(700));
            assert_eq!(
                crate::broker::list_members(&fixture.conn, fixture.member.fleet_id).unwrap(),
                before
            );
            for placement in &placements[..placements.len() - 1] {
                assert!(
                    PaneLock::acquire_released(
                        &fixture.settings.database_url,
                        &placement.placement
                    )
                    .unwrap()
                    .is_some()
                );
            }
            drop(guard);
            assert_eq!(
                crate::cli::fleet::test_support::guarded_delete_fleet(
                    &mut fixture.conn,
                    fixture.member.fleet_id
                )
                .unwrap()
                .deregistered_count,
                before.len()
            );
        }

        #[test]
        fn fleet_deletion_reloads_new_placements_within_the_original_deadline() {
            let mut fixture = LockFixture::new();
            let placements =
                deletion_placements(&fixture.conn, &fixture.settings, fixture.member.fleet_id)
                    .unwrap();
            let first = &placements[0].placement;
            let last =
                PaneLock::try_acquire(&fixture.settings.database_url, &placements[1].placement)
                    .unwrap()
                    .unwrap();
            let path = fixture.conn.path().unwrap().to_owned();
            let settings = fixture.settings.clone();
            let fleet = fixture.member.fleet_id;
            let started = Instant::now();
            let deadline = Deadline::until(started + Duration::from_millis(600));
            let thread = std::thread::spawn(move || {
                let mut conn = Connection::open(path).unwrap();
                delete_fleet(&mut conn, &settings, fleet, deadline)
            });
            loop {
                if PaneLock::try_acquire(&fixture.settings.database_url, first)
                    .unwrap()
                    .is_none()
                {
                    break;
                }
                assert!(
                    started.elapsed() < Duration::from_millis(400),
                    "deletion owns the first key before waiting on the last"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            let added = register(&mut fixture.conn, fleet, "added-during-wait", Some("%99"));
            let added_placement = crate::broker::get_member(&fixture.conn, added, fleet)
                .unwrap()
                .unwrap()
                .placement;
            let added_guard =
                PaneLock::try_acquire(&fixture.settings.database_url, &added_placement)
                    .unwrap()
                    .unwrap();
            std::thread::sleep(Duration::from_millis(100));
            drop(last);
            let error = thread.join().unwrap().unwrap_err();
            assert!(
                error.message().contains(&format!("at member {added};")),
                "{error}"
            );
            assert!(started.elapsed() < Duration::from_millis(1100));
            assert_eq!(
                crate::broker::list_members(&fixture.conn, fleet)
                    .unwrap()
                    .len(),
                3
            );
            assert!(
                crate::broker::get_fleet(&fixture.conn, fleet)
                    .unwrap()
                    .unwrap()
                    .deleted_at
                    .is_none()
            );
            drop(added_guard);
            for placement in placements {
                assert!(
                    PaneLock::acquire_released(
                        &fixture.settings.database_url,
                        &placement.placement
                    )
                    .unwrap()
                    .is_some()
                );
            }
        }
    }

    #[test]
    fn multiplexer_deletion_host_bounds_each_pane_close_by_its_own_deadline() {
        use crate::cli::fleet::DeletionHost;
        use crate::multiplexer::test_support::FakeRunner;
        let runner = FakeRunner::with_binary("tmux");
        runner.succeed(1);
        let mux = crate::multiplexer::tmux::TmuxMultiplexer::for_server(
            runner.clone(),
            "/tmp/tmux-1000/default",
        );
        let mut host = crate::cli::fleet::MultiplexerDeletionHost::new(&mux);
        let placement = crate::broker::Placement {
            backend: "tmux".into(),
            mux_session: "s".into(),
            mux_window_id: Some("@5".into()),
            mux_window_name: Some("cafleet-1-2".into()),
            window_ordinal: 2,
            column_side: crate::multiplexer::layout::ColumnSide::Left,
            mux_pane_id: Some("%9".into()),
            coding_agent: "opencode".into(),
            created_at: "2026-11-07T00:00:00Z".into(),
            mux_server: "default".into(),
        };
        let spent = crate::time::Deadline::until(std::time::Instant::now());
        assert!(host.close_pane(&placement, spent).is_err());
        assert!(runner.run_argvs().is_empty());
        let fresh = crate::time::Deadline::until(
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        );
        host.close_pane(&placement, fresh).unwrap();
        runner.respond(Ok("%0|0\n".into()));
        host.restore_layout().unwrap();
        let tmux = |parts: &[&str]| {
            let mut call = crate::multiplexer::argv(&["tmux", "-S", "/tmp/tmux-1000/default"]);
            call.extend(crate::multiplexer::argv(parts));
            call
        };
        assert_eq!(
            runner.run_argvs(),
            vec![
                tmux(&["kill-pane", "-t", "%9"]),
                tmux(&["list-panes", "-t", "@5", "-F", "#{pane_id}|#{pane_left}"]),
            ],
            "the close and its restoration target the recorded window"
        );
    }

    mod layout_lock {
        use std::time::Duration;
        use std::time::Instant;

        use rusqlite::Connection;

        use crate::broker::Placement;
        use crate::broker::fleets::test_support::create_fleet_fixture;
        use crate::broker::members::test_support::register;
        use crate::broker::runtime::RunRecord;
        use crate::cli::fleet::DeletionHost;
        use crate::cli::fleet::delete_fleet_with_layout_wait;
        use crate::db::test_support::initialized_file_conn;
        use crate::error::CafleetError;
        use crate::pane_lock::LayoutLock;
        use crate::pane_lock::PaneLock;
        use crate::runtime::ShutdownOutcome;
        use crate::time::Deadline;

        struct UntouchedHost;

        impl DeletionHost for UntouchedHost {
            fn shutdown(
                &mut self,
                _: &mut Connection,
                _: &RunRecord,
                _: Deadline,
            ) -> Result<ShutdownOutcome, CafleetError> {
                panic!("a refused fleet deletion shuts no runner down")
            }

            fn close_pane(&mut self, _: &Placement, _: Deadline) -> Result<(), CafleetError> {
                panic!("a refused fleet deletion closes no pane")
            }

            fn restore_layout(&mut self) -> Result<(), CafleetError> {
                panic!("a refused fleet deletion restores no layout")
            }
        }

        #[test]
        fn a_busy_layout_lock_fails_fleet_delete_and_leaves_every_member_unchanged() {
            let dir = tempfile::tempdir().unwrap();
            let mut conn = initialized_file_conn(&dir);
            let settings =
                crate::config::Settings::for_database(std::path::Path::new(conn.path().unwrap()));
            let (fleet, director) = create_fleet_fixture(&mut conn, "layout-fleet-busy");
            let worker = register(&mut conn, fleet, "worker", Some("%5"));
            let pending = register(&mut conn, fleet, "pending", None);
            let before = crate::broker::list_members(&conn, fleet).unwrap();
            let _held = LayoutLock::try_acquire(&settings.database_url, fleet)
                .unwrap()
                .expect("the test holds the fleet layout");
            let started = Instant::now();
            let error = delete_fleet_with_layout_wait(
                &mut conn,
                &settings,
                fleet,
                Deadline::until(started + Duration::from_secs(5)),
                Duration::from_millis(300),
                &mut UntouchedHost,
            )
            .unwrap_err();
            let waited = started.elapsed();
            assert!(waited >= Duration::from_millis(300), "{waited:?}");
            assert!(waited < Duration::from_secs(3), "{waited:?}");
            assert_eq!(
                error.message(),
                format!(
                    "fleet {fleet} pane layout remained busy for 60 seconds; fleet was not deleted."
                )
            );
            assert_eq!(error.exit_code(), 1);
            assert!(
                crate::broker::get_fleet(&conn, fleet)
                    .unwrap()
                    .unwrap()
                    .deleted_at
                    .is_none()
            );
            let after = crate::broker::list_members(&conn, fleet).unwrap();
            let identities = |rows: &[crate::broker::MemberActivity]| {
                rows.iter()
                    .map(|row| (row.member.member_id, row.member.placement.clone()))
                    .collect::<Vec<_>>()
            };
            assert_eq!(identities(&after), identities(&before));
            assert_eq!(
                after
                    .iter()
                    .map(|row| row.member.member_id)
                    .collect::<Vec<_>>(),
                [director, worker, pending]
            );
            let worker_placement = &after[1].member.placement;
            assert!(
                PaneLock::acquire_released(&settings.database_url, worker_placement)
                    .unwrap()
                    .is_some(),
                "the refused deletion releases its pane locks"
            );
        }
    }

    mod registration {
        use std::rc::Rc;

        use rusqlite::Connection;
        use tempfile::TempDir;

        use crate::broker::fleets::RegistrationFailure;
        use crate::cli::fleet::register_director;
        use crate::db::test_support::initialized_file_conn;
        use crate::error::CafleetError;
        use crate::multiplexer::layout::ColumnSide;
        use crate::multiplexer::test_support::FakeRunner;
        use crate::multiplexer::test_support::argv;
        use crate::multiplexer::test_support::herdr_envelope;
        use crate::multiplexer::{CommandRunner, MultiplexerContext, MuxBackend, RunError};
        use crate::runtime::director_session::test_support::Launch;
        use crate::time::Deadline;
        use serde_json::Value;

        const CONTEXT_FORMAT: &str = "#{session_name}|#{window_id}|#{pane_id}";
        const WINDOW_NAME_FORMAT: &str = "#{window_id}|#{window_name}";

        fn tab_label(tab: &str, label: &str) -> String {
            herdr_envelope(serde_json::json!({"tab": {"tab_id": tab, "label": label}}))
        }

        fn herdr_context(workspace: &str, tab: &str, pane: &str) -> String {
            herdr_envelope(serde_json::json!({
                "pane": {"workspace_id": workspace, "tab_id": tab, "pane_id": pane}
            }))
        }

        struct NamingTarget<'a> {
            backend: MuxBackend,
            server: &'static str,
            session: &'a str,
            pane: &'static str,
            window: &'static str,
        }

        impl NamingTarget<'_> {
            fn new(backend: MuxBackend) -> Self {
                match backend {
                    MuxBackend::Tmux => Self {
                        backend,
                        server: "/tmp/test.sock",
                        session: "main",
                        pane: "%5",
                        window: "@1",
                    },
                    MuxBackend::Herdr => Self {
                        backend,
                        server: "work",
                        session: "w4",
                        pane: "w4:p3N",
                        window: "w4:t1",
                    },
                }
            }

            fn context(&self) -> String {
                match self.backend {
                    MuxBackend::Tmux => format!("{}|{}|{}\n", self.session, self.window, self.pane),
                    MuxBackend::Herdr => herdr_context(self.session, self.window, self.pane),
                }
            }

            fn launch(&self, conn: &Connection) -> Launch {
                Launch::at(
                    conn,
                    self.backend.name(),
                    self.server,
                    MultiplexerContext {
                        session: self.session.into(),
                        window_id: self.window.into(),
                        pane_id: self.pane.into(),
                    },
                )
            }

            fn runner(&self) -> Rc<FakeRunner> {
                FakeRunner::with_binary(self.backend.name())
            }

            fn naming_replies(&self, name: &str) -> Rc<FakeRunner> {
                let runner = self.runner();
                runner.respond(Ok(self.renamed()));
                runner.respond(Ok(self.name_reply(name)));
                runner.respond(Ok(self.context()));
                runner
            }

            fn renamed(&self) -> String {
                match self.backend {
                    MuxBackend::Tmux => String::new(),
                    MuxBackend::Herdr => herdr_envelope(serde_json::json!({})),
                }
            }

            fn name_reply(&self, name: &str) -> String {
                match self.backend {
                    MuxBackend::Tmux => format!("{}|{name}\n", self.window),
                    MuxBackend::Herdr => tab_label(self.window, name),
                }
            }

            fn calls(&self, name: &str) -> Vec<Vec<String>> {
                match self.backend {
                    MuxBackend::Tmux => vec![
                        tmux(&["rename-window", "-t", self.window, name], self.server),
                        tmux(
                            &[
                                "display-message",
                                "-p",
                                "-t",
                                self.window,
                                WINDOW_NAME_FORMAT,
                            ],
                            self.server,
                        ),
                        tmux(
                            &["display-message", "-p", "-t", self.pane, CONTEXT_FORMAT],
                            self.server,
                        ),
                    ],
                    MuxBackend::Herdr => {
                        let command = |parts: &[&str]| {
                            let mut command = argv(&["herdr", "--session", self.server]);
                            command.extend(argv(parts));
                            command
                        };
                        vec![
                            command(&["tab", "rename", self.window, name]),
                            command(&["tab", "get", self.window]),
                            command(&["pane", "current", "--pane", self.pane]),
                        ]
                    }
                }
            }

            fn assert_diagnostic(&self, error: &CafleetError, cause: Option<&str>) {
                let diagnostic = error.message();
                for expected in [
                    self.backend.name(),
                    self.server,
                    self.window,
                    self.pane,
                    "cafleet-1-0",
                    "fleet list",
                ] {
                    assert!(
                        diagnostic.contains(expected),
                        "missing {expected:?}: {diagnostic}"
                    );
                }
                assert!(diagnostic.contains("changed"), "{diagnostic}");
                if let Some(cause) = cause {
                    assert!(diagnostic.contains(cause), "{diagnostic}");
                }
            }
        }

        fn database() -> (TempDir, Connection) {
            let dir = tempfile::tempdir().unwrap();
            let conn = initialized_file_conn(&dir);
            (dir, conn)
        }

        fn register(
            conn: &mut Connection,
            launch: &Launch,
            runner: Rc<dyn CommandRunner>,
        ) -> Result<Vec<u8>, CafleetError> {
            register_director(
                conn,
                "alpha",
                &launch.session,
                runner,
                Deadline::new(),
                |_| Ok(()),
            )
            .map_err(RegistrationFailure::into_error)
        }

        fn assert_empty_registration(conn: &Connection) {
            for table in [
                "director_sessions",
                "fleets",
                "members",
                "member_placements",
            ] {
                let count: i64 = conn
                    .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                        row.get(0)
                    })
                    .unwrap();
                assert_eq!(count, 0, "{table}");
            }
        }

        fn refused(
            conn: &mut Connection,
            launch: &Launch,
            runner: Rc<dyn CommandRunner>,
        ) -> CafleetError {
            let error = register(conn, launch, runner).unwrap_err();
            assert_empty_registration(conn);
            assert!(conn.is_autocommit(), "{error}");
            error
        }

        fn tmux(parts: &[&str], server: &str) -> Vec<String> {
            let mut command = argv(&["tmux", "-S", server]);
            command.extend(argv(parts));
            command
        }

        #[test]
        fn successful_registration_returns_the_committed_session_and_placement() {
            for backend in [MuxBackend::Tmux, MuxBackend::Herdr] {
                let (_dir, mut conn) = database();
                let (legacy, _) =
                    crate::broker::fleets::test_support::create_fleet_fixture(&mut conn, "legacy");
                let previous = crate::broker::director_placement(&conn, legacy).unwrap();
                let target = NamingTarget::new(backend);
                let launch = target.launch(&conn);
                let name = "cafleet-2-0";
                let runner = target.naming_replies(name);
                let reply = register(&mut conn, &launch, runner.clone()).unwrap();

                let observer = Connection::open(conn.path().unwrap()).unwrap();
                let binding = launch.session.binding(&observer).unwrap().unwrap();
                let fleet = crate::broker::require_fleet(&observer, binding.fleet_id).unwrap();
                let director =
                    crate::broker::get_member(&observer, binding.director_id, binding.fleet_id)
                        .unwrap()
                        .unwrap();
                assert_eq!(fleet.name, "alpha");
                assert_eq!(fleet.director_member_id, binding.director_id);
                assert_eq!(director.name, "Director");
                assert_eq!(binding.placement.mux_window_name.as_deref(), Some(name));
                assert_eq!(binding.placement.mux_server, target.server);
                assert_eq!(binding.placement.mux_pane_id.as_deref(), Some(target.pane));
                assert_eq!(binding.placement.window_ordinal, 0);
                assert_eq!(binding.placement.column_side, ColumnSide::Left);
                assert_eq!(binding.placement, director.placement);
                assert_eq!(
                    crate::broker::director_placement(&observer, legacy).unwrap(),
                    previous
                );
                assert_eq!(runner.run_argvs(), target.calls(name));
                assert!(conn.is_autocommit());

                let payload_size = u32::from_be_bytes(reply[..4].try_into().unwrap()) as usize;
                assert_eq!(payload_size, reply.len() - 4);
                let payload: Value = serde_json::from_slice(&reply[4..]).unwrap();
                assert_eq!(payload["version"], 1);
                assert_eq!(payload["status"], "created");
                assert_eq!(payload["fleet_id"], fleet.fleet_id);
                assert_eq!(payload["created_at"], fleet.created_at);
                assert_eq!(payload["director"], crate::output::json::member(&director));
            }
        }

        #[test]
        fn verification_refusal_before_naming_creates_no_registry_rows() {
            let (_dir, mut conn) = database();
            let target = NamingTarget::new(MuxBackend::Tmux);
            let launch = target.launch(&conn);
            let runner = target.runner();
            let error = register_director(
                &mut conn,
                "alpha",
                &launch.session,
                runner.clone(),
                Deadline::new(),
                |_| Err(CafleetError::App("pane ownership lost".into())),
            )
            .unwrap_err()
            .into_error();
            assert!(error.message().contains("pane ownership lost"), "{error}");
            assert!(runner.run_argvs().is_empty());
            assert_empty_registration(&conn);
        }

        #[test]
        fn child_loss_in_final_verification_rolls_back_every_row_and_reports_the_rename() {
            let (_dir, mut conn) = database();
            let observer = Connection::open(conn.path().unwrap()).unwrap();
            let target = NamingTarget::new(MuxBackend::Tmux);
            let launch = target.launch(&conn);
            let runner = target.naming_replies("cafleet-1-0");
            let checks = std::cell::Cell::new(0);
            let result = register_director(
                &mut conn,
                "alpha",
                &launch.session,
                runner.clone(),
                Deadline::new(),
                |tx| {
                    checks.set(checks.get() + 1);
                    assert_empty_registration(&observer);
                    if checks.get() == 1 {
                        assert!(runner.run_argvs().is_empty());
                        return Ok(());
                    }
                    assert_eq!(runner.run_argvs(), target.calls("cafleet-1-0"));
                    let binding = launch.session.binding(tx)?.expect("staged binding");
                    assert_eq!(
                        binding.placement.mux_window_name.as_deref(),
                        Some("cafleet-1-0")
                    );
                    launch.stop_native();
                    Err(launch.session.binding(tx).unwrap_err())
                },
            );

            let error = result.unwrap_err().into_error();
            assert_eq!(checks.get(), 2);
            target.assert_diagnostic(&error, None);
            assert!(conn.is_autocommit());
            assert_empty_registration(&observer);
            assert!(!launch.session.registered(&conn).unwrap());
        }

        #[test]
        fn database_replacement_during_final_validation_rolls_back_and_allows_retry() {
            use crate::broker::runtime::database_identity;
            use crate::runtime::{ProcessIdentity, director_session::Session};
            use std::cell::OnceCell;
            use std::path::PathBuf;

            let (dir, mut conn) = database();
            conn.execute_batch("PRAGMA journal_mode=DELETE").unwrap();
            let selected = PathBuf::from(conn.path().unwrap());
            let replacement = dir.path().join("replacement.db");
            std::fs::copy(&selected, &replacement).unwrap();
            let original = database_identity(&conn).unwrap();
            let target = NamingTarget::new(MuxBackend::Tmux);
            let launch = target.launch(&conn);
            let runner = target.naming_replies("cafleet-1-0");
            let child = OnceCell::new();

            let failure = register_director(
                &mut conn,
                "alpha",
                &launch.session,
                runner.clone(),
                Deadline::new(),
                |tx| {
                    if runner.run_argvs().is_empty() {
                        assert_eq!(database_identity(tx)?, original);
                        return Ok(());
                    }
                    assert_eq!(runner.run_argvs(), target.calls("cafleet-1-0"));
                    let native = tx.query_row(
                        "SELECT native_pid,native_started_at FROM director_sessions",
                        [],
                        |row| {
                            Ok(ProcessIdentity {
                                pid: row.get(0)?,
                                start_identity: row.get(1)?,
                            })
                        },
                    )?;
                    child.set(native).unwrap();
                    std::fs::rename(&replacement, &selected).unwrap();
                    assert!(crate::db::database_file_moved(tx)?);
                    launch.session.binding(tx).map(|_| ())
                },
            )
            .unwrap_err();
            let RegistrationFailure::RolledBack(error) = failure else {
                panic!("a refusal before COMMIT must roll back: {failure:?}");
            };
            target.assert_diagnostic(&error, Some("database"));
            assert!(conn.is_autocommit());
            assert_empty_registration(&conn);
            drop(conn);

            let url = format!("sqlite:///{}", selected.display());
            let mut replacement = crate::db::connect(&url).unwrap();
            let current = database_identity(&replacement).unwrap();
            assert_eq!(current["canonical_path"], original["canonical_path"]);
            assert_eq!(current["instance_id"], original["instance_id"]);
            assert_ne!(current["inode"], original["inode"]);
            assert_empty_registration(&replacement);

            let retry = Session::new(
                &replacement,
                child
                    .get()
                    .expect("final validation observed the original child"),
                launch.session.agent,
                &launch.session.backend,
                launch.session.server.clone(),
                launch.session.context.clone(),
            )
            .unwrap();
            register_director(
                &mut replacement,
                "alpha",
                &retry,
                target.naming_replies("cafleet-1-0"),
                Deadline::new(),
                |tx| {
                    assert_eq!(database_identity(tx)?, current);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(retry.binding(&replacement).unwrap().unwrap().fleet_id, 1);
        }

        #[test]
        fn aborted_commit_reconciles_as_rollback_and_allows_retry() {
            let (_dir, mut conn) = database();
            let target = NamingTarget::new(MuxBackend::Tmux);
            let launch = target.launch(&conn);
            conn.commit_hook(Some(|| true)).unwrap();
            let runner = target.naming_replies("cafleet-1-0");
            let failure = register_director(
                &mut conn,
                "alpha",
                &launch.session,
                runner.clone(),
                Deadline::new(),
                |_| Ok(()),
            )
            .unwrap_err();
            conn.commit_hook(None::<fn() -> bool>).unwrap();
            let RegistrationFailure::Reconcile(error) = failure else {
                panic!("the failed commit needs reconciliation: {failure:?}");
            };
            target.assert_diagnostic(&error, Some("unconfirmed"));
            assert_empty_registration(&conn);
            assert!(!launch.session.registered(&conn).unwrap());
            assert_eq!(runner.run_argvs(), target.calls("cafleet-1-0"));

            register(&mut conn, &launch, target.naming_replies("cafleet-1-0")).unwrap();
            assert_eq!(launch.session.binding(&conn).unwrap().unwrap().fleet_id, 1);
        }

        #[test]
        fn an_oversized_success_response_rolls_back_before_final_verification() {
            let (_dir, mut conn) = database();
            let session = "x".repeat(65_536);
            let target = NamingTarget {
                session: &session,
                ..NamingTarget::new(MuxBackend::Tmux)
            };
            let launch = target.launch(&conn);
            let runner = target.naming_replies("cafleet-1-0");
            let checks = std::cell::Cell::new(0);
            register_director(
                &mut conn,
                "alpha",
                &launch.session,
                runner.clone(),
                Deadline::new(),
                |_| {
                    assert_eq!(checks.replace(checks.get() + 1), 0);
                    Ok(())
                },
            )
            .unwrap_err();
            assert_eq!(checks.get(), 1);
            assert_eq!(runner.run_argvs(), target.calls("cafleet-1-0"));
            assert_empty_registration(&conn);
        }

        #[test]
        fn expiry_in_final_verification_rolls_back_and_reports_the_applied_rename() {
            use std::time::{Duration, Instant};

            let (_dir, mut conn) = database();
            let target = NamingTarget::new(MuxBackend::Herdr);
            let launch = target.launch(&conn);
            let runner = target.naming_replies("cafleet-1-0");
            let deadline = Deadline::until(Instant::now() + Duration::from_secs(1));
            let error = register_director(
                &mut conn,
                "alpha",
                &launch.session,
                runner.clone(),
                deadline,
                |_| {
                    if !runner.run_argvs().is_empty() {
                        std::thread::sleep(deadline.remaining()? + Duration::from_millis(1));
                    }
                    Ok(())
                },
            )
            .unwrap_err()
            .into_error();
            assert_eq!(runner.run_argvs(), target.calls("cafleet-1-0"));
            target.assert_diagnostic(&error, Some("deadline"));
            assert_empty_registration(&conn);
            assert!(conn.is_autocommit());
        }

        #[test]
        fn each_naming_command_uses_the_remaining_registration_budget() {
            use std::time::{Duration, Instant};

            struct NamingProbe {
                runner: Rc<FakeRunner>,
                deadline: Deadline,
                observer: Connection,
            }

            impl CommandRunner for NamingProbe {
                fn binary_exists(&self, name: &str) -> bool {
                    self.runner.binary_exists(name)
                }

                fn run(&self, argv: &[String]) -> Result<String, RunError> {
                    panic!("unbounded naming command: {argv:?}");
                }

                fn run_for(&self, argv: &[String], timeout: Duration) -> Result<String, RunError> {
                    assert!(
                        timeout <= self.deadline.remaining().unwrap() + Duration::from_millis(10)
                    );
                    assert_empty_registration(&self.observer);
                    let error = self.observer.execute_batch("BEGIN IMMEDIATE").unwrap_err();
                    assert_eq!(
                        error.sqlite_error_code(),
                        Some(rusqlite::ErrorCode::DatabaseBusy)
                    );
                    self.runner.run(argv)
                }
            }

            let (_dir, mut conn) = database();
            let observer = Connection::open(conn.path().unwrap()).unwrap();
            observer.busy_timeout(Duration::ZERO).unwrap();
            let target = NamingTarget::new(MuxBackend::Herdr);
            let launch = target.launch(&conn);
            let deadline = Deadline::until(Instant::now() + Duration::from_secs(2));
            let runner = Rc::new(NamingProbe {
                runner: target.naming_replies("cafleet-1-0"),
                deadline,
                observer,
            });
            register_director(
                &mut conn,
                "alpha",
                &launch.session,
                runner.clone(),
                deadline,
                |_| Ok(()),
            )
            .unwrap();
            assert_eq!(runner.runner.run_argvs(), target.calls("cafleet-1-0"));
            runner
                .observer
                .execute_batch("BEGIN IMMEDIATE; ROLLBACK")
                .unwrap();
        }

        #[test]
        fn a_failed_tmux_window_name_read_registers_nothing() {
            for reply in ["\n", "@1\n", "@2|main\n"] {
                let (_dir, mut conn) = database();
                let target = NamingTarget::new(MuxBackend::Tmux);
                let launch = target.launch(&conn);
                let runner = target.runner();
                runner.succeed(1);
                runner.respond(Ok(reply.to_string()));
                let error = refused(&mut conn, &launch, runner.clone());
                assert!(
                    error
                        .to_string()
                        .contains("unexpected tmux display-message output: "),
                    "{reply:?}: {error}"
                );
                assert_eq!(runner.run_argvs().len(), 2, "{reply:?}");
            }
        }

        #[test]
        fn a_failed_herdr_window_name_read_registers_nothing() {
            for (reply, expected) in [
                (
                    Err(crate::multiplexer::RunError::Failed {
                        stderr: crate::multiplexer::test_support::herdr_error_stderr(
                            "tab_not_found",
                        ),
                    }),
                    "tab_not_found",
                ),
                (
                    Ok(herdr_envelope(
                        serde_json::json!({"tab": {"tab_id": "w4:t1"}}),
                    )),
                    "herdr tab get missing 'label' field",
                ),
            ] {
                let (_dir, mut conn) = database();
                let target = NamingTarget::new(MuxBackend::Herdr);
                let launch = target.launch(&conn);
                let runner = target.runner();
                runner.respond(Ok(target.renamed()));
                runner.respond(reply);
                let error = refused(&mut conn, &launch, runner.clone());
                assert!(error.to_string().contains(expected), "{error}");
            }
        }

        #[test]
        fn rename_and_readback_command_failures_roll_back_and_stop_immediately() {
            for backend in [MuxBackend::Tmux, MuxBackend::Herdr] {
                for (failed_call, cause) in [(1, "rename denied"), (2, "readback denied")] {
                    let (_dir, mut conn) = database();
                    let target = NamingTarget::new(backend);
                    let launch = target.launch(&conn);
                    let runner = target.runner();
                    if failed_call == 2 {
                        runner.respond(Ok(target.renamed()));
                    }
                    runner.respond(Err(crate::multiplexer::RunError::Failed {
                        stderr: cause.into(),
                    }));
                    let error = refused(&mut conn, &launch, runner.clone());
                    target.assert_diagnostic(&error, Some(cause));
                    assert_eq!(
                        runner.run_argvs(),
                        target.calls("cafleet-1-0")[..failed_call]
                    );
                }
            }
        }

        #[test]
        fn successful_readback_requires_the_exact_canonical_name() {
            for backend in [MuxBackend::Tmux, MuxBackend::Herdr] {
                for name in [
                    "",
                    "main",
                    "cafleet-2-0",
                    "cafleet-1-0 ",
                    "cafleet-1-0\r",
                    "cafleet-1-0\n",
                ] {
                    let (_dir, mut conn) = database();
                    let target = NamingTarget::new(backend);
                    let launch = target.launch(&conn);
                    let runner = target.runner();
                    runner.respond(Ok(target.renamed()));
                    runner.respond(Ok(target.name_reply(name)));
                    let error = refused(&mut conn, &launch, runner.clone());
                    target.assert_diagnostic(&error, None);
                    assert_eq!(
                        runner.run_argvs(),
                        target.calls("cafleet-1-0")[..2],
                        "{name:?}"
                    );
                }
            }
        }

        #[test]
        fn director_context_must_still_match_after_renaming() {
            for backend in [MuxBackend::Tmux, MuxBackend::Herdr] {
                let changed = match backend {
                    MuxBackend::Tmux => vec![
                        Ok("other|@1|%5\n".into()),
                        Ok("main|@2|%5\n".into()),
                        Ok("main|@1|%6\n".into()),
                        Ok("||\n".into()),
                        Err(crate::multiplexer::RunError::Failed {
                            stderr: "context denied".into(),
                        }),
                    ],
                    MuxBackend::Herdr => vec![
                        Ok(herdr_context("w9", "w4:t1", "w4:p3N")),
                        Ok(herdr_context("w4", "w4:t2", "w4:p3N")),
                        Ok(herdr_context("w4", "w4:t1", "w4:p4N")),
                        Err(crate::multiplexer::RunError::Failed {
                            stderr: crate::multiplexer::test_support::herdr_error_stderr(
                                "pane_not_found",
                            ),
                        }),
                        Err(crate::multiplexer::RunError::Failed {
                            stderr: "context denied".into(),
                        }),
                    ],
                };
                for (index, reply) in changed.into_iter().enumerate() {
                    let (_dir, mut conn) = database();
                    let target = NamingTarget::new(backend);
                    let launch = target.launch(&conn);
                    let runner = target.runner();
                    runner.respond(Ok(target.renamed()));
                    runner.respond(Ok(target.name_reply("cafleet-1-0")));
                    runner.respond(reply);
                    let error = refused(&mut conn, &launch, runner.clone());
                    let cause = if index == 4 {
                        "context denied"
                    } else {
                        "Director pane context changed during window naming"
                    };
                    target.assert_diagnostic(&error, Some(cause));
                    assert_eq!(runner.run_argvs(), target.calls("cafleet-1-0"));
                    assert!(!launch.session.registered(&conn).unwrap(), "{error}");
                }
            }
        }

        #[test]
        fn registration_insert_failures_leave_the_applied_name_and_director_pane_in_place() {
            for backend in [MuxBackend::Tmux, MuxBackend::Herdr] {
                for trigger in [
                    "BEFORE INSERT ON director_sessions",
                    "BEFORE INSERT ON members",
                    "BEFORE INSERT ON member_placements",
                    "BEFORE UPDATE OF director_member_id ON fleets",
                ] {
                    let (_dir, mut conn) = database();
                    conn.execute_batch(&format!("CREATE TRIGGER fail_registration {trigger} BEGIN SELECT RAISE(ABORT, 'registration failure'); END;")).unwrap();
                    let target = NamingTarget::new(backend);
                    let launch = target.launch(&conn);
                    let runner = target.runner();
                    runner.respond(Ok(target.renamed()));
                    runner.respond(Ok(target.name_reply("cafleet-1-0")));
                    runner.respond(Ok(target.context()));
                    let error = refused(&mut conn, &launch, runner.clone());
                    target.assert_diagnostic(&error, Some("registration failure"));
                    assert_eq!(runner.run_argvs(), target.calls("cafleet-1-0"), "{trigger}");
                }
            }
        }

        #[test]
        fn fleet_row_insertion_failure_stops_before_renaming() {
            for backend in [MuxBackend::Tmux, MuxBackend::Herdr] {
                let (_dir, mut conn) = database();
                conn.execute_batch("CREATE TRIGGER fail_registration BEFORE INSERT ON fleets BEGIN SELECT RAISE(ABORT, 'fleet insertion failure'); END;").unwrap();
                let target = NamingTarget::new(backend);
                let launch = target.launch(&conn);
                let runner = target.runner();
                let error = refused(&mut conn, &launch, runner.clone());
                assert!(
                    error.message().contains("fleet insertion failure"),
                    "{error}"
                );
                assert!(runner.run_argvs().is_empty());
            }
        }
    }
}
