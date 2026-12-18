use crate::broker;
use crate::broker::CreatedFleet;
use crate::broker::DeletedFleet;
use crate::broker::DeletedMember;
use crate::broker::MemberRecord;
use crate::broker::PLACEMENT_COLUMNS;
use crate::broker::Placement;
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
use crate::multiplexer::caller;
use crate::multiplexer::caller::CallerMux;
use crate::multiplexer::caller::Verification;
use crate::multiplexer::layout::fleet_window_name;
use crate::output::format_fleet_create;
use crate::output::format_fleet_delete;
use crate::output::format_fleet_list;
use crate::output::format_fleet_show;
use crate::pane_lock::PaneLock;
use crate::pane_lock::lock_deletion;
use crate::pane_lock::lock_path;
use crate::runtime::ProcessTable;
use crate::runtime::SystemProcessTable;
use crate::runtime::director_session::{Registration, require_complete};
use crate::runtime::system::SystemRunner;
use crate::time::Deadline;
use clap::Subcommand;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashMap;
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
        /// The Director's pane; its tmux %N or herdr <workspace>:<pane> form selects the multiplexer [default: the caller's TMUX_PANE or HERDR_PANE_ID, verified against the caller's process ancestry]
        #[arg(long, value_name = "PANE_ID")]
        pane: Option<String>,
        /// The Director's tmux socket path or herdr session [default: the caller's server on the pane's multiplexer]
        #[arg(long = "mux-server", value_name = "SERVER", requires = "pane")]
        mux_server: Option<String>,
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
        FleetCommand::Create {
            name,
            coding_agent,
            pane,
            mux_server,
            json,
        } => create(
            conn,
            CreateRequest {
                name: &name,
                agent: coding_agent,
                pane,
                mux_server,
            },
            json,
        ),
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

pub(crate) struct CreateRequest<'a> {
    pub(crate) name: &'a str,
    pub(crate) agent: CodingAgent,
    pub(crate) pane: Option<String>,
    pub(crate) mux_server: Option<String>,
}

fn create(
    conn: &mut Connection,
    request: CreateRequest<'_>,
    json: bool,
) -> Result<(), CafleetError> {
    let env = crate::multiplexer::caller_env()?;
    let fleet = create_with(
        conn,
        request,
        &env,
        Rc::new(SystemRunner),
        &SystemProcessTable,
    )?;
    emit(
        json,
        || crate::output::json::created_fleet(&fleet),
        || format_fleet_create(&fleet),
    )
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

fn refusal(body: String) -> CafleetError {
    CafleetError::App(format!("cafleet fleet create {body}"))
}

/// Every external read is injected; tests call this directly.
pub(crate) fn create_with(
    conn: &mut Connection,
    request: CreateRequest<'_>,
    env: &HashMap<String, String>,
    runner: Rc<dyn CommandRunner>,
    table: &dyn ProcessTable,
) -> Result<CreatedFleet, CafleetError> {
    let ancestry = caller::walk(table);
    let registration = Registration::discover(conn, &ancestry, table, request.agent)?;
    let (target, pane) = match (&registration, request.pane) {
        (Some(registration), pane) => {
            let session = &registration.session;
            if pane.as_ref().is_some_and(|p| p != &session.context.pane_id)
                || request
                    .mux_server
                    .as_ref()
                    .is_some_and(|s| s != &session.server)
            {
                return Err(refusal("placement does not match cafleet launch".into()));
            }
            let pane = session.context.pane_id.clone();
            (
                caller::resolve_pane_mux(&pane, Some(session.server.clone()), env, runner)?,
                pane,
            )
        }
        (None, Some(pane)) => (
            caller::resolve_pane_mux(&pane, request.mux_server, env, runner)?,
            pane,
        ),
        (None, None) => verified_env_pane(env, runner, table, &ancestry)?,
    };
    require_complete(&ancestry)?;
    let context = target.mux.pane_context(&pane)?.ok_or_else(|| {
        CafleetError::App(format!(
            "pane {pane} was not found on the {} server {}; pass --pane and --mux-server for the Director's pane",
            target.backend.name(),
            target.server
        ))
    })?;
    if let Some(launch) = &registration {
        if target.backend.name() != launch.session.backend || context != launch.session.context {
            return Err(refusal("pane context does not match cafleet launch".into()));
        }
        if !matches!(
            caller::verify_pane(target.mux.as_ref(), table, &ancestry, &pane)?,
            Verification::Verified
        ) {
            return Err(refusal("cannot verify cafleet launch pane".into()));
        }
    }
    let mut attempted_fleet_id = None;
    let result = broker::register_fleet(conn, request.name, |tx, fleet_id| {
        if let Some(launch) = &registration {
            launch.require_unbound(tx)?;
        }
        let window_name = fleet_window_name(fleet_id, 0);
        attempted_fleet_id = Some(fleet_id);
        let mux = target.mux.bounded(Deadline::new());
        mux.rename_window(&context.window_id, &window_name)?;
        let actual_name = mux.window_name(&context.window_id)?;
        if actual_name != window_name {
            return Err(CafleetError::App(format!(
                "Director window name verification failed: expected {window_name:?}, found {actual_name:?}"
            )));
        }
        let actual_context = mux.pane_context(&pane)?;
        if actual_context.as_ref() != Some(&context) {
            return Err(CafleetError::App(format!(
                "Director pane context changed during window naming: expected {}, found {}",
                pane_context_text(Some(&context)),
                pane_context_text(actual_context.as_ref())
            )));
        }
        if let Some(launch) = &registration {
            launch.bind(tx, fleet_id)?;
        }
        Ok(NewPlacement::director(
            target.backend.name().into(),
            context.session.clone(),
            request.agent.name().into(),
            target.server.clone(),
            PlacementPane {
                mux_window_id: context.window_id.clone(),
                mux_window_name: window_name,
                mux_pane_id: context.pane_id.clone(),
            },
        ))
    });
    result.map_err(|error| {
        let Some(fleet_id) = attempted_fleet_id else {
            return error;
        };
        let inspection = match target.backend {
            MuxBackend::Tmux => format!(
                "tmux -S {:?} display-message -p -t {:?} '#{{window_id}}|#{{window_name}}'",
                target.server, context.window_id
            ),
            MuxBackend::Herdr => format!(
                "herdr --session {:?} tab get {:?}",
                target.server, context.window_id
            ),
        };
        let error = if let Some(launch) = &registration {
            match launch.session.binding(conn) {
                Ok(Some(binding)) => error.with_diagnostic(format!(
                    "cafleet launch is bound to fleet {} director={}; inspect 'cafleet fleet list' before retrying",
                    binding.fleet_id,binding.director_id
                )),
                Ok(None) => error,
                Err(cause) => error.with_diagnostic(format!("cannot confirm registration: {cause}; check 'cafleet fleet list' with the selected database")),
            }
        } else {
            error
        };
        error.with_diagnostic(format!(
            "fleet create naming attempt: fleet_id={fleet_id} backend={} server={:?} window_id={:?} pane_id={:?} requested_name={:?}; the terminal name may have changed. Inspect 'cafleet fleet list' and `{inspection}`. The attempted fleet ID can be reused after rollback.",
            target.backend.name(),
            target.server,
            context.window_id,
            context.pane_id,
            fleet_window_name(fleet_id, 0)
        ))
    })
}

/// Steps 2–6 of `fleet create` without `--pane`: the caller's multiplexer and its verified pane.
pub(crate) fn verified_env_pane(
    env: &HashMap<String, String>,
    runner: Rc<dyn CommandRunner>,
    table: &dyn ProcessTable,
    ancestry: &caller::Ancestry,
) -> Result<(CallerMux, String), CafleetError> {
    if let Some(shared) = caller::shared_server(ancestry) {
        return Err(refusal(caller::shared_server_message(&shared)));
    }
    let lookup = |name: &str| env.get(name).filter(|value| !value.is_empty()).cloned();
    let backend = MuxBackend::detect(lookup).map_err(|_| {
        CafleetError::App("cafleet fleet create must be run inside a tmux or herdr session".into())
    })?;
    let pane =
        caller::env_pane(backend, env).ok_or_else(|| refusal(caller::unset_message(backend)))?;
    let mux = caller::resolve_env_mux(env, runner)?;
    match caller::verify_pane(mux.mux.as_ref(), table, ancestry, &pane.pane)? {
        Verification::Verified => Ok((mux, pane.pane)),
        Verification::Refused(refused) => {
            Err(refusal(caller::unverified_message(&pane, &refused, &mux)))
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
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
    /// The bounded multiplexer of the last pane close; layout restoration reads the window it
    /// recorded.
    closing: Option<Box<dyn Multiplexer>>,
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
        Ok(self
            .closing
            .insert(self.mux.bounded(deadline))
            .close_pane(pane, placement.concrete_window_id())?)
    }

    fn restore_layout(&mut self) -> Result<(), CafleetError> {
        Ok(self
            .closing
            .as_ref()
            .expect("layout restoration follows a pane close")
            .restore_after_close()?)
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
        |conn, snapshot, _guards| {
            if deletion_placements(conn, settings, fleet_id)? != *snapshot {
                return Ok(None);
            }
            let mut members = Vec::new();
            for target in snapshot.iter() {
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
    let mut remaining = locked.snapshot.clone();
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
                    PaneLock::try_acquire(&settings.database_url, placement)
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
        use crate::multiplexer::RunError;
        use crate::multiplexer::test_support::FakeRunner;
        let runner = FakeRunner::with_binary("tmux");
        let mux = crate::multiplexer::tmux::TmuxMultiplexer::for_server(
            runner.clone(),
            "/tmp/tmux-1000/default",
        );
        let mut host = crate::cli::fleet::MultiplexerDeletionHost::new(&mux);
        assert!(host.closing.is_none());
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
        assert!(host.closing.is_none());
        assert!(runner.run_argvs().is_empty());
        let fresh = crate::time::Deadline::until(
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        );
        let failed = |stderr: &str| {
            Err(RunError::Failed {
                stderr: stderr.into(),
            })
        };
        runner.respond(failed("server unavailable"));
        assert!(host.close_pane(&placement, fresh).is_err());
        assert!(host.closing.is_none());
        runner.succeed(1);
        host.close_pane(&placement, fresh).unwrap();
        runner.respond(Ok("%0|0\n".into()));
        host.restore_layout().unwrap();
        assert!(host.closing.is_none());
        let other = crate::broker::Placement {
            mux_window_id: Some("@8".into()),
            mux_pane_id: Some("%12".into()),
            ..placement
        };
        runner.respond(failed("can't find pane: %12"));
        host.close_pane(&other, fresh).unwrap();
        runner.respond(failed("layout unavailable"));
        assert!(host.restore_layout().is_err());
        assert!(host.closing.is_none());
        let tmux = |parts: &[&str]| {
            let mut call = crate::multiplexer::argv(&["tmux", "-S", "/tmp/tmux-1000/default"]);
            call.extend(crate::multiplexer::argv(parts));
            call
        };
        assert_eq!(
            runner.run_argvs(),
            vec![
                tmux(&["kill-pane", "-t", "%9"]),
                tmux(&["kill-pane", "-t", "%9"]),
                tmux(&["list-panes", "-t", "@5", "-F", "#{pane_id}|#{pane_left}"]),
                tmux(&["kill-pane", "-t", "%12"]),
                tmux(&["list-panes", "-t", "@8", "-F", "#{pane_id}|#{pane_left}"]),
            ],
            "each successful or missing close restores its own window once"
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

    mod create {
        use std::collections::HashMap;
        use std::rc::Rc;

        use rusqlite::Connection;
        use tempfile::TempDir;

        use crate::broker::CreatedFleet;
        use crate::broker::Placement;
        use crate::cli::fleet::CreateRequest;
        use crate::cli::fleet::create_with;
        use crate::coding_agent::CodingAgent;
        use crate::db::test_support::initialized_file_conn;
        use crate::error::CafleetError;
        use crate::multiplexer::MuxBackend;
        use crate::multiplexer::caller::CallerMux;
        use crate::multiplexer::caller::CallerPane;
        use crate::multiplexer::caller::Refusal;
        use crate::multiplexer::caller::shared_server_message;
        use crate::multiplexer::caller::unset_message;
        use crate::multiplexer::caller::unverified_message;
        use crate::multiplexer::layout::ColumnSide;
        use crate::multiplexer::test_support::FakeRunner;
        use crate::multiplexer::test_support::argv;
        use crate::multiplexer::test_support::env;
        use crate::multiplexer::test_support::herdr_envelope;
        use crate::runtime::ProcessTable;
        use crate::runtime::test_support::FixtureProcessTable;

        const TMUX_SOCKET: &str = "/tmp/tmux-1000/default";
        const RERUN_SOCKET: &str = "/tmp/tmux-0/default";
        const TMUX_ENV: &[(&str, &str)] = &[
            ("TMUX", "/tmp/tmux-1000/default,123,0"),
            ("TMUX_PANE", "%3"),
        ];
        const CONTEXT_FORMAT: &str = "#{session_name}|#{window_id}|#{pane_id}";
        const PROCESS_FORMAT: &str = "#{pane_id}|#{pane_pid}";
        const WINDOW_NAME_FORMAT: &str = "#{window_id}|#{window_name}";

        fn tab_label(tab: &str, label: &str) -> String {
            herdr_envelope(serde_json::json!({"tab": {"tab_id": tab, "label": label}}))
        }

        fn tmux_creation(runner: &FakeRunner, context: &str, window: &str, name: &str) {
            runner.respond(Ok(context.into()));
            runner.succeed(1);
            runner.respond(Ok(format!("{window}|{name}\n")));
            runner.respond(Ok(context.into()));
        }

        fn herdr_context(workspace: &str, tab: &str, pane: &str) -> String {
            herdr_envelope(serde_json::json!({
                "pane": {"workspace_id": workspace, "tab_id": tab, "pane_id": pane}
            }))
        }

        fn herdr_creation(runner: &FakeRunner, workspace: &str, tab: &str, pane: &str, name: &str) {
            runner.respond(Ok(herdr_context(workspace, tab, pane)));
            runner.respond(Ok(herdr_envelope(serde_json::json!({}))));
            runner.respond(Ok(tab_label(tab, name)));
            runner.respond(Ok(herdr_context(workspace, tab, pane)));
        }

        fn assert_stored_placement(conn: &Connection, fleet: &CreatedFleet) {
            assert_eq!(
                crate::broker::fleets::director_placement(conn, fleet.fleet_id).unwrap(),
                *director_placement(fleet)
            );
            assert_eq!(fleet.director.name, "Director");
            assert_eq!(director_placement(fleet).window_ordinal, 0);
            assert_eq!(director_placement(fleet).column_side, ColumnSide::Left);
            assert!(conn.is_autocommit());
        }

        struct NamingTarget {
            backend: MuxBackend,
            server: &'static str,
            pane: &'static str,
            window: &'static str,
        }

        impl NamingTarget {
            fn new(backend: MuxBackend) -> Self {
                match backend {
                    MuxBackend::Tmux => Self {
                        backend,
                        server: RERUN_SOCKET,
                        pane: "%5",
                        window: "@1",
                    },
                    MuxBackend::Herdr => Self {
                        backend,
                        server: "default",
                        pane: "w4:p3N",
                        window: "w4:t1",
                    },
                }
            }

            fn context(&self) -> String {
                match self.backend {
                    MuxBackend::Tmux => "main|@1|%5\n".into(),
                    MuxBackend::Herdr => herdr_context("w4", self.window, self.pane),
                }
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
                        tmux(
                            &["display-message", "-p", "-t", self.pane, CONTEXT_FORMAT],
                            self.server,
                        ),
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
                            command(&["pane", "current", "--pane", self.pane]),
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

        fn request(pane: Option<&str>, mux_server: Option<&str>) -> CreateRequest<'static> {
            CreateRequest {
                name: "alpha",
                agent: CodingAgent::Codex,
                pane: pane.map(str::to_owned),
                mux_server: mux_server.map(str::to_owned),
            }
        }

        fn fleet_rows(conn: &Connection) -> (i64, i64) {
            let count = |table: &str| {
                conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap()
            };
            (count("fleets"), count("members"))
        }

        fn director_placement(fleet: &CreatedFleet) -> &Placement {
            &fleet.director.placement
        }

        /// `30 → 20 → 10 → 1`; pid 20 is the Director pane's process.
        fn plain_chain() -> FixtureProcessTable {
            FixtureProcessTable::new(30)
                .process(30, 20, &["cafleet", "fleet", "create"])
                .process(20, 10, &["/bin/sh"])
                .process(10, 1, &["tmux", "new-session"])
        }

        /// Herdr pane A's shared Codex daemon chain from the evidence fixtures.
        fn herdr_daemon_chain() -> FixtureProcessTable {
            FixtureProcessTable::new(408076)
                .process(408076, 407596, &["cafleet", "fleet", "create"])
                .process(
                    407596,
                    407442,
                    &[
                        "/root/.codex/packages/app-server-daemon/releases/0.167.1-x86_64-unknown-linux-musl/bin/codex",
                        "app-server",
                        "--list",
                    ],
                )
                .process(
                    407442,
                    407363,
                    &[
                        "codex",
                        "--enable",
                        "daemon_auto_start",
                        "--dangerously-bypass-approvals-and-sandbox",
                        "<prompt>",
                    ],
                )
                .process(407363, 3340413, &["/bin/sh"])
                .process(
                    3340413,
                    1,
                    &[
                        "/root/.local/share/mise/installs/aqua-ogulcancelik-herdr/v0.9.5/herdr",
                        "server",
                    ],
                )
        }

        fn refused(
            conn: &mut Connection,
            request: CreateRequest<'_>,
            pairs: &[(&str, &str)],
            runner: &Rc<FakeRunner>,
            table: &dyn ProcessTable,
        ) -> CafleetError {
            let error = match create_with(conn, request, &env(pairs), runner.clone(), table) {
                Ok(fleet) => panic!("fleet create registered {fleet:?}"),
                Err(error) => error,
            };
            assert_eq!(error.exit_code(), 1, "{error}");
            assert_eq!(fleet_rows(conn), (0, 0), "{error}");
            assert_eq!(
                conn.query_row("SELECT COUNT(*) FROM member_placements", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
                0,
                "{error}"
            );
            assert!(conn.is_autocommit(), "{error}");
            error
        }

        fn tmux(parts: &[&str], server: &str) -> Vec<String> {
            let mut command = argv(&["tmux", "-S", server]);
            command.extend(argv(parts));
            command
        }

        fn caller_mux(backend: MuxBackend, server: &str) -> CallerMux {
            CallerMux {
                backend,
                server: server.to_string(),
                mux: backend.for_server(server, FakeRunner::without_binaries()),
            }
        }

        fn launch_mux(window_name: &str) -> Rc<FakeRunner> {
            let runner = FakeRunner::with_binary("tmux");
            runner.respond(Ok("main|@1|%5\n".into()));
            runner.respond(Ok(format!("%5|{}\n", std::process::id())));
            runner.succeed(1);
            runner.respond(Ok(format!("@1|{window_name}\n")));
            runner.respond(Ok("main|@1|%5\n".into()));
            runner
        }

        #[test]
        fn launch_uses_its_recorded_placement_and_binds_only_on_commit() {
            let (_dir, mut conn) = database();
            let launch = crate::runtime::director_session::test_support::Launch::new(&conn);
            let error = refused(
                &mut conn,
                request(None, None),
                &[],
                &launch_mux("unexpected"),
                &launch.table,
            );
            assert!(
                error.message().contains("window name verification failed"),
                "{error}"
            );
            assert!(launch.session.binding(&conn).unwrap().is_none());

            let fleet = create_with(
                &mut conn,
                request(None, None),
                &env(&[]),
                launch_mux("cafleet-1-0"),
                &launch.table,
            )
            .unwrap();
            let bound = launch.session.binding(&conn).unwrap().unwrap();
            assert_eq!(bound.placement, fleet.director.placement);
            let error = create_with(
                &mut conn,
                request(Some("%5"), Some("/tmp/test.sock")),
                &env(&[]),
                FakeRunner::without_binaries(),
                &launch.table,
            )
            .unwrap_err();
            assert!(
                error.message().contains(&format!(
                    "fleet {} director={}",
                    bound.fleet_id, bound.director_id
                )),
                "{error}"
            );
            assert_eq!(fleet_rows(&conn), (1, 1));
        }

        #[test]
        fn launch_rollback_after_unconfirmed_commit_allows_a_verified_retry() {
            let (_dir, mut conn) = database();
            let launch = crate::runtime::director_session::test_support::Launch::new(&conn);
            conn.commit_hook(Some(|| true)).unwrap();
            let request = request(Some("%5"), Some("/tmp/test.sock"));
            let error = refused(
                &mut conn,
                request,
                &[],
                &launch_mux("cafleet-1-0"),
                &launch.table,
            );
            conn.commit_hook(None::<fn() -> bool>).unwrap();
            assert!(error.message().contains("unconfirmed"), "{error}");
            assert!(error.message().contains("fleet list"), "{error}");
            assert!(launch.session.binding(&conn).unwrap().is_none());
            let bound = launch.bind(&mut conn);
            assert_eq!(bound.fleet_id, 1);
        }

        #[test]
        fn launch_rejects_mismatched_placement_or_backend_before_naming() {
            let (_dir, mut conn) = database();
            let launch = crate::runtime::director_session::test_support::Launch::new(&conn);
            for req in [
                request(Some("%6"), None),
                request(Some("%5"), Some("/tmp/other.sock")),
                CreateRequest {
                    agent: CodingAgent::Claude,
                    ..request(None, None)
                },
            ] {
                let error = refused(
                    &mut conn,
                    req,
                    &[],
                    &FakeRunner::without_binaries(),
                    &launch.table,
                );
                assert!(
                    error.message().contains("does not match cafleet launch"),
                    "{error}"
                );
            }
            assert!(launch.session.binding(&conn).unwrap().is_none());
        }

        #[test]
        fn an_explicit_tmux_pane_ignores_a_herdr_environment() {
            let (_dir, mut conn) = database();
            let runner = FakeRunner::with_binary("tmux");
            tmux_creation(&runner, "main|@1|%5\n", "@1", "cafleet-1-0");
            let fleet = create_with(
                &mut conn,
                request(Some("%5"), Some(RERUN_SOCKET)),
                &env(&[
                    ("HERDR_ENV", "1"),
                    ("HERDR_SESSION", "default"),
                    ("HERDR_PANE_ID", "w5:p1"),
                ]),
                runner.clone(),
                &plain_chain(),
            )
            .unwrap();
            let placement = director_placement(&fleet);
            assert_eq!(
                (
                    placement.backend.as_str(),
                    placement.mux_server.as_str(),
                    placement.mux_session.as_str(),
                    placement.mux_window_id.as_deref(),
                    placement.mux_window_name.as_deref(),
                    placement.window_ordinal,
                    placement.column_side,
                    placement.mux_pane_id.as_deref(),
                    placement.coding_agent.as_str(),
                ),
                (
                    "tmux",
                    RERUN_SOCKET,
                    "main",
                    Some("@1"),
                    Some("cafleet-1-0"),
                    0,
                    ColumnSide::Left,
                    Some("%5"),
                    "codex"
                )
            );
            assert_eq!(
                runner.run_argvs(),
                vec![
                    tmux(
                        &["display-message", "-p", "-t", "%5", CONTEXT_FORMAT],
                        RERUN_SOCKET
                    ),
                    tmux(&["rename-window", "-t", "@1", "cafleet-1-0"], RERUN_SOCKET),
                    tmux(
                        &["display-message", "-p", "-t", "@1", WINDOW_NAME_FORMAT],
                        RERUN_SOCKET
                    ),
                    tmux(
                        &["display-message", "-p", "-t", "%5", CONTEXT_FORMAT],
                        RERUN_SOCKET
                    ),
                ]
            );
            assert_eq!(fleet_rows(&conn), (1, 1));
            assert_stored_placement(&conn, &fleet);
        }

        #[test]
        fn a_director_pane_context_change_during_window_naming_renders_both_contexts_as_fields() {
            struct Case {
                name: &'static str,
                first_reply: &'static str,
                second_reply: &'static str,
                expected: &'static str,
            }
            let cases = [
                Case {
                    name: "the pane moved to another window",
                    first_reply: "main|@1|%5\n",
                    second_reply: "main|@2|%5\n",
                    expected: r#"Director pane context changed during window naming: expected session="main" window_id="@1" pane_id="%5", found session="main" window_id="@2" pane_id="%5""#,
                },
                Case {
                    name: "the pane left the server",
                    first_reply: "main|@1|%5\n",
                    second_reply: "main|@1|%9\n",
                    expected: r#"Director pane context changed during window naming: expected session="main" window_id="@1" pane_id="%5", found none"#,
                },
                Case {
                    name: "a session name that needs quoted-text escapes",
                    first_reply: "a\"b\\c|@1|%5\n",
                    second_reply: "a\"b\\c|@3|%5\n",
                    expected: r#"Director pane context changed during window naming: expected session="a\"b\\c" window_id="@1" pane_id="%5", found session="a\"b\\c" window_id="@3" pane_id="%5""#,
                },
            ];
            for case in cases {
                let (_dir, mut conn) = database();
                let runner = FakeRunner::with_binary("tmux");
                runner.respond(Ok(case.first_reply.into()));
                runner.succeed(1);
                runner.respond(Ok("@1|cafleet-1-0\n".into()));
                runner.respond(Ok(case.second_reply.into()));
                let error = refused(
                    &mut conn,
                    request(Some("%5"), Some(RERUN_SOCKET)),
                    &[],
                    &runner,
                    &plain_chain(),
                );
                let message = error.message();
                assert_eq!(
                    message.lines().next().unwrap(),
                    case.expected,
                    "{}",
                    case.name
                );
            }
        }

        #[test]
        fn an_explicit_herdr_pane_ignores_a_tmux_environment() {
            let (_dir, mut conn) = database();
            let runner = FakeRunner::with_binary("herdr");
            herdr_creation(&runner, "w4", "w4:t1", "w4:p3N", "cafleet-1-0");
            let fleet = create_with(
                &mut conn,
                request(Some("w4:p3N"), Some("default")),
                &env(TMUX_ENV),
                runner.clone(),
                &plain_chain(),
            )
            .unwrap();
            let placement = director_placement(&fleet);
            assert_eq!(
                (
                    placement.backend.as_str(),
                    placement.mux_server.as_str(),
                    placement.mux_session.as_str(),
                    placement.mux_window_id.as_deref(),
                    placement.mux_window_name.as_deref(),
                    placement.mux_pane_id.as_deref(),
                ),
                (
                    "herdr",
                    "default",
                    "w4",
                    Some("w4:t1"),
                    Some("cafleet-1-0"),
                    Some("w4:p3N")
                )
            );
            assert_eq!(
                runner.run_argvs(),
                vec![
                    argv(&[
                        "herdr",
                        "--session",
                        "default",
                        "pane",
                        "current",
                        "--pane",
                        "w4:p3N",
                    ]),
                    argv(&[
                        "herdr",
                        "--session",
                        "default",
                        "tab",
                        "rename",
                        "w4:t1",
                        "cafleet-1-0",
                    ]),
                    argv(&["herdr", "--session", "default", "tab", "get", "w4:t1"]),
                    argv(&[
                        "herdr",
                        "--session",
                        "default",
                        "pane",
                        "current",
                        "--pane",
                        "w4:p3N",
                    ]),
                ]
            );
            assert_stored_placement(&conn, &fleet);
        }

        #[test]
        fn an_explicit_pane_missing_from_its_server_reports_pane_not_found() {
            let (_dir, mut conn) = database();
            let runner = FakeRunner::with_binary("tmux");
            runner.respond(Ok("||\n".to_string()));
            let error = refused(
                &mut conn,
                request(Some("%5"), Some(RERUN_SOCKET)),
                &[],
                &runner,
                &plain_chain(),
            );
            assert_eq!(
                error.to_string(),
                "pane %5 was not found on the tmux server /tmp/tmux-0/default; pass --pane and --mux-server for the Director's pane"
            );
        }

        #[test]
        fn a_malformed_pane_fails_before_any_mux_command() {
            let (_dir, mut conn) = database();
            let runner = FakeRunner::with_binary("tmux");
            let error = refused(
                &mut conn,
                request(Some("12"), Some(RERUN_SOCKET)),
                TMUX_ENV,
                &runner,
                &plain_chain(),
            );
            assert_eq!(
                error.to_string(),
                "--pane 12 is neither a tmux pane ID (%N) nor a herdr pane ID (<workspace>:<pane>)"
            );
            assert!(runner.events().is_empty());
        }

        #[test]
        fn a_cross_multiplexer_caller_is_refused_without_commands_then_the_rerun_registers_tmux() {
            let (_dir, mut conn) = database();
            let herdr_pane_a = [
                ("HERDR_ENV", "1"),
                ("HERDR_SESSION", "default"),
                ("HERDR_PANE_ID", "w5:p1"),
            ];
            let runner = FakeRunner::without_binaries();
            let error = refused(
                &mut conn,
                request(None, None),
                &herdr_pane_a,
                &runner,
                &herdr_daemon_chain(),
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "cafleet fleet create {}",
                    shared_server_message(&crate::multiplexer::caller::SharedServer {
                        label: "codex app-server".to_string(),
                        pid: 407596,
                    })
                )
            );
            assert!(runner.events().is_empty());

            let runner = FakeRunner::with_binary("tmux");
            tmux_creation(&runner, "main|@2|%5\n", "@2", "cafleet-1-0");
            let fleet = create_with(
                &mut conn,
                request(Some("%5"), Some(RERUN_SOCKET)),
                &env(&herdr_pane_a),
                runner.clone(),
                &herdr_daemon_chain(),
            )
            .unwrap();
            let placement = director_placement(&fleet);
            assert_eq!(
                (
                    placement.backend.as_str(),
                    placement.mux_server.as_str(),
                    placement.mux_pane_id.as_deref(),
                ),
                ("tmux", RERUN_SOCKET, Some("%5"))
            );
            let calls = runner.run_argvs();
            assert!(!calls.is_empty());
            for call in calls {
                assert_eq!(call[..3], argv(&["tmux", "-S", RERUN_SOCKET]), "{call:?}");
            }
        }

        #[test]
        fn a_shared_server_refuses_before_multiplexer_detection() {
            let (_dir, mut conn) = database();
            let runner = FakeRunner::without_binaries();
            let error = refused(
                &mut conn,
                request(None, None),
                &[],
                &runner,
                &herdr_daemon_chain(),
            );
            assert!(
                error
                    .to_string()
                    .starts_with("cafleet fleet create cannot verify this session's pane: a shared codex app-server server (pid 407596)"),
                "{error}"
            );
            assert!(runner.events().is_empty());
        }

        #[test]
        fn a_caller_outside_any_multiplexer_keeps_the_detection_message() {
            let empty: &[(&str, &str)] = &[];
            for pairs in [
                empty,
                &[("HERDR_ENV", "1"), ("TMUX", "/tmp/tmux-1000/default,123,0")],
            ] {
                let (_dir, mut conn) = database();
                let runner = FakeRunner::without_binaries();
                let error = refused(
                    &mut conn,
                    request(None, None),
                    pairs,
                    &runner,
                    &plain_chain(),
                );
                assert_eq!(
                    error.to_string(),
                    "cafleet fleet create must be run inside a tmux or herdr session",
                    "{pairs:?}"
                );
            }
        }

        #[test]
        fn an_unset_env_pane_names_the_user_run_command_for_its_backend() {
            for (backend, pairs) in [
                (
                    MuxBackend::Tmux,
                    &[("TMUX", "/tmp/tmux-1000/default,123,0"), ("TMUX_PANE", "")][..],
                ),
                (MuxBackend::Herdr, &[("HERDR_ENV", "1")][..]),
            ] {
                let (_dir, mut conn) = database();
                let runner = FakeRunner::with_binary(backend.name());
                let error = refused(
                    &mut conn,
                    request(None, None),
                    pairs,
                    &runner,
                    &plain_chain(),
                );
                assert_eq!(
                    error.to_string(),
                    format!("cafleet fleet create {}", unset_message(backend))
                );
                assert!(runner.events().is_empty(), "{backend:?}");
            }
        }

        #[test]
        fn each_unverified_env_pane_refuses_with_its_cause() {
            let unreadable = "cannot read /proc/412/stat: Permission denied (os error 13)";
            for (table, pane_pid, refusal) in [
                (plain_chain(), None, Refusal::PaneNotFound),
                (
                    plain_chain().nested(),
                    Some(20),
                    Refusal::NestedPidNamespace,
                ),
                (
                    FixtureProcessTable::new(30)
                        .process(30, 412, &["cafleet"])
                        .unreadable(412, unreadable),
                    Some(99),
                    Refusal::ProcessUnreadable {
                        cause: unreadable.to_string(),
                    },
                ),
                (
                    FixtureProcessTable::new(30).process(30, 20, &["cafleet"]),
                    Some(99),
                    Refusal::WalkStopped { pid: 20 },
                ),
                (
                    plain_chain(),
                    Some(99),
                    Refusal::PaneNotAncestor { pane_pid: 99 },
                ),
            ] {
                let (_dir, mut conn) = database();
                let runner = FakeRunner::with_binary("tmux");
                runner.respond(Ok(match pane_pid {
                    Some(pid) => format!("%3|{pid}\n"),
                    None => "|\n".to_string(),
                }));
                let error = refused(&mut conn, request(None, None), TMUX_ENV, &runner, &table);
                let caller = CallerPane {
                    variable: "TMUX_PANE",
                    pane: "%3".to_string(),
                };
                assert_eq!(
                    error.to_string(),
                    format!(
                        "cafleet fleet create {}",
                        unverified_message(
                            &caller,
                            &refusal,
                            &caller_mux(MuxBackend::Tmux, TMUX_SOCKET)
                        )
                    )
                );
                assert_eq!(
                    runner.run_argvs(),
                    vec![tmux(
                        &["display-message", "-p", "-t", "%3", PROCESS_FORMAT],
                        TMUX_SOCKET
                    )]
                );
            }
        }

        #[test]
        fn a_verified_tmux_env_pane_registers_its_context() {
            let (_dir, mut conn) = database();
            let runner = FakeRunner::with_binary("tmux");
            runner.respond(Ok("%3|20\n".to_string()));
            tmux_creation(&runner, "main|@1|%3\n", "@1", "cafleet-1-0");
            let fleet = create_with(
                &mut conn,
                request(None, None),
                &env(TMUX_ENV),
                runner.clone(),
                &plain_chain(),
            )
            .unwrap();
            let placement = director_placement(&fleet);
            assert_eq!(
                (
                    placement.backend.as_str(),
                    placement.mux_server.as_str(),
                    placement.mux_session.as_str(),
                    placement.mux_window_id.as_deref(),
                    placement.mux_window_name.as_deref(),
                    placement.mux_pane_id.as_deref(),
                    placement.coding_agent.as_str(),
                ),
                (
                    "tmux",
                    TMUX_SOCKET,
                    "main",
                    Some("@1"),
                    Some("cafleet-1-0"),
                    Some("%3"),
                    "codex"
                )
            );
            assert_eq!(
                runner.run_argvs(),
                vec![
                    tmux(
                        &["display-message", "-p", "-t", "%3", PROCESS_FORMAT],
                        TMUX_SOCKET
                    ),
                    tmux(
                        &["display-message", "-p", "-t", "%3", CONTEXT_FORMAT],
                        TMUX_SOCKET
                    ),
                    tmux(&["rename-window", "-t", "@1", "cafleet-1-0"], TMUX_SOCKET),
                    tmux(
                        &["display-message", "-p", "-t", "@1", WINDOW_NAME_FORMAT],
                        TMUX_SOCKET
                    ),
                    tmux(
                        &["display-message", "-p", "-t", "%3", CONTEXT_FORMAT],
                        TMUX_SOCKET
                    ),
                ]
            );
            assert_eq!(fleet_rows(&conn), (1, 1));
            assert_stored_placement(&conn, &fleet);
        }

        #[test]
        fn a_verified_herdr_env_pane_registers_its_context() {
            let (_dir, mut conn) = database();
            let runner = FakeRunner::with_binary("herdr");
            runner.respond(Ok(herdr_envelope(
                serde_json::json!({"process_info": {"shell_pid": 20}}),
            )));
            herdr_creation(&runner, "w4", "w4:t1", "w4:p3N", "cafleet-1-0");
            let fleet = create_with(
                &mut conn,
                request(None, None),
                &env(&[
                    ("HERDR_ENV", "1"),
                    ("HERDR_SESSION", "work"),
                    ("HERDR_PANE_ID", "w4:p3N"),
                ]),
                runner.clone(),
                &plain_chain(),
            )
            .unwrap();
            let placement = director_placement(&fleet);
            assert_eq!(
                (
                    placement.backend.as_str(),
                    placement.mux_server.as_str(),
                    placement.mux_session.as_str(),
                    placement.mux_window_id.as_deref(),
                    placement.mux_window_name.as_deref(),
                    placement.mux_pane_id.as_deref(),
                ),
                (
                    "herdr",
                    "work",
                    "w4",
                    Some("w4:t1"),
                    Some("cafleet-1-0"),
                    Some("w4:p3N")
                )
            );
            let selector = argv(&["herdr", "--session", "work", "pane"]);
            let calls = runner.run_argvs();
            assert_eq!(calls.len(), 5);
            assert_eq!(calls[0][..4], selector);
            assert_eq!(calls[0][4], "process-info");
            assert_eq!(calls[1][..4], selector);
            assert_eq!(calls[1][4], "current");
            assert_eq!(
                calls[2],
                argv(&[
                    "herdr",
                    "--session",
                    "work",
                    "tab",
                    "rename",
                    "w4:t1",
                    "cafleet-1-0",
                ])
            );
            assert_eq!(
                calls[3],
                argv(&["herdr", "--session", "work", "tab", "get", "w4:t1"])
            );
            assert_eq!(
                calls[4],
                argv(&[
                    "herdr",
                    "--session",
                    "work",
                    "pane",
                    "current",
                    "--pane",
                    "w4:p3N"
                ])
            );
            assert_stored_placement(&conn, &fleet);
        }

        #[test]
        fn a_failed_tmux_window_name_read_registers_nothing() {
            for reply in ["\n", "@1\n", "@2|main\n"] {
                let (_dir, mut conn) = database();
                let runner = FakeRunner::with_binary("tmux");
                runner.respond(Ok("main|@1|%5\n".to_string()));
                runner.succeed(1);
                runner.respond(Ok(reply.to_string()));
                let error = refused(
                    &mut conn,
                    request(Some("%5"), Some(RERUN_SOCKET)),
                    &[],
                    &runner,
                    &plain_chain(),
                );
                assert!(
                    error
                        .to_string()
                        .contains("unexpected tmux display-message output: "),
                    "{reply:?}: {error}"
                );
                assert_eq!(runner.run_argvs().len(), 3, "{reply:?}");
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
                let runner = FakeRunner::with_binary("herdr");
                runner.respond(Ok(herdr_envelope(serde_json::json!({
                    "pane": {"workspace_id": "w4", "tab_id": "w4:t1", "pane_id": "w4:p3N"}
                }))));
                runner.respond(Ok(herdr_envelope(serde_json::json!({}))));
                runner.respond(reply);
                let error = refused(
                    &mut conn,
                    request(Some("w4:p3N"), Some("default")),
                    &[],
                    &runner,
                    &plain_chain(),
                );
                assert!(error.to_string().contains(expected), "{error}");
            }
        }

        #[test]
        fn post_insert_naming_shares_one_budget_and_releases_the_writer_after_each_stall() {
            use crate::multiplexer::{CommandRunner, RunError};
            use std::cell::RefCell;
            use std::time::{Duration, Instant};

            const DELAY: Duration = Duration::from_millis(80);
            const BUDGET: Duration = Duration::from_secs(5);

            struct NamingProbe {
                replies: Rc<FakeRunner>,
                observer: Connection,
                stall: Option<usize>,
                budgets: RefCell<Vec<Option<Duration>>>,
                discovery_finished: std::cell::Cell<Option<Instant>>,
            }

            impl NamingProbe {
                fn call(
                    &self,
                    argv: &[String],
                    timeout: Option<Duration>,
                ) -> Result<String, RunError> {
                    let index = self.budgets.borrow().len();
                    self.budgets.borrow_mut().push(timeout);
                    let reply = self.replies.run(argv)?;
                    assert_eq!(fleet_rows(&self.observer), (0, 0));
                    if index == 0 {
                        self.observer
                            .execute_batch("BEGIN IMMEDIATE; ROLLBACK")
                            .unwrap();
                        std::thread::sleep(DELAY);
                        self.discovery_finished.set(Some(Instant::now()));
                    } else {
                        let error = self.observer.execute_batch("BEGIN IMMEDIATE").unwrap_err();
                        assert_eq!(
                            error.sqlite_error_code(),
                            Some(rusqlite::ErrorCode::DatabaseBusy)
                        );
                        if index == 1 {
                            if let Some(timeout) = timeout {
                                assert!(
                                    timeout
                                        >= BUDGET.saturating_sub(
                                            self.discovery_finished.get().unwrap().elapsed()
                                        )
                                );
                            }
                            std::thread::sleep(DELAY);
                        }
                    }
                    if self.stall == Some(index) {
                        Err(RunError::Timeout)
                    } else {
                        Ok(reply)
                    }
                }
            }

            impl CommandRunner for NamingProbe {
                fn binary_exists(&self, name: &str) -> bool {
                    self.replies.binary_exists(name)
                }
                fn run(&self, argv: &[String]) -> Result<String, RunError> {
                    self.call(argv, None)
                }
                fn run_for(&self, argv: &[String], timeout: Duration) -> Result<String, RunError> {
                    self.call(argv, Some(timeout))
                }
            }

            for stall in [Some(1), Some(2), Some(3), None] {
                let (_dir, mut conn) = database();
                let observer = Connection::open(conn.path().unwrap()).unwrap();
                observer.busy_timeout(Duration::ZERO).unwrap();
                let target = NamingTarget::new(MuxBackend::Herdr);
                let replies = FakeRunner::with_binary("herdr");
                herdr_creation(&replies, "w4", target.window, target.pane, "cafleet-1-0");
                let probe = Rc::new(NamingProbe {
                    replies,
                    observer,
                    stall,
                    budgets: RefCell::default(),
                    discovery_finished: Default::default(),
                });
                let result = create_with(
                    &mut conn,
                    request(Some(target.pane), Some(target.server)),
                    &HashMap::new(),
                    probe.clone(),
                    &plain_chain(),
                );
                probe
                    .observer
                    .execute_batch("BEGIN IMMEDIATE; ROLLBACK")
                    .unwrap();
                let count = stall.map_or(4, |index| index + 1);
                assert_eq!(
                    probe.replies.run_argvs(),
                    target.calls("cafleet-1-0")[..count],
                    "stall {stall:?}"
                );
                match stall {
                    Some(_) => {
                        target.assert_diagnostic(&result.unwrap_err(), Some("timed out"));
                        assert_eq!(fleet_rows(&probe.observer), (0, 0), "stall {stall:?}");
                        let placements: i64 = probe
                            .observer
                            .query_row("SELECT COUNT(*) FROM member_placements", [], |row| {
                                row.get(0)
                            })
                            .unwrap();
                        assert_eq!(placements, 0, "stall {stall:?}");
                    }
                    None => assert_stored_placement(&probe.observer, &result.unwrap()),
                }
                let budgets = probe.budgets.borrow();
                for (index, timeout) in budgets.iter().enumerate().skip(1) {
                    let timeout = timeout.unwrap_or_else(|| {
                        panic!("unbounded naming command {index}, stall {stall:?}")
                    });
                    let maximum = if index == 1 { BUDGET } else { BUDGET - DELAY };
                    assert!(
                        timeout <= maximum,
                        "command {index}, stall {stall:?}: {timeout:?}"
                    );
                }
            }
        }

        #[test]
        fn naming_uses_the_allocated_fleet_id_and_leaves_existing_placements_unchanged() {
            for backend in [MuxBackend::Tmux, MuxBackend::Herdr] {
                let (_dir, mut conn) = database();
                let (legacy, _) =
                    crate::broker::fleets::test_support::create_fleet_fixture(&mut conn, "legacy");
                let previous = crate::broker::fleets::director_placement(&conn, legacy).unwrap();
                let target = NamingTarget::new(backend);
                let runner = FakeRunner::with_binary(backend.name());
                match backend {
                    MuxBackend::Tmux => {
                        tmux_creation(&runner, &target.context(), target.window, "cafleet-2-0")
                    }
                    MuxBackend::Herdr => {
                        herdr_creation(&runner, "w4", target.window, target.pane, "cafleet-2-0")
                    }
                }
                let fleet = create_with(
                    &mut conn,
                    request(Some(target.pane), Some(target.server)),
                    &HashMap::new(),
                    runner.clone(),
                    &plain_chain(),
                )
                .unwrap();
                assert_eq!(fleet.fleet_id, 2);
                assert_eq!(
                    director_placement(&fleet).mux_window_name.as_deref(),
                    Some("cafleet-2-0")
                );
                assert_stored_placement(&conn, &fleet);
                assert_eq!(
                    crate::broker::fleets::director_placement(&conn, legacy).unwrap(),
                    previous
                );
                assert_eq!(runner.run_argvs(), target.calls("cafleet-2-0"));
            }
        }

        #[test]
        fn rename_and_readback_command_failures_roll_back_and_stop_immediately() {
            for backend in [MuxBackend::Tmux, MuxBackend::Herdr] {
                for (failed_call, cause) in [(2, "rename denied"), (3, "readback denied")] {
                    let (_dir, mut conn) = database();
                    let target = NamingTarget::new(backend);
                    let runner = FakeRunner::with_binary(backend.name());
                    runner.respond(Ok(target.context()));
                    if failed_call == 3 {
                        runner.respond(Ok(target.renamed()));
                    }
                    runner.respond(Err(crate::multiplexer::RunError::Failed {
                        stderr: cause.into(),
                    }));
                    let error = refused(
                        &mut conn,
                        request(Some(target.pane), Some(target.server)),
                        &[],
                        &runner,
                        &plain_chain(),
                    );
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
                    let runner = FakeRunner::with_binary(backend.name());
                    runner.respond(Ok(target.context()));
                    runner.respond(Ok(target.renamed()));
                    runner.respond(Ok(target.name_reply(name)));
                    let error = refused(
                        &mut conn,
                        request(Some(target.pane), Some(target.server)),
                        &[],
                        &runner,
                        &plain_chain(),
                    );
                    target.assert_diagnostic(&error, None);
                    assert_eq!(
                        runner.run_argvs(),
                        target.calls("cafleet-1-0")[..3],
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
                for reply in changed {
                    let (_dir, mut conn) = database();
                    let target = NamingTarget::new(backend);
                    let runner = FakeRunner::with_binary(backend.name());
                    runner.respond(Ok(target.context()));
                    runner.respond(Ok(target.renamed()));
                    runner.respond(Ok(target.name_reply("cafleet-1-0")));
                    runner.respond(reply);
                    let error = refused(
                        &mut conn,
                        request(Some(target.pane), Some(target.server)),
                        &[],
                        &runner,
                        &plain_chain(),
                    );
                    target.assert_diagnostic(&error, None);
                    assert_eq!(runner.run_argvs(), target.calls("cafleet-1-0"));
                }
            }
        }

        #[test]
        fn registration_insert_failures_leave_the_applied_name_and_director_pane_in_place() {
            for backend in [MuxBackend::Tmux, MuxBackend::Herdr] {
                for trigger in [
                    "BEFORE INSERT ON members",
                    "BEFORE INSERT ON member_placements",
                    "BEFORE UPDATE OF director_member_id ON fleets",
                ] {
                    let (_dir, mut conn) = database();
                    conn.execute_batch(&format!("CREATE TRIGGER fail_registration {trigger} BEGIN SELECT RAISE(ABORT, 'registration failure'); END;")).unwrap();
                    let target = NamingTarget::new(backend);
                    let runner = FakeRunner::with_binary(backend.name());
                    runner.respond(Ok(target.context()));
                    runner.respond(Ok(target.renamed()));
                    runner.respond(Ok(target.name_reply("cafleet-1-0")));
                    runner.respond(Ok(target.context()));
                    let error = refused(
                        &mut conn,
                        request(Some(target.pane), Some(target.server)),
                        &[],
                        &runner,
                        &plain_chain(),
                    );
                    target.assert_diagnostic(&error, Some("registration failure"));
                    assert_eq!(runner.run_argvs(), target.calls("cafleet-1-0"));
                }
            }
        }

        #[test]
        fn fleet_row_insertion_failure_stops_before_renaming() {
            for backend in [MuxBackend::Tmux, MuxBackend::Herdr] {
                let (_dir, mut conn) = database();
                conn.execute_batch("CREATE TRIGGER fail_registration BEFORE INSERT ON fleets BEGIN SELECT RAISE(ABORT, 'fleet insertion failure'); END;").unwrap();
                let target = NamingTarget::new(backend);
                let runner = FakeRunner::with_binary(backend.name());
                runner.respond(Ok(target.context()));
                let error = refused(
                    &mut conn,
                    request(Some(target.pane), Some(target.server)),
                    &[],
                    &runner,
                    &plain_chain(),
                );
                assert!(
                    error.message().contains("fleet insertion failure"),
                    "{error}"
                );
                assert_eq!(runner.run_argvs(), target.calls("cafleet-1-0")[..1]);
            }
        }

        #[test]
        fn commit_failure_keeps_naming_diagnostics_and_performs_no_terminal_compensation() {
            for backend in [MuxBackend::Tmux, MuxBackend::Herdr] {
                let (_dir, mut conn) = database();
                conn.commit_hook(Some(|| true)).unwrap();
                let target = NamingTarget::new(backend);
                let runner = FakeRunner::with_binary(backend.name());
                runner.respond(Ok(target.context()));
                runner.respond(Ok(target.renamed()));
                runner.respond(Ok(target.name_reply("cafleet-1-0")));
                runner.respond(Ok(target.context()));
                let error = refused(
                    &mut conn,
                    request(Some(target.pane), Some(target.server)),
                    &[],
                    &runner,
                    &plain_chain(),
                );
                conn.commit_hook(None::<fn() -> bool>).unwrap();
                target.assert_diagnostic(&error, Some("unconfirmed"));
                assert_eq!(runner.run_argvs(), target.calls("cafleet-1-0"));
            }
        }

        #[test]
        fn pane_and_mux_server_help_state_the_form_rule_and_verified_default() {
            use clap::CommandFactory;
            let command = crate::cli::CliArgs::command();
            let create = command
                .find_subcommand("fleet")
                .and_then(|fleet| fleet.find_subcommand("create"))
                .expect("fleet create is registered");
            let help = |id: &str| {
                create
                    .get_arguments()
                    .find(|argument| argument.get_id() == id)
                    .unwrap_or_else(|| panic!("fleet create declares {id}"))
                    .get_help()
                    .expect("the option carries help")
                    .to_string()
            };
            assert_eq!(
                help("pane"),
                "The Director's pane; its tmux %N or herdr <workspace>:<pane> form selects the multiplexer [default: the caller's TMUX_PANE or HERDR_PANE_ID, verified against the caller's process ancestry]"
            );
            assert_eq!(
                help("mux_server"),
                "The Director's tmux socket path or herdr session [default: the caller's server on the pane's multiplexer]"
            );
        }

        #[test]
        fn registration_records_the_requested_name_and_coding_agent() {
            let request = CreateRequest {
                name: "alpha",
                agent: CodingAgent::Opencode,
                pane: Some("%5".to_string()),
                mux_server: Some(RERUN_SOCKET.to_string()),
            };
            let (_dir, mut conn) = database();
            let runner = FakeRunner::with_binary("tmux");
            tmux_creation(&runner, "main|@1|%5\n", "@1", "cafleet-1-0");
            let fleet = create_with(
                &mut conn,
                request,
                &HashMap::new(),
                runner.clone(),
                &plain_chain(),
            )
            .unwrap();
            assert_eq!(fleet.name, "alpha");
            assert_eq!(director_placement(&fleet).coding_agent, "opencode");
        }
    }
}
