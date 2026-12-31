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
use crate::multiplexer::caller::Verification;
use crate::output::format_fleet_create;
use crate::output::format_fleet_delete;
use crate::output::format_fleet_list;
use crate::pane_lock::PaneLock;
use crate::pane_lock::lock_deletion;
use crate::pane_lock::lock_path;
use crate::runtime::ProcessTable;
use crate::runtime::SystemProcessTable;
use crate::runtime::director_session::Registration;
use crate::runtime::system::SystemRunner;
use crate::time::Deadline;
use clap::Subcommand;
use rusqlite::Connection;
use serde_json::Value;
use std::io::Write;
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
    /// Prepare the calling Director's launch for handover.
    PrepareSuccessor {
        /// Successor Director's coding agent.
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
            json,
        } => create(
            conn,
            CreateRequest {
                name: &name,
                agent: coding_agent,
            },
            json,
        ),
        FleetCommand::PrepareSuccessor { coding_agent, json } => {
            let session_id = prepare_successor_with(
                conn,
                coding_agent,
                Rc::new(SystemRunner),
                &SystemProcessTable,
            )?;
            emit(
                json,
                || serde_json::json!({ "successor_session_id": session_id }),
                || format!("Successor session ID: {session_id}"),
            )
        }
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
}

fn create(
    conn: &mut Connection,
    request: CreateRequest<'_>,
    json: bool,
) -> Result<(), CafleetError> {
    let fleet = create_with(conn, request, Rc::new(SystemRunner), &SystemProcessTable)?;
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

fn verify_registration_pane(
    registration: &Registration,
    runner: Rc<dyn CommandRunner>,
    table: &dyn ProcessTable,
    ancestry: &caller::Ancestry,
    command: &str,
) -> Result<(MuxBackend, Box<dyn Multiplexer>), CafleetError> {
    let refusal = |body| CafleetError::App(format!("cafleet {command} {body}"));
    let session = &registration.session;
    let backend = MuxBackend::parse(&session.backend)?;
    let mux = backend.for_server(&session.server, runner);
    mux.ensure_available()?;
    let context = &session.context;
    let pane = &context.pane_id;
    if mux.pane_context(pane)?.as_ref() != Some(context) {
        return Err(refusal("pane context does not match cafleet launch"));
    }
    if !matches!(
        caller::verify_pane(mux.as_ref(), table, ancestry, pane)?,
        Verification::Verified
    ) {
        return Err(refusal("cannot verify cafleet launch pane"));
    }
    Ok((backend, mux))
}

pub(crate) fn prepare_successor_with(
    conn: &Connection,
    agent: CodingAgent,
    runner: Rc<dyn CommandRunner>,
    table: &dyn ProcessTable,
) -> Result<String, CafleetError> {
    let ancestry = caller::walk(table);
    let command = "fleet prepare-successor";
    let registration = Registration::discover_for(conn, &ancestry, table, agent, command)?;
    verify_registration_pane(&registration, runner, table, &ancestry, command)?;
    registration.unbound_session_id(conn)
}

/// Every external read is injected; tests call this directly.
pub(crate) fn create_with(
    conn: &mut Connection,
    request: CreateRequest<'_>,
    runner: Rc<dyn CommandRunner>,
    table: &dyn ProcessTable,
) -> Result<CreatedFleet, CafleetError> {
    let ancestry = caller::walk(table);
    let registration = Registration::discover(conn, &ancestry, table, request.agent)?;
    let (backend, mux) =
        verify_registration_pane(&registration, runner, table, &ancestry, "fleet create")?;
    let session = &registration.session;
    let context = &session.context;
    let pane = &context.pane_id;
    let mut binding_written = false;
    let result = broker::register_fleet(conn, request.name, |tx, fleet_id| {
        registration.require_unbound(tx)?;
        let mux = mux.bounded(Deadline::new());
        let window_name = mux.window_name(&context.window_id)?;
        let actual_context = mux.pane_context(pane)?;
        if actual_context.as_ref() != Some(context) {
            return Err(CafleetError::App(format!(
                "Director pane context changed during window label read: expected {}, found {}",
                pane_context_text(Some(context)),
                pane_context_text(actual_context.as_ref())
            )));
        }
        registration.bind(tx, fleet_id)?;
        binding_written = true;
        Ok(NewPlacement::director(
            backend.name().into(),
            context.session.clone(),
            request.agent.name().into(),
            session.server.clone(),
            PlacementPane {
                mux_window_id: context.window_id.clone(),
                mux_window_name: window_name,
                mux_pane_id: context.pane_id.clone(),
            },
        ))
    });
    result.map_err(|error| {
        if !binding_written {
            return error;
        }
        match session.binding(conn) {
            Ok(Some(binding)) => error.with_diagnostic(format!(
                "cafleet launch is bound to fleet {} director={}; inspect 'cafleet fleet list' before retrying",
                binding.fleet_id,binding.director_id
            )),
            Ok(None) => error,
            Err(cause) => error.with_diagnostic(format!("cannot confirm registration: {cause}; check 'cafleet fleet list' with the selected database")),
        }
    })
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
    fn preflight(&mut self, _conn: &Connection, _fleet_id: i64) -> Result<(), CafleetError> {
        Ok(())
    }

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
    fn restore_layout(
        &mut self,
        managed_panes: &[String],
        director_pane: Option<&str>,
    ) -> Result<(), CafleetError>;
}

pub(crate) struct MultiplexerDeletionHost<M> {
    mux: M,
    closing: Option<(Box<dyn Multiplexer>, String, String)>,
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
        if mux.name() != placement.backend || mux.server() != placement.mux_server {
            return Err(CafleetError::App(format!(
                "pane {pane} belongs to a different registered multiplexer server"
            )));
        }
        mux.close_owned_pane(pane, &placement.mux_session, window)?;
        self.closing = Some((mux, window.to_owned(), placement.mux_session.clone()));
        Ok(())
    }

    fn restore_layout(
        &mut self,
        managed_panes: &[String],
        director_pane: Option<&str>,
    ) -> Result<(), CafleetError> {
        let (mux, window, session) = self
            .closing
            .take()
            .expect("layout restoration follows a pane close");
        if let Some(anchor) = managed_panes.first() {
            mux.require_pane_context(anchor, &session, &window)?;
        }
        Ok(mux.restore_after_close(&window, managed_panes, director_pane)?)
    }
}

struct NativeFleetDeletionHost {
    host: Option<MultiplexerDeletionHost<Box<dyn Multiplexer>>>,
}

impl NativeFleetDeletionHost {
    fn host(&mut self) -> &mut MultiplexerDeletionHost<Box<dyn Multiplexer>> {
        self.host
            .as_mut()
            .expect("pane deletion completed multiplexer preflight")
    }
}

impl DeletionHost for NativeFleetDeletionHost {
    fn preflight(&mut self, conn: &Connection, fleet_id: i64) -> Result<(), CafleetError> {
        let director = broker::director_placement(conn, fleet_id)?;
        let mux = crate::runtime::mux_for_placement(&director, None)?;
        self.host = Some(MultiplexerDeletionHost::new(mux));
        Ok(())
    }

    fn close_pane(
        &mut self,
        placement: &Placement,
        deadline: Deadline,
    ) -> Result<(), CafleetError> {
        self.host().close_pane(placement, deadline)
    }

    fn restore_layout(
        &mut self,
        managed_panes: &[String],
        director_pane: Option<&str>,
    ) -> Result<(), CafleetError> {
        self.host().restore_layout(managed_panes, director_pane)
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
) -> Result<(String, Option<String>), CafleetError> {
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
    let warning = restore_member_window(conn, snapshot.fleet_id, &placement, host)
        .err()
        .map(|error| {
            format!(
                "Member {member_id} was deregistered. Layout restoration failed for window {}: {}",
                placement.concrete_window_id(),
                error.message()
            )
        });
    Ok((format!("{pane_id} (killed)"), warning))
}

fn restore_member_window(
    conn: &Connection,
    fleet_id: i64,
    placement: &Placement,
    host: &mut impl DeletionHost,
) -> Result<(), CafleetError> {
    let mut survivors = Vec::new();
    let mut director_pane = None;
    for member in broker::members::list_members(conn, fleet_id)? {
        let survivor = member.placement;
        if survivor.window_ordinal != placement.window_ordinal {
            continue;
        }
        let Some(pane) = survivor.mux_pane_id.as_ref() else {
            continue;
        };
        if survivor.concrete_window_id() != placement.concrete_window_id()
            || survivor.mux_session != placement.mux_session
            || survivor.mux_server != placement.mux_server
            || survivor.backend != placement.backend
        {
            return Err(CafleetError::App(format!(
                "surviving pane {pane} has a different registered window or multiplexer"
            )));
        }
        if member.kind == crate::broker::MemberKind::Director {
            director_pane = Some(pane.clone());
        }
        survivors.push(pane.clone());
    }
    host.restore_layout(&survivors, director_pane.as_deref())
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
        &mut NativeFleetDeletionHost { host: None },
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
    let mut warnings = Vec::new();
    let result = delete_fleet_guarded(
        conn,
        settings,
        fleet_id,
        deadline,
        layout_wait,
        host,
        &mut warnings,
    );
    for warning in warnings {
        let _ = writeln!(std::io::stderr().lock(), "{warning}");
    }
    result
}

fn delete_fleet_guarded(
    conn: &mut Connection,
    settings: &Settings,
    fleet_id: i64,
    deadline: Deadline,
    layout_wait: std::time::Duration,
    host: &mut impl DeletionHost,
    warnings: &mut Vec<String>,
) -> Result<DeletedFleet, CafleetError> {
    let fleet = with_database_budget(conn, deadline, |conn| {
        crate::broker::require_fleet(conn, fleet_id)
    })?;
    if fleet.deleted_at.is_some() {
        with_database_budget(conn, deadline, |conn| {
            crate::agent::evidence::finish_retirement(conn, fleet_id)
        })?;
        return Ok(DeletedFleet {
            fleet_id,
            deregistered_count: 0,
            members: Vec::new(),
        });
    }
    let check_scope = |conn: &Connection, expected: &[DeletionPlacement]| {
        if same_placements(&deletion_placements(conn, settings, fleet_id)?, expected) {
            Ok(())
        } else {
            Err(CafleetError::App(format!(
                "fleet {fleet_id} placement or runtime ownership changed during cleanup; fleet was not deleted."
            )))
        }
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
    if !members.is_empty() {
        with_database_budget(conn, deadline, |conn| {
            check_scope(conn, &remaining)?;
            host.preflight(conn, fleet_id)
        })?;
    }
    let mut ended = Vec::new();
    for member in &mut members {
        let member_id = member.member_id;
        let placement = member.placement.clone();
        let held = locked.pane_lock(&settings.database_url, &placement)?;
        match end_member(
            conn,
            settings,
            member,
            held,
            &layout,
            host,
            deadline,
            &mut |conn| check_scope(conn, &remaining),
        ) {
            Ok((pane_status, warning)) => {
                warnings.extend(warning);
                ended.push(DeletedMember {
                    member_id,
                    pane_status,
                });
                remaining.retain(|target| target.member_id != member_id);
            }
            Err(error) => return Err(member_not_ended(fleet_id, member_id, &error, &ended)),
        }
    }
    let (deregistered_count, retired, unplaced) = with_database_budget(conn, deadline, |conn| {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        check_scope(&tx, &remaining)?;
        let unplaced = unplaced_member_outcomes(&tx, fleet_id)?;
        let (deregistered_count, retired) =
            crate::broker::fleets::delete_fleet_rows(&tx, fleet_id)?;
        deadline.remaining()?;
        tx.commit()?;
        Ok((deregistered_count, retired, unplaced))
    })?;
    drop(layout);
    drop(locked);
    if let Err(error) = with_database_budget(conn, deadline, |conn| {
        crate::agent::evidence::finish_retirement(conn, fleet_id)
    }) {
        warnings.push(format!(
            "Fleet {fleet_id}: evidence cleanup pending: {error}"
        ));
    }
    if let Some(message_id) = retired {
        warnings.push(format!(
            "Director message {message_id}: preview delivery uncertain after fleet deletion"
        ));
    }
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
mod tests {
    use super::*;
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::broker::members::test_support::register;
    use crate::broker::runtime::test_support::{Fixture as Runs, create_run};
    use crate::broker::runtime::{CleanupState, RunRecord, RunStatus, RuntimeEventKind, get_run};
    use crate::db::test_support::{TableSnapshot, initialized_file_conn, table_rows};
    use crate::error::Result as AppResult;
    use crate::multiplexer::test_support::FakeRunner;
    use crate::pane_lock::{LayoutLock, test_support::LockFixture};
    use crate::runtime::recover_member_with_held_pane_lock as recover;
    use crate::runtime::recovery::test_support::{
        Case, Host as RecoveryHost, bump_epoch, events, rows,
    };
    use crate::runtime::test_support::{Fixture, zombie};
    use crate::runtime::{RecoveryCompletion, ShutdownOutcome};
    use std::time::{Duration, Instant};

    fn database() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let conn = initialized_file_conn(&dir);
        (dir, conn)
    }

    #[test]
    fn fleet_reads_reject_a_committed_null_director_before_emitting_output() {
        let (_dir, mut conn) = database();
        let (corrupt, _) = create_fleet_fixture(&mut conn, "corrupt");
        let (valid, _) = create_fleet_fixture(&mut conn, "valid");
        conn.execute(
            "UPDATE fleets SET director_member_id=NULL WHERE fleet_id=?1",
            [corrupt],
        )
        .unwrap();
        let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
        for args in [vec!["fleet", "list"], vec!["fleet", "list", "--json"]] {
            let (output, _) =
                crate::cli::test_support::isolated_cli_with(&settings, &args, &[], &[]);
            assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
            assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert!(
                stderr.contains(
                    "invalid stored value for fleets.director_member_id: unexpected SQLite value"
                ),
                "{args:?}: {stderr}"
            );
        }
        assert!(broker::get_fleet(&conn, valid).unwrap().is_some());
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Fault {
        Clean,
        RefuseShutdown,
        SecondClose,
        AfterShutdown,
        BeforeRecovery,
        AfterRecovery,
        AfterClose,
        ReplacementAtClose,
        Publish,
    }

    struct Host {
        settings: Settings,
        fault: Fault,
        calls: Vec<&'static str>,
        owners: Vec<(i64, i64)>,
        panes: Vec<String>,
        restorations: usize,
        adjusted: Option<Instant>,
    }

    impl Host {
        fn new(settings: &Settings, fault: Fault) -> Self {
            Self {
                settings: settings.clone(),
                fault,
                calls: vec![],
                owners: vec![],
                panes: vec![],
                restorations: 0,
                adjusted: None,
            }
        }

        fn delete(&mut self, conn: &mut Connection, fleet: i64) -> AppResult<DeletedFleet> {
            let settings = self.settings.clone();
            let deadline = Deadline::until(Instant::now() + Duration::from_secs(2));
            let result = delete_fleet_with_host(conn, &settings, fleet, deadline, self);
            let adjusted = self.adjusted.unwrap();
            assert!(adjusted >= deadline.instant());
            assert!(adjusted - deadline.instant() < Duration::from_secs(1));
            result
        }

        fn record(&mut self, call: &'static str, deadline: Deadline, pane: &Placement) {
            let until = deadline.instant();
            assert_eq!(*self.adjusted.get_or_insert(until), until);
            let lock = PaneLock::try_acquire(&self.settings.database_url, pane).unwrap();
            assert!(lock.is_none(), "{call}");
            self.calls.push(call);
        }
    }

    impl DeletionHost for Host {
        fn shutdown(
            &mut self,
            conn: &mut Connection,
            run: &RunRecord,
            deadline: Deadline,
        ) -> AppResult<ShutdownOutcome> {
            let member = active_member(conn, run.member_id).unwrap();
            self.record("shutdown", deadline, &member.placement);
            self.owners.push((run.run_id, run.owner_epoch));
            if self.fault == Fault::RefuseShutdown {
                return Err(CafleetError::App("ECONNREFUSED".into()));
            }
            if self.fault == Fault::AfterShutdown {
                bump_epoch(conn, run.run_id);
            }
            let update = if self.fault == Fault::Clean {
                "UPDATE member_runs SET status='exited',exit_code=0,cleanup_state='complete'
                 WHERE run_id=?1"
            } else {
                "UPDATE member_runs SET cleanup_state='complete' WHERE run_id=?1"
            };
            conn.execute(update, [run.run_id])?;
            Ok(ShutdownOutcome::complete(None))
        }

        fn recover(
            &mut self,
            conn: &mut Connection,
            settings: &Settings,
            run: &RunRecord,
            placement: &Placement,
            held: &PaneLock,
            deadline: Deadline,
        ) -> AppResult<RecoveryCompletion> {
            self.record("recover", deadline, placement);
            if self.fault == Fault::BeforeRecovery {
                bump_epoch(conn, run.run_id);
            }
            let until = deadline.instant();
            let mut host = RecoveryHost::new(until);
            let retry_until = until.min(Instant::now() + Duration::from_secs(1));
            let completion = loop {
                let completion = recover(conn, settings, run, placement, until, held, &mut host)?;
                if self.fault != Fault::RefuseShutdown
                    || completion.report.outcome
                        != crate::runtime::RecoveryOutcome::LiveOrUnreachable
                {
                    break completion;
                }
                assert_eq!(
                    completion.run, *run,
                    "transient fixture lock changed durable state"
                );
                assert!(
                    Instant::now() < retry_until,
                    "fixture run lock stayed held: {:?}",
                    completion.report
                );
                std::thread::sleep(Duration::from_millis(5));
            };
            match self.fault {
                Fault::AfterRecovery => bump_epoch(conn, run.run_id),
                Fault::Publish => {
                    conn.execute(
                        "UPDATE member_placements SET mux_pane_id='%foreign',
                         mux_window_id='@1', mux_window_name='main' WHERE mux_pane_id IS NULL",
                        [],
                    )?;
                }
                _ => {}
            }
            Ok(completion)
        }

        fn close_pane(&mut self, pane: &Placement, deadline: Deadline) -> AppResult<()> {
            self.record("close", deadline, pane);
            self.panes.push(pane.mux_pane_id.clone().unwrap());
            if self.fault == Fault::SecondClose && self.panes.len() == 2 {
                return Err(CafleetError::App("pane vanished".into()));
            }
            if self.fault == Fault::AfterClose {
                let conn = crate::db::connect(&self.settings.database_url).unwrap();
                bump_epoch(&conn, self.owners[0].0);
            }
            if self.fault == Fault::ReplacementAtClose {
                let mut conn = crate::db::connect(&self.settings.database_url)?;
                let old = get_run(&conn, self.owners[0].0)?;
                let mut spec =
                    Runs::spec(&conn, old.fleet_id, old.director_member_id, old.member_id);
                spec.launch_nonce = "b".repeat(64);
                create_run(&mut conn, &spec)?;
            }
            Ok(())
        }

        fn restore_layout(&mut self, _: &[String], _: Option<&str>) -> AppResult<()> {
            self.restorations += 1;
            Ok(())
        }
    }

    #[test]
    fn fleet_deletion_is_atomic_soft_idempotent_and_preserves_messages() {
        let (_dir, mut conn) = database();
        let settings = Settings::for_database(conn.path().unwrap().as_ref());
        let (fleet, director) = create_fleet_fixture(&mut conn, "alpha");
        let worker = register(&mut conn, fleet, "worker", None);
        let message = broker::send_message(&mut conn, director, worker, "history").unwrap();
        let (other_fleet, other_director) = create_fleet_fixture(&mut conn, "beta");
        let other_message =
            broker::send_message(&mut conn, other_director, other_director, "other history")
                .unwrap();
        let workflow_ids =
            [(fleet, director), (other_fleet, other_director)].map(|(fleet_id, director_id)| {
                let workflow_id: i64 = conn
                    .query_row(
                        "INSERT INTO agent_workflows(fleet_id,version,kind,path,revision,phase)
                         VALUES(?1,1,'create','design.md',1,'drafting') RETURNING workflow_id",
                        [fleet_id],
                        |row| row.get(0),
                    )
                    .unwrap();
                conn.execute(
                    "INSERT INTO agent_projections VALUES(?1,NULL,'digest',?2)",
                    rusqlite::params![workflow_id, b"private draft".as_slice()],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO agent_workflow_checkpoints VALUES(?1,1,1,1,0,'{}')",
                    [workflow_id],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO agent_spawn_plans
                     (fleet_id,director_id,owner_generation,capability_generation,workflow_id,
                      workflow_revision,prompt_evidence_id,audit,audit_digest)
                     VALUES(?1,?2,1,1,?3,1,'prompt','{}','audit-digest')",
                    [fleet_id, director_id, workflow_id],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO agent_wake_events(fleet_id,member_id,event_id)
                     VALUES(?1,?2,'workflow-changed')",
                    [fleet_id, director_id],
                )
                .unwrap();
                workflow_id
            });
        let [workflow, other_workflow] = workflow_ids;
        let private_tables = [
            ("agent_workflows", "workflow_id", workflow, other_workflow),
            ("agent_projections", "workflow_id", workflow, other_workflow),
            (
                "agent_workflow_checkpoints",
                "workflow_id",
                workflow,
                other_workflow,
            ),
            ("agent_spawn_plans", "fleet_id", fleet, other_fleet),
            ("agent_wake_events", "fleet_id", fleet, other_fleet),
        ];
        let private_rows = |conn: &Connection, table, key, value| {
            table_rows(conn, &format!("SELECT * FROM {table} WHERE {key}={value}"))
        };
        let surviving_rows = private_tables.map(|(table, key, retired, other)| {
            assert_eq!(
                private_rows(&conn, table, key, retired).len(),
                1,
                "{table} retired fixture"
            );
            let survivor = private_rows(&conn, table, key, other);
            assert_eq!(survivor.len(), 1, "{table} surviving fixture");
            survivor
        });
        let delete = |conn: &mut Connection| delete_fleet(conn, &settings, fleet, Deadline::new());
        let before = rows(&conn);
        conn.execute_batch(
            "CREATE TRIGGER fail BEFORE DELETE ON member_placements
             BEGIN SELECT RAISE(ABORT, 'deletion failure'); END;",
        )
        .unwrap();
        let failure = delete(&mut conn).unwrap_err();
        assert!(failure.message().contains("deletion failure"));
        assert_eq!(rows(&conn), before);
        conn.execute_batch("DROP TRIGGER fail").unwrap();
        assert_eq!(delete(&mut conn).unwrap().deregistered_count, 2);
        let stored = broker::require_fleet(&conn, fleet).unwrap();
        assert!(stored.deleted_at.is_some());
        assert!(table_rows(
            &conn,
            &format!(
                "SELECT 1 FROM member_placements JOIN members USING(member_id) WHERE fleet_id={fleet}"
            )
        )
        .is_empty());
        for ((table, key, retired, other), expected) in
            private_tables.into_iter().zip(surviving_rows)
        {
            assert!(
                private_rows(&conn, table, key, retired).is_empty(),
                "{table}"
            );
            assert_eq!(private_rows(&conn, table, key, other), expected, "{table}");
        }
        assert!(broker::require_live_fleet(&conn, other_fleet).is_ok());
        let deleted = rows(&conn);
        assert_eq!(delete(&mut conn).unwrap().deregistered_count, 0);
        assert_eq!(rows(&conn), deleted);
        let retained = broker::get_message(&conn, message.message_id).unwrap();
        assert_eq!(retained, message);
        assert_eq!(
            broker::get_message(&conn, other_message.message_id).unwrap(),
            other_message
        );
    }

    #[test]
    fn fleet_finalization_rolls_back_the_bound_head_and_preserves_earlier_worker_cleanup() {
        let (_dir, mut conn) = database();
        let launch = crate::runtime::director_session::test_support::Launch::new(&conn);
        let binding = launch.bind(&mut conn);
        let fleet = binding.fleet_id;
        let director = binding.director_id;
        let mut placement = crate::broker::members::test_support::placement(Some("%6"));
        placement.mux_server = broker::director_placement(&conn, fleet).unwrap().mux_server;
        let worker =
            broker::members::test_support::register_member(&mut conn, fleet, "worker", &placement)
                .unwrap()
                .member_id;
        let head = broker::send_message(&mut conn, director, director, "head").unwrap();
        let next = broker::send_message(&mut conn, director, director, "next").unwrap();
        let reserved = "2026-12-19T00:00:01+00:00";
        conn.execute(
            "UPDATE messages SET preview_reserved_at=?1 WHERE message_id=?2",
            rusqlite::params![reserved, head.message_id],
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TRIGGER reject_fleet_finalization BEFORE UPDATE OF deleted_at ON fleets
             BEGIN SELECT RAISE(ABORT, 'injected fleet finalization failure'); END;",
        )
        .unwrap();
        let path = std::path::Path::new(conn.path().unwrap());
        let settings = Settings::for_database(path);
        let reader = Connection::open(path).unwrap();
        let messages = || table_rows(&reader, "SELECT * FROM messages ORDER BY message_id");
        let before = messages();
        let delete = |conn: &mut Connection, host: &mut Host, warnings: &mut Vec<String>| {
            delete_fleet_guarded(
                conn,
                &settings,
                fleet,
                Deadline::until(Instant::now() + Duration::from_secs(2)),
                crate::pane_lock::LAYOUT_LOCK_WAIT,
                host,
                warnings,
            )
        };
        let mut warnings = Vec::new();
        let error = delete(
            &mut conn,
            &mut Host::new(&settings, Fault::Clean),
            &mut warnings,
        )
        .unwrap_err();
        assert!(
            error
                .message()
                .contains("injected fleet finalization failure")
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(launch.session.binding(&reader).unwrap(), Some(binding));
        assert_eq!(messages(), before);
        assert_eq!(
            broker::member_fleet_status(&reader, worker).unwrap(),
            Some((fleet, broker::MemberStatus::Deregistered))
        );
        assert!(broker::require_live_fleet(&reader, fleet).is_ok());

        conn.execute_batch("DROP TRIGGER reject_fleet_finalization")
            .unwrap();
        let mut retry = Host::new(&settings, Fault::Clean);
        delete(&mut conn, &mut retry, &mut warnings).unwrap();
        assert!(retry.panes.is_empty());
        assert_eq!(
            warnings,
            [format!(
                "Director message {}: preview delivery uncertain after fleet deletion",
                head.message_id
            )]
        );
        assert!(launch.session.binding(&reader).unwrap().is_none());
        let mut expected = head;
        expected.status = broker::MessageStatus::Uncertain;
        expected.status_timestamp = reserved.into();
        assert_eq!(
            broker::get_message(&reader, expected.message_id).unwrap(),
            expected
        );
        assert_eq!(broker::get_message(&reader, next.message_id).unwrap(), next);
        assert!(
            table_rows(
                &reader,
                "SELECT message_id FROM messages WHERE preview_reserved_at IS NOT NULL"
            )
            .is_empty()
        );
    }

    #[test]
    fn fleet_deletion_reports_prior_cleanup_and_resumes_in_lock_order() {
        for changed in [false, true] {
            let mut f = LockFixture::new();
            let fleet = f.member.fleet_id;
            let pending = register(&mut f.conn, fleet, "pending", None);
            let mut order = [
                f.member.member_id,
                register(&mut f.conn, fleet, "second", Some("%6")),
                register(&mut f.conn, fleet, "third", Some("%7")),
            ]
            .map(|id| active_member(&f.conn, id).unwrap());
            order.sort_by_key(|m| lock_path(&f.settings.database_url, &m.placement).unwrap());
            let panes = order
                .each_ref()
                .map(|m| m.placement.mux_pane_id.clone().unwrap());
            let [ended, failed, _] = order.each_ref().map(|m| m.member_id);
            if changed {
                f.conn
                    .execute_batch(&format!(
                        "CREATE TEMP TRIGGER change_scope AFTER UPDATE OF status ON members
                     WHEN NEW.member_id={ended} AND NEW.status='deregistered'
                     BEGIN UPDATE member_placements SET mux_pane_id='%9', mux_window_id='@1',
                     mux_window_name='main' WHERE member_id={pending}; END"
                    ))
                    .unwrap();
            }
            let fault = if changed {
                Fault::Clean
            } else {
                Fault::SecondClose
            };
            let mut host = Host::new(&f.settings, fault);
            let error = host.delete(&mut f.conn, fleet).unwrap_err();
            let diagnostic = error.message();
            if changed {
                assert_eq!(host.panes, panes[..1]);
                assert!(
                    diagnostic.contains(&format!("member {failed}:")),
                    "{diagnostic}"
                );
                assert!(
                    diagnostic.contains("placement or runtime ownership changed during cleanup"),
                    "{diagnostic}"
                );
                f.conn.execute_batch("DROP TRIGGER change_scope").unwrap();
                f.conn
                    .execute(
                        "UPDATE member_placements SET mux_pane_id=NULL, mux_window_id=NULL,
                     mux_window_name=NULL WHERE member_id=?1",
                        [pending],
                    )
                    .unwrap();
            } else {
                assert_eq!(host.panes, panes[..2]);
                assert!(diagnostic.contains(&format!("member {failed}: pane {}", panes[1])));
            }
            assert!(diagnostic.contains(&format!("Members already deleted: {ended}.")));
            assert!(broker::get_member(&f.conn, ended, fleet).unwrap().is_none());
            for m in &order[1..] {
                assert_eq!(active_member(&f.conn, m.member_id).unwrap(), *m);
            }

            let mut retry = Host::new(&f.settings, Fault::Clean);
            let deleted = retry.delete(&mut f.conn, fleet).unwrap();
            assert_eq!(retry.panes, panes[1..]);
            assert_eq!(deleted.deregistered_count, 4);
            let pending = deleted.members.iter().find(|m| m.member_id == pending);
            assert_eq!(pending.unwrap().pane_status, "(pending — no pane)");
        }
    }

    #[test]
    fn missing_fleet_multiplexer_precedes_recovery_and_allows_registry_only_deletion() {
        let mut case = Case::new();
        let run = case.fixture.run.clone();
        case.release();
        let before = rows(&case.fixture.conn);
        let fleet_id = run.fleet_id.to_string();
        let args = ["fleet", "delete", &fleet_id, "--json"];
        let (output, _) =
            crate::cli::test_support::isolated_cli_with(&case.settings, &args, &[], &[]);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("tmux binary not found"), "{stderr}");
        assert_eq!(rows(&case.fixture.conn), before);
        assert_eq!(get_run(&case.fixture.conn, run.run_id).unwrap(), run);

        let (_dir, mut conn) = database();
        let (fleet, _) = create_fleet_fixture(&mut conn, "no-close");
        let pending = register(&mut conn, fleet, "pending", None);
        let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
        let fleet_id = fleet.to_string();
        let args = ["fleet", "delete", &fleet_id, "--json"];
        let (output, _) = crate::cli::test_support::isolated_cli_with(&settings, &args, &[], &[]);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["deregistered_count"], 2);
        assert!(
            broker::require_fleet(&conn, fleet)
                .unwrap()
                .deleted_at
                .is_some()
        );
        assert_eq!(
            broker::member_fleet_status(&conn, pending).unwrap(),
            Some((fleet, broker::MemberStatus::Deregistered))
        );
    }

    #[test]
    fn fleet_deletion_requests_shutdown_only_for_a_live_nonterminal_owner() {
        for name in ["live refusal", "dead owner", "exited incomplete"] {
            let mut case = Case::new();
            let run = case.fixture.run.clone();
            let conn = &case.fixture.conn;
            if name == "exited incomplete" {
                conn.execute(
                    "UPDATE member_runs SET status='exited',cleanup_state='incomplete',
                     exit_code=143,ended_at=?1 WHERE run_id=?2",
                    rusqlite::params![crate::time::now_stamp(), run.run_id],
                )
                .unwrap();
            } else if name == "dead owner" {
                let (mut child, owner) = zombie();
                child.wait().unwrap();
                conn.execute(
                    "UPDATE member_runs SET owner_pid=?1,owner_start_identity=?2 WHERE run_id=?3",
                    rusqlite::params![owner.pid, owner.start_identity, run.run_id],
                )
                .unwrap();
            }
            case.refresh();
            case.release();
            let mut host = Host::new(&case.settings, Fault::RefuseShutdown);
            let result = host.delete(&mut case.fixture.conn, run.fleet_id);
            case.refresh();
            let current = &case.fixture.run;
            let conn = &case.fixture.conn;
            if name == "live refusal" {
                let error = result.unwrap_err();
                assert!(error.message().contains("ECONNREFUSED"), "{name}");
                assert_eq!(host.calls, ["shutdown"], "{name}");
                assert_eq!(current.status, RunStatus::Running, "{name}");
                assert!(active_member(conn, run.member_id).is_ok(), "{name}");
                continue;
            }
            result.unwrap_or_else(|e| panic!("{name}: {:?}: {e}", host.calls));
            assert_eq!(host.calls, ["recover", "close"], "{name}");
            let status = broker::member_fleet_status(conn, run.member_id).unwrap();
            let deregistered = (run.fleet_id, broker::MemberStatus::Deregistered);
            assert_eq!(status, Some(deregistered), "{name}");
            assert_eq!(current.cleanup_state, CleanupState::Complete, "{name}");
            let history = events(&case);
            if name == "dead owner" {
                assert_eq!(current.status, RunStatus::Lost, "{name}");
                assert_eq!(history.len(), 1, "{name}");
                let kind = history[0].event.kind;
                assert_eq!(kind, RuntimeEventKind::RunnerLost, "{name}");
            } else {
                assert_eq!(current.status, RunStatus::Exited, "{name}");
                assert_eq!(current.exit_code, Some(143), "{name}");
                assert!(history.is_empty(), "{name}");
            }
        }
    }

    #[test]
    fn fleet_deletion_stops_at_changed_ownership_or_new_placement() {
        use Fault::*;
        let cases = [
            (AfterShutdown, 1, Some(1)),
            (BeforeRecovery, 2, Some(1)),
            (AfterRecovery, 2, Some(2)),
            (AfterClose, 3, Some(2)),
            (Publish, 2, Some(1)),
            (ReplacementAtClose, 3, None),
        ];
        for (fault, calls, epochs) in cases {
            let mut case = Case::new();
            case.release();
            let run = &case.fixture.run;
            let conn = &mut case.fixture.conn;
            let other = register(conn, run.fleet_id, "other", Option::None);
            let original = active_member(conn, run.member_id).unwrap().placement;
            let mut host = Host::new(&case.settings, fault);
            let failure = host.delete(conn, run.fleet_id).unwrap_err();
            let expected = ["shutdown", "recover", "close"];
            assert_eq!(host.calls, expected[..calls], "{fault:?}");
            let active = active_member(conn, run.member_id).unwrap();
            let Some(epochs) = epochs else {
                let pane = original.mux_pane_id.as_deref().unwrap();
                let message = failure.message();
                assert!(
                    message.contains(&format!("pane {pane} was closed, but deregister failed")),
                    "{message}"
                );
                assert!(
                    message.contains("runtime ownership changed after pane close"),
                    "{message}"
                );
                assert_eq!(host.panes, [pane]);
                assert_eq!(host.restorations, 0);
                assert_eq!(active.placement, original);
                let replacement = active.runtime.unwrap().run;
                assert_ne!(replacement.run_id, run.run_id);
                assert_eq!(replacement.launch_nonce, "b".repeat(64));
                assert!(active_member(conn, other).is_ok());
                assert!(broker::get_fleet(conn, run.fleet_id).unwrap().is_some());
                continue;
            };
            let current = get_run(conn, run.run_id).unwrap();
            assert_eq!(current.owner_epoch, run.owner_epoch + epochs, "{fault:?}");
            if fault == Publish {
                assert!(
                    failure
                        .message()
                        .contains(&format!("member {}:", run.member_id)),
                    "{failure}"
                );
                assert!(host.panes.is_empty());
                let pane = active_member(conn, other).unwrap().placement;
                assert_eq!(pane.mux_pane_id.as_deref(), Some("%foreign"), "{fault:?}");
            }
        }
    }

    fn hold(url: &str, pane: &Placement) -> PaneLock {
        PaneLock::try_acquire(url, pane).unwrap().unwrap()
    }

    fn during_lock_wait<T>(
        f: &mut Fixture,
        change: impl FnOnce(&mut Fixture, &Settings) -> T,
    ) -> (T, AppResult<DeletedFleet>, Host) {
        let settings = Settings::for_database(f.conn.path().unwrap().as_ref());
        let fleet = f.run.fleet_id;
        let targets = deletion_placements(&f.conn, &settings, fleet).unwrap();
        let url = &settings.database_url;
        let last = hold(url, &targets[1].placement);
        let mut conn = Connection::open(f.conn.path().unwrap()).unwrap();
        let mut host = Host::new(&settings, Fault::Clean);
        let start = Instant::now();
        let deadline = Deadline::until(start + Duration::from_secs(1));
        let (changed, result) = std::thread::scope(|scope| {
            let deletion = scope
                .spawn(|| delete_fleet_with_host(&mut conn, &settings, fleet, deadline, &mut host));
            while let Some(lock) = PaneLock::try_acquire(url, &targets[0].placement).unwrap() {
                lock.release().unwrap();
                deadline.remaining().unwrap();
                std::thread::sleep(Duration::from_millis(2));
            }
            let changed = change(f, &settings);
            last.release().unwrap();
            let result = deletion.join().unwrap();
            assert!(start.elapsed() < Duration::from_millis(1750));
            (changed, result)
        });
        (changed, result, host)
    }

    #[test]
    fn deletion_reloads_a_replacement_run_on_the_same_pane() {
        let mut f = Fixture::new();
        let (new, result, host) = during_lock_wait(&mut f, |f, _| {
            let old = &f.run;
            let exit = "UPDATE member_runs SET status='exited',cleanup_state='complete',
                        exit_code=0 WHERE run_id=?1";
            f.conn.execute(exit, [old.run_id]).unwrap();
            let director = old.director_member_id;
            let mut spec = Runs::spec(&f.conn, old.fleet_id, director, old.member_id);
            spec.launch_nonce = "b".repeat(64);
            spec.owner_start_identity = old.owner_start_identity.clone();
            create_run(&mut f.conn, &spec).unwrap()
        });
        result.unwrap();
        assert_ne!(new.run_id, f.run.run_id);
        assert_eq!(host.owners, [(new.run_id, new.owner_epoch)]);
        assert_eq!(host.calls, ["shutdown", "recover", "close"]);
    }

    #[test]
    fn newly_locked_placement_blocks_deletion_and_releases_earlier_guards() {
        let mut f = Fixture::new();
        let ((id, _held, before), result, host) = during_lock_wait(&mut f, |f, settings| {
            let id = register(&mut f.conn, f.run.fleet_id, "added", Some("%99"));
            let added = active_member(&f.conn, id).unwrap();
            let lock = hold(&settings.database_url, &added.placement);
            (id, lock, rows(&f.conn))
        });
        let error = result.unwrap_err();
        let target = format!("at member {id};");
        assert!(error.message().contains(&target), "{error}");
        assert!(host.calls.is_empty());
        assert_eq!(rows(&f.conn), before);
        for id in [f.run.director_member_id, f.run.member_id] {
            let pane = active_member(&f.conn, id).unwrap().placement;
            let url = &host.settings.database_url;
            PaneLock::acquire_released(url, &pane).unwrap().unwrap();
        }
    }

    #[test]
    fn busy_layout_and_expired_close_stop_before_mux_commands() {
        let mut f = LockFixture::new();
        let fleet = f.member.fleet_id;
        let pane = &f.member.placement;
        let runner = FakeRunner::with_binary("tmux");
        let mux = MuxBackend::Tmux.for_server(&pane.mux_server, runner.clone());
        let mut host = MultiplexerDeletionHost::new(mux);
        let before = rows(&f.conn);
        let url = &f.settings.database_url;
        let _held = LayoutLock::try_acquire(url, fleet).unwrap().unwrap();
        let start = Instant::now();
        let wait = Duration::from_millis(100);
        let conn = &mut f.conn;
        let settings = &f.settings;
        let deadline = Deadline::new();
        let result =
            delete_fleet_with_layout_wait(conn, settings, fleet, deadline, wait, &mut host);
        let error = result.unwrap_err();
        assert!((wait..Duration::from_secs(3)).contains(&start.elapsed()));
        assert!(error.message().contains("pane layout remained busy"));
        assert_eq!(rows(&f.conn), before);
        PaneLock::acquire_released(url, pane).unwrap().unwrap();
        let expired = Deadline::until(Instant::now());
        assert!(host.close_pane(pane, expired).is_err());
        assert!(runner.run_argvs().is_empty());
    }

    mod create {
        use super::*;
        use crate::cli::test_support::isolated_cli_with;
        use crate::multiplexer::{RunError, test_support::herdr_envelope};
        use crate::runtime::director_session::test_support::Launch;
        use crate::runtime::test_support::FixtureProcessTable;
        use rusqlite::ErrorCode::DatabaseBusy;
        use serde_json::json;
        use std::cell::Cell;

        const REQUEST: CreateRequest<'static> = CreateRequest {
            name: "alpha",
            agent: CodingAgent::Codex,
        };

        fn calls(backend: MuxBackend) -> [Vec<String>; 4] {
            let tmux = "tmux -S /tmp/test.sock display-message -p -t %5 #{session_name}|#{window_id}|#{pane_id}";
            let herdr = "herdr --session work pane current --pane w4:p3N";
            match backend {
                MuxBackend::Tmux => [
                    tmux,
                    "tmux -S /tmp/test.sock display-message -p -t %5 #{pane_id}|#{pane_pid}",
                    "tmux -S /tmp/test.sock display-message -p -t @1 #{window_id}|#{window_name}",
                    tmux,
                ],
                MuxBackend::Herdr => [
                    herdr,
                    "herdr --session work pane process-info --pane w4:p3N",
                    "herdr --session work tab get w4:t1",
                    herdr,
                ],
            }
            .map(|line| line.split_ascii_whitespace().map(String::from).collect())
        }

        fn replies(backend: MuxBackend, name: &str) -> Rc<FakeRunner> {
            let runner = FakeRunner::with_binary(backend.name());
            let pid = std::process::id();
            let (context, process, get) = match backend {
                MuxBackend::Tmux => (
                    "main|@1|%5\n".to_string(),
                    format!("%5|{pid}\n"),
                    format!("@1|{name}\n"),
                ),
                MuxBackend::Herdr => (
                    herdr_envelope(json!({"pane": {
                        "workspace_id":"w4", "tab_id":"w4:t1", "pane_id":"w4:p3N"
                    }})),
                    herdr_envelope(json!({"process_info":{"shell_pid":pid}})),
                    herdr_envelope(json!({"tab":{"tab_id":"w4:t1","label":name}})),
                ),
            };
            for reply in [context.clone(), process, get, context] {
                runner.respond(Ok(reply));
            }
            runner
        }

        fn observer(conn: &Connection) -> Connection {
            let other = Connection::open(conn.path().unwrap()).unwrap();
            other.busy_timeout(Duration::ZERO).unwrap();
            other
        }

        fn rolled_back(conn: &Connection, other: &Connection, before: &[TableSnapshot]) {
            assert!(conn.is_autocommit());
            other.execute_batch("BEGIN IMMEDIATE; ROLLBACK").unwrap();
            assert_eq!(rows(other), before);
        }

        #[test]
        fn prepare_successor_returns_the_unbound_launch_id_on_each_call() {
            let (_dir, conn) = database();
            let launch = Launch::new(&conn);
            let session_id: String = conn
                .query_row(
                    "SELECT session_id FROM director_sessions WHERE fleet_id IS NULL",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            let before = rows(&conn);

            for attempt in 1..=2 {
                let runner = replies(MuxBackend::Tmux, "window");
                let prepared =
                    prepare_successor_with(&conn, CodingAgent::Codex, runner, &launch.table)
                        .unwrap();
                assert_eq!(prepared, session_id, "attempt {attempt}");
                assert!(launch.session.binding(&conn).unwrap().is_none());
                assert_eq!(rows(&conn), before, "attempt {attempt}");
            }
        }

        #[test]
        fn prepare_successor_refuses_an_already_attached_launch() {
            let (_dir, mut conn) = database();
            let launch = Launch::new(&conn);
            let binding = launch.bind(&mut conn);
            let before = rows(&conn);
            let runner = replies(MuxBackend::Tmux, "window");

            let error = prepare_successor_with(&conn, CodingAgent::Codex, runner, &launch.table)
                .unwrap_err();
            assert!(error.message().contains("already bound"), "{error}");
            assert_eq!(launch.session.binding(&conn).unwrap(), Some(binding));
            assert_eq!(rows(&conn), before);
        }

        #[test]
        fn registration_preserves_inherited_labels_and_rolls_back_failed_reads() {
            use MuxBackend::{Herdr, Tmux};

            for (backend, stopped_child) in [(Tmux, false), (Herdr, false), (Tmux, true)] {
                let (_dir, mut conn) = database();
                let (legacy, _) = create_fleet_fixture(&mut conn, "legacy");
                let previous = broker::director_placement(&conn, legacy).unwrap();
                let launch = Rc::new(match backend {
                    Tmux => Launch::new(&conn),
                    Herdr => Launch::at(
                        &conn,
                        "herdr",
                        "work",
                        MultiplexerContext {
                            session: "w4".into(),
                            window_id: "w4:t1".into(),
                            pane_id: "w4:p3N".into(),
                        },
                    ),
                });
                let expected = calls(backend);
                let other = Rc::new(observer(&conn));
                let before = rows(&conn);
                let mut cases = if stopped_child {
                    vec![("launch identity changed", "launch identity changed", 4)]
                } else {
                    let (malformed, wrong_window) = match backend {
                        Tmux => ("unexpected", "unexpected"),
                        Herdr => ("label", "expected"),
                    };
                    vec![
                        ("malformed label reply", malformed, 3),
                        ("wrong window", wrong_window, 3),
                        ("backfill failed", "backfill failed", 4),
                        ("unconfirmed", "unconfirmed", 4),
                    ]
                };
                if !stopped_child && backend == Tmux {
                    cases.extend([
                        ("launch identity changed", "launch identity changed", 2),
                        ("read denied", "read denied", 3),
                        ("timed out", "timed out", 3),
                        ("context changed", "context changed", 4),
                    ]);
                }
                for (cause, detail, count) in cases {
                    match cause {
                        "backfill failed" => {
                            conn.execute_batch(
                                "CREATE TEMP TRIGGER veto BEFORE UPDATE OF director_member_id ON fleets
                                 BEGIN SELECT RAISE(ABORT, 'backfill failed'); END;",
                            ).unwrap();
                        }
                        "unconfirmed" => {
                            conn.commit_hook(Some(|| true)).unwrap();
                        }
                        "launch identity changed" if count == 2 => {
                            conn.execute_batch(
                                "CREATE TEMP TRIGGER veto AFTER INSERT ON fleets
                                 BEGIN UPDATE director_sessions SET native_started_at='different generation'; END;"
                            ).unwrap();
                        }
                        _ => {}
                    }
                    let runner = Rc::new(Probe {
                        backend,
                        launch: launch.clone(),
                        replies: replies(backend, "inherited"),
                        observer: other.clone(),
                        cause,
                        limit: Cell::new(Duration::from_secs(5)),
                    });
                    let result = create_with(&mut conn, REQUEST, runner.clone(), &launch.table);
                    conn.commit_hook(None::<fn() -> bool>).unwrap();
                    let error = result.unwrap_err();
                    let diagnostic = error.message();
                    assert!(diagnostic.contains(detail), "{cause}: {error}");
                    assert_eq!(
                        runner.replies.run_argvs(),
                        expected[..count],
                        "{backend:?} {cause}"
                    );
                    rolled_back(&conn, &other, &before);
                    if !stopped_child {
                        assert!(launch.session.binding(&other).unwrap().is_none(), "{cause}");
                    }
                    conn.execute_batch("DROP TRIGGER IF EXISTS veto").unwrap();
                }

                if stopped_child {
                    continue;
                }
                let (name, displayed) = match backend {
                    Tmux => ("main\r\nnext", r#""main\r\nnext""#),
                    Herdr => ("", ""),
                };
                let runner = replies(backend, name);
                let fleet = create_with(&mut conn, REQUEST, runner.clone(), &launch.table).unwrap();
                assert_eq!(runner.run_argvs(), expected, "{backend:?}");
                let bound = launch.session.binding(&other).unwrap().unwrap();
                let stored = broker::require_fleet(&other, 2).unwrap();
                let director = &fleet.director;
                let pane = &director.placement;
                assert_eq!((bound.fleet_id, fleet.fleet_id), (2, 2), "{backend:?}");
                assert_eq!(stored.director_member_id, 2, "{backend:?}");
                assert_eq!(bound.director_id, 2, "{backend:?}");
                assert_eq!(director.member_id, bound.director_id, "{backend:?}");
                assert_eq!(director.kind, broker::MemberKind::Director, "{backend:?}");
                assert_eq!(stored.created_at, director.registered_at, "{backend:?}");
                assert_eq!(director.registered_at, pane.created_at, "{backend:?}");
                assert_eq!(bound.placement, *pane, "{backend:?}");
                assert_eq!(pane.mux_window_name.as_deref(), Some(name), "{backend:?}");
                assert_eq!(pane.window_ordinal, 0, "{backend:?}");
                assert_eq!(crate::output::format_fleet_create(&fleet), "2 director=2");
                let mut placement = crate::output::json::placement(pane);
                placement["mux_window_name"] = json!(name);
                let expected = serde_json::json!({
                    "fleet_id":2,"name":fleet.name,"created_at":stored.created_at,
                    "director":{"member_id":2,"name":director.name,
                        "registered_at":director.registered_at,"kind":"director",
                        "placement":placement,"runtime":null}
                });
                assert_eq!(
                    crate::output::json::created_fleet(&fleet).to_string(),
                    expected.to_string(),
                    "{backend:?}"
                );
                let settings = Settings::for_database(other.path().unwrap().as_ref());
                let (roster, _) = isolated_cli_with(&settings, &["member", "list", "2"], &[], &[]);
                assert_eq!(roster.status.code(), Some(0), "{backend:?}: {roster:?}");
                let roster = String::from_utf8(roster.stdout).unwrap();
                let mut lines = roster.lines();
                assert_eq!(lines.next(), Some("1 member:"), "{backend:?}");
                lines.next().expect("roster columns");
                let pane_id = pane.mux_pane_id.as_deref().unwrap();
                let expected_row = format!(
                    "  2          Director       director  codex     {displayed:<13}  {pane_id}"
                );
                assert_eq!(lines.next(), Some(expected_row.as_str()), "{backend:?}");
                assert_eq!(lines.next(), None, "{backend:?}");
                assert_eq!(
                    crate::output::format_member_detail(director),
                    format!("2 Director window={displayed}"),
                    "{backend:?}"
                );
                let old = broker::director_placement(&other, legacy).unwrap();
                assert_eq!(old, previous, "{backend:?}");
                let empty = FakeRunner::with_binary(backend.name());
                let result = create_with(&mut conn, REQUEST, empty.clone(), &launch.table);
                let duplicate = result.unwrap_err();
                assert!(duplicate.message().contains("already bound"), "{backend:?}");
                assert!(empty.run_argvs().is_empty(), "{backend:?}");
            }
        }

        #[test]
        fn launch_preflight_rejects_unverified_ancestry_session_or_pane_before_window_read() {
            let (_dir, mut conn) = database();
            let (_other_dir, mut other) = database();
            let launch = Launch::new(&conn);
            let wrapper = i64::from(std::process::id());
            let direct = FixtureProcessTable::new(2_000_000)
                .process(2_000_000, wrapper, &["cafleet", "fleet", "create"])
                .process(wrapper, 1, &["cafleet", "launch", "--", "codex"]);
            let stopped = FixtureProcessTable::new(30).process(30, 20, &["cafleet"]);
            let runner = FakeRunner::with_binary("tmux");
            let refuse = |db: &mut Connection, table: &FixtureProcessTable, agent, cause: &str| {
                let before = rows(db);
                let req = CreateRequest { agent, ..REQUEST };
                let error = create_with(db, req, runner.clone(), table).unwrap_err();
                assert!(error.message().contains(cause), "{cause}: {error}");
                assert_eq!(rows(db), before, "{cause}");
                assert!(runner.run_argvs().is_empty(), "{cause}");
            };
            use CodingAgent::{Claude, Codex};
            refuse(&mut conn, &stopped, Codex, "ancestry stopped");
            refuse(&mut other, &launch.table, Codex, "select the same database");
            Launch::starting(&other);
            refuse(&mut other, &direct, Codex, "still starting");
            refuse(&mut conn, &launch.table, Claude, "agent does not match");
            refuse(&mut conn, &direct, Codex, "not descended");

            for (cause, context, reads) in [
                ("pane context does not match", "main|@2|%5\n", 1),
                ("cannot verify", "main|@1|%5\n", 2),
            ] {
                let runner = FakeRunner::with_binary("tmux");
                runner.respond(Ok(context.into()));
                runner.respond(Ok("%5|2147483647\n".into()));
                let error =
                    create_with(&mut conn, REQUEST, runner.clone(), &launch.table).unwrap_err();
                assert!(error.message().contains(cause), "{cause}: {error}");
                let expected = calls(MuxBackend::Tmux);
                assert_eq!(runner.run_argvs(), expected[..reads], "{cause}");
                assert!(launch.session.binding(&conn).unwrap().is_none(), "{cause}");
            }
        }

        struct Probe {
            backend: MuxBackend,
            launch: Rc<Launch>,
            replies: Rc<FakeRunner>,
            observer: Rc<Connection>,
            cause: &'static str,
            limit: Cell<Duration>,
        }

        impl CommandRunner for Probe {
            fn binary_exists(&self, name: &str) -> bool {
                self.replies.binary_exists(name)
            }

            fn run(&self, argv: &[String]) -> Result<String, RunError> {
                assert!(self.replies.run_argvs().len() < 2);
                self.replies.run(argv)
            }

            fn run_for(&self, argv: &[String], timeout: Duration) -> Result<String, RunError> {
                let error = self.observer.execute_batch("BEGIN IMMEDIATE").unwrap_err();
                assert_eq!(error.sqlite_error_code(), Some(DatabaseBusy));
                assert!(timeout <= self.limit.replace(timeout), "{}", self.cause);
                let reply = self.replies.run(argv)?;
                let index = self.replies.run_argvs().len();
                if index == 3 {
                    let delay = Duration::from_millis(30);
                    self.limit.set(timeout - delay);
                    std::thread::sleep(delay);
                }
                match (index, self.cause, self.backend) {
                    (3, "read denied", _) => {
                        let stderr = self.cause.into();
                        return Err(RunError::Failed { stderr });
                    }
                    (3, "timed out", _) => return Err(RunError::Timeout),
                    (3, "malformed label reply", MuxBackend::Tmux) => return Ok("@1\n".into()),
                    (3, "wrong window", MuxBackend::Tmux) => return Ok("@2|inherited\n".into()),
                    (3, "malformed label reply", MuxBackend::Herdr) => {
                        return Ok(herdr_envelope(json!({"tab":{"tab_id":"w4:t1","label":17}})));
                    }
                    (3, "wrong window", MuxBackend::Herdr) => {
                        return Ok(herdr_envelope(
                            json!({"tab":{"tab_id":"w4:t2","label":"inherited"}}),
                        ));
                    }
                    (4, "context changed", _) => return Ok("main|@2|%5\n".into()),
                    (4, "launch identity changed", _) => self.launch.stop_native(),
                    _ => {}
                }
                Ok(reply)
            }
        }
    }
}
