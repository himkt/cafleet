use crate::broker;
use crate::broker::NewPlacement;
use crate::broker::Placement;
use crate::broker::RegisteredMember;
use crate::broker::runtime as storage;
use crate::broker::runtime::CleanupState;
use crate::broker::runtime::RunRecord;
use crate::broker::runtime::*;
use crate::multiplexer::Multiplexer;
use crate::multiplexer::PaneCleanup;
use crate::multiplexer::PaneTarget;
use crate::multiplexer::SpawnedPane;
use crate::multiplexer::member_pane_name;
use crate::runtime::control::ControlClient;
use crate::runtime::control::pause;
use crate::runtime::control::request;
use crate::runtime::*;
use rusqlite::Connection;
use rusqlite::params;
use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ChildExit {
    Code(i32),
    Signal(i32),
}

impl ChildExit {
    pub(super) fn cause(self) -> serde_json::Value {
        let (exit_code, exit_signal) = match self {
            Self::Code(code) => (Some(code), None),
            Self::Signal(signal) => (None, Some(signal)),
        };
        serde_json::json!({
            "kind": RuntimeCauseKind::NativeExit.as_str(),
            "exit_code": exit_code,
            "exit_signal": exit_signal,
        })
    }
}

/// The shutdown boundaries two, three and four units after `start`, each clipped to `limit`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ShutdownDeadlines {
    start: Instant,
    unit: Duration,
    limit: Option<Instant>,
}

impl ShutdownDeadlines {
    pub(crate) fn starting_now(clock: &dyn crate::time::Clock) -> Self {
        Self::starting_at(clock.now(), clock.shutdown_unit())
    }
    pub(crate) fn starting_at(start: Instant, unit: Duration) -> Self {
        Self {
            start,
            unit,
            limit: None,
        }
    }
    pub(crate) fn clipped(self, deadline: Instant) -> Self {
        Self {
            limit: Some(self.limit.map_or(deadline, |prior| prior.min(deadline))),
            ..self
        }
    }
    fn boundary(&self, units: u32) -> Instant {
        let original = self.start + self.unit * units;
        self.limit.map_or(original, |limit| original.min(limit))
    }
    pub(crate) fn child_deadline(&self) -> Instant {
        self.boundary(2)
    }
    pub(crate) fn display_deadline(&self) -> Instant {
        self.boundary(3)
    }
    pub(crate) fn storage_deadline(&self) -> Instant {
        self.boundary(4)
    }
}

pub(crate) fn runner_exit_status(native: Option<ChildExit>, complete: bool) -> Result<i32> {
    let status = match native {
        Some(ChildExit::Code(code)) => {
            ensure(code >= 0, "negative native exit code")?;
            code
        }
        Some(ChildExit::Signal(signal)) => {
            ensure(signal > 0, "positive native signal required")?;
            128i32
                .checked_add(signal)
                .ok_or_else(|| error("native exit signal overflow"))?
        }
        None => {
            ensure(!complete, "complete cleanup requires actual native status")?;
            1
        }
    };
    Ok(if !complete && status == 0 { 1 } else { status })
}

pub(crate) use crate::db::with_database_deadline;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ShutdownOutcome {
    pub(crate) native_exit: Option<ChildExit>,
    pub(crate) cleanup_state: CleanupState,
    pub(crate) diagnostics: Vec<String>,
}

impl ShutdownOutcome {
    /// An outcome whose cleanup is complete exactly when no diagnostic was recorded.
    pub(crate) fn new(native_exit: Option<ChildExit>, diagnostics: Vec<String>) -> Self {
        Self {
            native_exit,
            cleanup_state: if diagnostics.is_empty() {
                CleanupState::Complete
            } else {
                CleanupState::Incomplete
            },
            diagnostics,
        }
    }

    pub(crate) fn complete(native_exit: Option<ChildExit>) -> Self {
        Self::new(native_exit, Vec::new())
    }

    /// Records `diagnostic` and marks the cleanup incomplete.
    pub(crate) fn fail(&mut self, diagnostic: impl Into<String>) {
        self.diagnostics.push(diagnostic.into());
        self.cleanup_state = CleanupState::Incomplete;
    }
}

/// Runs `cleanup` through an unwind guard, recording its error or `panicked` in `notes`.
fn guarded<T>(
    notes: &mut Vec<String>,
    panicked: &str,
    cleanup: impl FnOnce() -> Result<T>,
) -> Option<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(cleanup)) {
        Ok(result) => note(notes, result),
        Err(_) => {
            notes.push(panicked.into());
            None
        }
    }
}

/// The value of `result`, or `None` after recording its error in `diagnostics`.
pub(crate) fn note<T>(diagnostics: &mut Vec<String>, result: Result<T>) -> Option<T> {
    result
        .map_err(|cause| diagnostics.push(cause.message().into_owned()))
        .ok()
}

pub(crate) trait ShutdownHost {
    fn clock(&self) -> &dyn crate::time::Clock;
    fn gate_programmatic_input(&mut self);
    fn term_verified_descendants(&mut self) -> Result<()>;
    fn drain_and_reap_until(&mut self, deadline: Instant) -> Result<Option<ChildExit>>;
    fn kill_verified_survivors(&mut self) -> Result<()>;
    fn close_pty(&mut self) -> Result<()>;
    fn final_native_exit(&mut self) -> Result<Option<ChildExit>>;
    fn native_was_spawned(&self) -> bool;
    fn flush_display_until(&mut self, deadline: Instant) -> Result<u64>;
    fn finish_events_until(
        &mut self,
        deadline: Instant,
        native: Option<ChildExit>,
    ) -> Result<(u64, u64)>;
    fn restore_terminal(&mut self) -> Result<()>;
}

pub(crate) fn shutdown(
    host: &mut impl ShutdownHost,
    deadlines: ShutdownDeadlines,
    native: Option<ChildExit>,
) -> ShutdownOutcome {
    let mut outcome = ShutdownOutcome::complete(native);
    fn reconcile_exit(outcome: &mut ShutdownOutcome, exit: Option<ChildExit>, conflict: &str) {
        let Some(exit) = exit else {
            return;
        };
        match outcome.native_exit {
            Some(recorded) if recorded != exit => outcome.diagnostics.push(conflict.into()),
            Some(_) => {}
            None => outcome.native_exit = Some(exit),
        }
    }
    host.gate_programmatic_input();
    note(&mut outcome.diagnostics, host.term_verified_descendants());
    let drained = note(
        &mut outcome.diagnostics,
        host.drain_and_reap_until(deadlines.child_deadline()),
    )
    .flatten();
    reconcile_exit(&mut outcome, drained, "conflicting native exit status");
    note(&mut outcome.diagnostics, host.kill_verified_survivors());
    note(&mut outcome.diagnostics, host.close_pty());
    let dropped_display_bytes = note(
        &mut outcome.diagnostics,
        host.flush_display_until(deadlines.display_deadline()),
    )
    .unwrap_or(0);
    let final_exit = note(&mut outcome.diagnostics, host.final_native_exit()).flatten();
    reconcile_exit(
        &mut outcome,
        final_exit,
        "conflicting final native exit status",
    );
    let (pending_event_frames, unsaved_observation_gap) = note(
        &mut outcome.diagnostics,
        host.finish_events_until(deadlines.storage_deadline(), outcome.native_exit),
    )
    .unwrap_or((0, 0));
    note(&mut outcome.diagnostics, host.restore_terminal());
    if host.clock().now() > deadlines.storage_deadline() {
        outcome
            .diagnostics
            .push("shutdown exceeded its original storage deadline".into());
    }
    if dropped_display_bytes > 0 {
        outcome.diagnostics.push(format!(
            "display truncated: {dropped_display_bytes} undelivered bytes"
        ));
    }
    if pending_event_frames > 0 || unsaved_observation_gap > 0 {
        outcome.diagnostics.push(format!(
            "pending events={pending_event_frames} unsaved observation gap={unsaved_observation_gap}"
        ));
    }
    if outcome.native_exit.is_none() && host.native_was_spawned() {
        outcome
            .diagnostics
            .push("native exit remains unconfirmed".into());
    }
    if !outcome.diagnostics.is_empty() {
        outcome.cleanup_state = CleanupState::Incomplete;
    }
    outcome
}

pub(crate) struct PendingMemberSpec<'a> {
    pub(crate) fleet_id: i64,
    pub(crate) name: String,
    pub(crate) placement: NewPlacement,
    /// The chosen slot's window name, published with the pane.
    pub(crate) window_name: String,
    /// The fleet's `last_window_ordinal` as read under the layout lock, for a new-window slot.
    pub(crate) advances_window_ordinal_from: Option<i64>,
    pub(crate) managed: Option<(&'a crate::agent::plan::LaunchPlan, &'a str)>,
}
pub(crate) struct RunSettings {
    pub(crate) database_identity_json: Value,
    pub(crate) creator: ProcessIdentity,
    pub(crate) launch_nonce: String,
    pub(crate) requested_mode: Option<String>,
    pub(crate) resolved_mode: String,
    pub(crate) native_version: Option<String>,
}
pub(crate) struct PendingRegistration {
    pub(crate) member: RegisteredMember,
    pub(crate) run: RunRecord,
    pub(crate) paths: RuntimePaths,
    pub(crate) managed_prompt: Option<String>,
}

fn register_pending_run(
    conn: &mut Connection,
    member: &PendingMemberSpec<'_>,
    settings: &RunSettings,
    deadline: Instant,
) -> (Option<PendingRegistration>, Result<()>) {
    let mut committed = None;
    let result = with_database_deadline(conn, deadline, |conn| {
        ensure_same_database(conn, &settings.database_identity_json)?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (registered, director_member_id) = broker::members::register_member_rows(
            &tx,
            member.fleet_id,
            &member.name,
            &member.placement,
        )?;
        if let Some(read) = member.advances_window_ordinal_from {
            let changed = tx.execute(
                "UPDATE fleets SET last_window_ordinal=?1 WHERE fleet_id=?2 AND last_window_ordinal=?3",
                params![member.placement.window_ordinal, member.fleet_id, read],
            )?;
            if changed != 1 {
                return Err(error(format!(
                    "fleet {} window ordinal changed under the layout lock",
                    member.fleet_id
                )));
            }
        }
        let next: i64 = tx.query_row(
            "SELECT COALESCE((SELECT seq FROM sqlite_sequence WHERE name='member_runs'),0)+1",
            [],
            |row| row.get(0),
        )?;
        let paths = RuntimePaths::for_run(&settings.database_identity_json, next)?;
        let run = storage::insert_run(
            &tx,
            &NewRun {
                member_id: registered.member_id,
                fleet_id: member.fleet_id,
                director_member_id,
                backend: member.placement.coding_agent.clone(),
                database_identity_json: settings.database_identity_json.clone(),
                launch_nonce: settings.launch_nonce.clone(),
                runtime_path: paths.run_dir.to_string_lossy().into_owned(),
                requested_mode: settings.requested_mode.clone(),
                resolved_mode: settings.resolved_mode.clone(),
                native_version: settings.native_version.clone(),
                owner_pid: settings.creator.pid,
                owner_start_identity: settings.creator.start_identity.clone(),
            },
        )?;
        ensure(
            run.run_id == next,
            "atomic run allocation changed its reserved ID",
        )?;
        let managed_prompt = member
            .managed
            .map(|(plan, database_url)| crate::agent::plan::consume(&tx, plan, &run, database_url))
            .transpose()?;
        tx.commit()?;
        committed = Some(PendingRegistration {
            member: registered,
            run,
            paths,
            managed_prompt,
        });
        Ok(())
    });
    (committed, result)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ControlIdentity {
    pub(crate) database_identity_json: Value,
    pub(crate) fleet_id: i64,
    pub(crate) member_id: i64,
    pub(crate) director_member_id: i64,
    pub(crate) run_id: i64,
    pub(crate) owner_epoch: i64,
    pub(crate) launch_nonce: String,
}
impl ControlIdentity {
    pub(crate) fn from_run(run: &RunRecord) -> Self {
        Self {
            database_identity_json: run.database_identity_json.clone(),
            fleet_id: run.fleet_id,
            member_id: run.member_id,
            director_member_id: run.director_member_id,
            run_id: run.run_id,
            owner_epoch: run.owner_epoch,
            launch_nonce: run.launch_nonce.clone(),
        }
    }
    pub(crate) fn validate(&self, run: &RunRecord) -> Result<()> {
        ensure(
            *self == Self::from_run(run),
            "control run/database/nonce/epoch identity mismatch",
        )
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Prepared {
    pub(crate) identity: ControlIdentity,
    pub(crate) runner: ProcessIdentity,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Started {
    pub(crate) identity: ControlIdentity,
    pub(crate) runner: ProcessIdentity,
    pub(crate) child: ProcessIdentity,
}

pub(crate) struct PaneSpawnFailure {
    primary: CafleetError,
    cleanup: Option<PaneCleanup>,
}

impl From<CafleetError> for PaneSpawnFailure {
    fn from(primary: CafleetError) -> Self {
        Self {
            primary,
            cleanup: None,
        }
    }
}

pub(crate) trait LaunchHost {
    fn clock(&self) -> std::sync::Arc<dyn crate::time::Clock>;
    fn current_executable(&self) -> Result<PathBuf>;
    fn split_runner(
        &mut self,
        pane_name: &str,
        argv: &[String],
        deadline: Instant,
    ) -> std::result::Result<SpawnedPane, PaneSpawnFailure>;
    fn wait_prepared(
        &mut self,
        descriptor: &LaunchDescriptor,
        deadline: Instant,
    ) -> Result<Prepared>;
    fn start(
        &mut self,
        prepared: &Prepared,
        placement: &Placement,
        deadline: Instant,
    ) -> Result<Started>;
    fn shutdown_owned(
        &mut self,
        run: &RunRecord,
        clock: ShutdownDeadlines,
    ) -> Result<ShutdownOutcome>;
    fn close_pane(&mut self, pane: &SpawnedPane, deadline: Instant) -> Result<()>;
    fn restore_layout_after_close(
        &mut self,
        _pane: &SpawnedPane,
        _deadline: Instant,
    ) -> Result<()> {
        Ok(())
    }
}
pub(crate) struct LaunchOutcome {
    pub(crate) member: RegisteredMember,
    pub(crate) run: RunRecord,
    pub(crate) placement: Placement,
    pub(crate) started: Started,
}

fn pending_failure(
    conn: &mut Connection,
    run: &RunRecord,
    deadlines: ShutdownDeadlines,
    diagnostics: &[String],
    clock: &dyn crate::time::Clock,
    failure: Option<&str>,
) -> Result<Option<CafleetError>> {
    with_database_deadline(conn, deadlines.storage_deadline(), |conn| {
        ensure_same_database(conn, &run.database_identity_json)?;
        let mut tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let cancellation = if let Some(failure) = failure {
            let savepoint = tx.savepoint()?;
            match crate::agent::plan::cancel_assignment(&savepoint, run, failure) {
                Ok(()) => {
                    savepoint.commit()?;
                    None
                }
                Err(error) => {
                    savepoint.finish()?;
                    Some(error)
                }
            }
        } else {
            None
        };
        let mut diagnostics = diagnostics.to_vec();
        if let Some(error) = &cancellation {
            diagnostics.push(storage::diagnostic_text(&error.message()));
        }
        tx.execute("UPDATE member_runs SET status='failed',ended_at=COALESCE(ended_at,?1),cleanup_state=?2,cleanup_diagnostics_json=?3 WHERE run_id=?4 AND launch_nonce=?5",params![clock.wall_stamp(),if diagnostics.is_empty(){"complete"}else{"incomplete"},serde_json::to_string(&diagnostics).map_err(io_error)?,run.run_id,run.launch_nonce])?;
        broker::members::deregister_member_rows(&tx, run.member_id)?;
        tx.commit()?;
        Ok(cancellation)
    })
}
fn remove_pending_descriptor(conn: &Connection, run: &RunRecord) -> Result<()> {
    if run.runtime_dir_identity_json.is_none() {
        return Ok(());
    }
    RunArtifacts::from_run(conn, run)?.remove_descriptor()
}
struct PendingGuard<'a> {
    conn: &'a mut Connection,
    run: RunRecord,
    armed: bool,
    managed: bool,
    clock: std::sync::Arc<dyn crate::time::Clock>,
}
impl PendingGuard<'_> {
    fn rollback(
        &mut self,
        primary: CafleetError,
        deadlines: ShutdownDeadlines,
        mut diagnostics: Vec<String>,
        pane_cleanup: Option<PaneCleanup>,
    ) -> CafleetError {
        self.armed = false;
        let current = note(
            &mut diagnostics,
            storage::get_run(self.conn, self.run.run_id),
        )
        .unwrap_or_else(|| self.run.clone());
        note(
            &mut diagnostics,
            remove_pending_descriptor(self.conn, &current),
        );
        let failure = diagnostics
            .iter()
            .fold(primary, |failure, note| failure.with_cleanup(note));
        match pane_cleanup {
            Some(PaneCleanup::Attempted {
                pane_id,
                error: Some(_),
            }) => diagnostics.push(storage::diagnostic_text(&format!(
                "cleanup failed for pane {pane_id}"
            ))),
            Some(PaneCleanup::Unknown) => {
                diagnostics.push("pane ID unknown; pane cleanup unconfirmed".into());
            }
            Some(PaneCleanup::ClosedWithRestorationFailure { .. })
            | Some(PaneCleanup::Attempted { error: None, .. })
            | None => {}
        }
        let failure_description = storage::diagnostic_text(&failure.message());
        match pending_failure(
            self.conn,
            &current,
            deadlines,
            &diagnostics,
            self.clock.as_ref(),
            self.managed.then_some(failure_description.as_str()),
        ) {
            Ok(None) => failure,
            Ok(Some(cause)) => failure.with_cleanup(format!(
                "canceling assignment for failed run {} requires reconciliation: {}",
                current.run_id,
                cause.message()
            )),
            Err(cause) => failure.with_cleanup(format!(
                "rolling back pending run {} failed: {}",
                current.run_id,
                cause.message()
            )),
        }
    }
}
impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let deadlines = ShutdownDeadlines::starting_now(self.clock.as_ref());
            let cause = self.rollback(
                error("pending creation was interrupted"),
                deadlines,
                Vec::new(),
                None,
            );
            eprintln!("{cause}");
        }
    }
}
pub(crate) fn create_registered(
    conn: &mut Connection,
    member: &PendingMemberSpec<'_>,
    settings: &RunSettings,
    prepare: impl FnOnce(&mut Connection, &PendingRegistration) -> Result<(RunArtifacts, SpawnSpec)>,
    host: &mut impl LaunchHost,
    deadline: Instant,
) -> Result<LaunchOutcome> {
    let (pending, registration) = register_pending_run(conn, member, settings, deadline);
    let Some(pending) = pending else {
        return Err(registration.expect_err("successful registration committed a pending run"));
    };
    let mut guard = PendingGuard {
        conn,
        run: pending.run.clone(),
        armed: true,
        managed: pending.managed_prompt.is_some(),
        clock: host.clock(),
    };
    let preparation = registration
        .and_then(|()| check_deadline(guard.clock.now(), deadline))
        .and_then(|()| prepare(guard.conn, &pending));
    let (artifacts, spawn) = match preparation {
        Ok(value) => value,
        Err(cause) => {
            return Err(guard.rollback(
                cause,
                ShutdownDeadlines::starting_now(guard.clock.as_ref()),
                Vec::new(),
                None,
            ));
        }
    };
    launch_registered(
        &mut guard,
        pending,
        &member.window_name,
        &artifacts,
        spawn,
        host,
        deadline,
    )
}

fn launch_registered(
    guard: &mut PendingGuard<'_>,
    pending: PendingRegistration,
    window_name: &str,
    artifacts: &RunArtifacts,
    spawn: SpawnSpec,
    host: &mut impl LaunchHost,
    deadline: Instant,
) -> Result<LaunchOutcome> {
    let mut pane = None;
    let mut pane_cleanup = None;
    let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        check_deadline(host.clock().now(), deadline)?;
        let run = storage::get_run(guard.conn, pending.run.run_id)?;
        ensure(
            pending.paths.run_dir == artifacts.paths.run_dir,
            "prepared artifacts belong to a different pending run",
        )?;
        validate_run_paths(guard.conn, &run)?;
        let descriptor = LaunchDescriptor::new(&run, spawn)?;
        if artifacts.paths.descriptor.try_exists().map_err(io_error)? {
            let existing = load_descriptor(guard.conn, &artifacts.paths.descriptor)?;
            ensure(
                serde_json::to_value(existing).map_err(io_error)?
                    == serde_json::to_value(&descriptor).map_err(io_error)?,
                "pending launch descriptor differs from prepared inputs",
            )?;
        } else {
            artifacts.write_descriptor(&descriptor)?;
        }
        let executable = host.current_executable()?;
        ensure(
            executable.is_absolute(),
            "absolute CAFleet executable required",
        )?;
        let argv = vec![
            executable
                .to_str()
                .ok_or_else(|| error("CAFleet executable requires UTF-8 path"))?
                .into(),
            "--database-url".into(),
            format!(
                "sqlite:///{}",
                run.database_identity_json["canonical_path"]
                    .as_str()
                    .expect("validated database path")
            ),
            "__member-run".into(),
            "--descriptor".into(),
            artifacts
                .paths
                .descriptor
                .to_str()
                .ok_or_else(|| error("descriptor requires UTF-8 path"))?
                .into(),
        ];
        pane = Some(
            host.split_runner(
                &member_pane_name(pending.member.member_id, &pending.member.name),
                &argv,
                deadline,
            )
            .map_err(|failure| {
                pane_cleanup = failure.cleanup;
                failure.primary
            })?,
        );
        check_deadline(host.clock().now(), deadline)?;
        let prepared = host.wait_prepared(&descriptor, deadline)?;
        check_deadline(host.clock().now(), deadline)?;
        let current = with_database_deadline(guard.conn, deadline, |conn| {
            storage::get_run(conn, run.run_id)
        })?;
        prepared.identity.validate(&current)?;
        ensure(
            current.owner_epoch
                == run
                    .owner_epoch
                    .checked_add(1)
                    .ok_or_else(|| error("owner epoch exhausted"))?
                && current.owner_kind == OwnerKind::Runner
                && current.owner_pid == prepared.runner.pid
                && current.owner_start_identity == prepared.runner.start_identity
                && current.child_pid.is_none(),
            "prepared owner or child state mismatch",
        )?;
        let placement = with_database_deadline(guard.conn, deadline, |conn| {
            validate_run_paths(conn, &current)?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            ensure(
                broker::active_member_fleet(&tx, run.member_id)? == Some(run.fleet_id),
                "pending member became inactive",
            )?;
            let changed=tx.execute("UPDATE member_runs SET status='prepared',last_health_at=?1 WHERE run_id=?2 AND owner_epoch=?3 AND status='starting'",params![host.clock().wall_stamp(),run.run_id,current.owner_epoch])?;
            ensure(changed == 1, "prepared publication lost run ownership")?;
            let spawned = pane.as_ref().expect("created pane");
            let changed = tx.execute(
                "UPDATE member_placements SET mux_pane_id=?1, mux_window_id=?2, mux_window_name=?3
                 WHERE member_id=?4 AND mux_pane_id IS NULL",
                params![
                    spawned.pane_id,
                    spawned.window_id,
                    window_name,
                    run.member_id
                ],
            )?;
            ensure(
                changed == 1,
                "pending placement vanished or changed before start",
            )?;
            tx.commit()?;
            broker::get_member(conn, run.member_id, run.fleet_id)?
                .map(|member| member.placement)
                .ok_or_else(|| error("published placement vanished"))
        })?;
        let started = host.start(&prepared, &placement, deadline)?;
        check_deadline(host.clock().now(), deadline)?;
        let current = with_database_deadline(guard.conn, deadline, |conn| {
            storage::get_run(conn, run.run_id)
        })?;
        started.identity.validate(&current)?;
        ensure(
            started.runner == prepared.runner
                && current.runner_pid == Some(started.runner.pid)
                && current.runner_start_identity.as_deref()
                    == Some(started.runner.start_identity.as_str())
                && current.child_pid == Some(started.child.pid)
                && current.child_start_identity.as_deref()
                    == Some(started.child.start_identity.as_str())
                && current.started_at.is_some()
                && matches!(
                    current.status,
                    RunStatus::Running | RunStatus::Degraded | RunStatus::Exited
                ),
            "started reply lacks a matching completed native spawn",
        )?;
        artifacts.remove_descriptor()?;
        Ok((current, placement, started))
    }));
    let (mut primary, unwind) = match attempt {
        Ok(Ok((run, placement, started))) => {
            guard.armed = false;
            return Ok(LaunchOutcome {
                member: pending.member,
                run,
                placement,
                started,
            });
        }
        Ok(Err(primary)) => (primary, None),
        Err(payload) => (
            error("native launch unwound; performing owned compensation"),
            Some(payload),
        ),
    };
    let deadlines = ShutdownDeadlines::starting_now(&*host.clock());
    let mut notes = Vec::new();
    match storage::get_run(guard.conn, pending.run.run_id) {
        Ok(current) if current.owner_kind == OwnerKind::Runner => {
            let panicked = "owned child cleanup panicked; explicit reconciliation required";
            if let Some(outcome) = guarded(&mut notes, panicked, || {
                host.shutdown_owned(&current, deadlines)
            }) {
                notes.extend(outcome.diagnostics);
                if outcome.cleanup_state == CleanupState::Incomplete && notes.is_empty() {
                    notes.push("owned child cleanup remains unconfirmed".into());
                }
            }
        }
        Err(cause) => notes.push(cause.message().into_owned()),
        _ => {}
    }
    if let Some(pane) = pane {
        let panicked = "owned pane cleanup panicked; explicit reconciliation required";
        let closed = guarded(&mut notes, panicked, || {
            host.close_pane(&pane, deadlines.storage_deadline())
        });
        if closed.is_some() {
            let mut restoration = Vec::new();
            guarded(&mut restoration, "layout restoration panicked", || {
                host.restore_layout_after_close(&pane, deadlines.storage_deadline())
            });
            for diagnostic in restoration {
                primary = primary.with_cleanup(format!(
                    "pane {} was closed; layout restoration failed: {diagnostic}",
                    pane.pane_id
                ));
            }
        }
    }
    let failure = guard.rollback(primary, deadlines, notes, pane_cleanup);
    if let Some(payload) = unwind {
        eprintln!("{failure}");
        std::panic::resume_unwind(payload);
    }
    Err(failure)
}

/// Spawns the runner pane at `target`, starting in `cwd`, named by each `split_runner` call.
pub(crate) struct NativeLaunchHost<'a> {
    mux: &'a dyn Multiplexer,
    target: &'a PaneTarget,
    cwd: &'a str,
    client: Option<ControlClient>,
    clock: std::sync::Arc<dyn crate::time::Clock>,
}

impl<'a> NativeLaunchHost<'a> {
    pub(crate) fn new(
        mux: &'a dyn Multiplexer,
        target: &'a PaneTarget,
        cwd: &'a str,
        clock: std::sync::Arc<dyn crate::time::Clock>,
    ) -> Self {
        Self {
            mux,
            target,
            cwd,
            client: None,
            clock,
        }
    }
}

impl LaunchHost for NativeLaunchHost<'_> {
    fn clock(&self) -> std::sync::Arc<dyn crate::time::Clock> {
        self.clock.clone()
    }
    fn current_executable(&self) -> Result<std::path::PathBuf> {
        std::env::current_exe().map_err(io_error)
    }
    fn split_runner(
        &mut self,
        pane_name: &str,
        argv: &[String],
        deadline: Instant,
    ) -> std::result::Result<SpawnedPane, PaneSpawnFailure> {
        self.mux
            .bounded(crate::time::Deadline::until(deadline))
            .spawn_member_pane(self.target, pane_name, self.cwd, argv)
            .map_err(|cause| PaneSpawnFailure {
                primary: error(format!("runner pane spawn failed: {cause}")),
                cleanup: cause.into_pane_cleanup(),
            })
    }
    fn wait_prepared(
        &mut self,
        descriptor: &LaunchDescriptor,
        deadline: Instant,
    ) -> Result<Prepared> {
        let paths = RuntimePaths::for_run(
            &descriptor.identity.database_identity_json,
            descriptor.identity.run_id,
        )?;
        let mut client =
            ControlClient::connect_starting(&paths.control_socket, deadline, self.clock.as_ref())?;
        let request = LifecycleRequest::Prepare {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            identity: descriptor.identity.clone(),
            remaining_ms: deadline
                .saturating_duration_since(self.clock.now())
                .as_millis()
                .min(10000) as u64,
        };
        let result = client.exchange(&request, deadline, self.clock.as_ref())?;
        let prepared = serde_json::from_value(result).map_err(io_error)?;
        self.client = Some(client);
        Ok(prepared)
    }
    fn start(
        &mut self,
        prepared: &Prepared,
        placement: &Placement,
        deadline: Instant,
    ) -> Result<Started> {
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| error("prepared control connection required"))?;
        let request = LifecycleRequest::Start {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            identity: prepared.identity.clone(),
            pane_id: placement
                .mux_pane_id
                .clone()
                .expect("published placement carries the created pane"),
        };
        let value = client.exchange(&request, deadline, self.clock.as_ref())?;
        serde_json::from_value(value).map_err(io_error)
    }
    fn shutdown_owned(
        &mut self,
        run: &RunRecord,
        deadlines: ShutdownDeadlines,
    ) -> Result<ShutdownOutcome> {
        if let Ok(value) = request(
            run,
            LifecycleRequest::shutdown(run),
            deadlines.storage_deadline(),
            self.clock.as_ref(),
        ) {
            return serde_json::from_value(value).map_err(io_error);
        }
        let runner = run.owner_process();
        if runner.matches()? {
            nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(i32::try_from(runner.pid).map_err(io_error)?),
                nix::sys::signal::Signal::SIGTERM,
            )
            .map_err(io_error)?;
            while runner.matches()? && self.clock.now() < deadlines.storage_deadline() {
                pause(deadlines.storage_deadline(), self.clock.as_ref())?;
            }
        }
        let mut notes=vec!["runner control shutdown unavailable; descendant cleanup requires explicit reconciliation".into()];
        if runner.matches()? {
            notes.push("owned runner termination remains unconfirmed".into());
        }
        Ok(ShutdownOutcome::new(None, notes))
    }
    fn close_pane(&mut self, pane: &SpawnedPane, deadline: Instant) -> Result<()> {
        let session = match self.target {
            PaneTarget::Column(column) => &column.session,
            PaneTarget::NewWindow { session, .. } => session,
        };
        self.mux
            .bounded(crate::time::Deadline::until(deadline))
            .close_owned_pane(&pane.pane_id, session, &pane.window_id)
            .map_err(|cause| error(format!("runner pane cleanup failed: {cause}")))
    }

    fn restore_layout_after_close(&mut self, pane: &SpawnedPane, deadline: Instant) -> Result<()> {
        let mux = self.mux.bounded(crate::time::Deadline::until(deadline));
        let (managed, director) = match self.target {
            PaneTarget::Column(column) => {
                let anchor = column
                    .managed_panes
                    .first()
                    .expect("a split has a surviving anchor");
                mux.require_pane_context(anchor, &column.session, &pane.window_id)
                    .map_err(|cause| error(cause.to_string()))?;
                (
                    column.managed_panes.as_slice(),
                    column.director_pane.as_deref(),
                )
            }
            PaneTarget::NewWindow { .. } => (&[][..], None),
        };
        mux.restore_after_close(&pane.window_id, managed, director)
            .map_err(|cause| error(cause.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::MemberStatus;
    use crate::broker::members::test_support::placement;
    use crate::multiplexer::test_support::{FakeRunner, herdr_envelope};
    use crate::multiplexer::{MuxBackend, RunError};
    use crate::runtime::test_support::{
        Fixture, read_fixture_bytes, virtual_clock, write_fixture_bytes,
    };
    use crate::time::{Clock, SystemClock, test_support::TestClock};
    use serde_json::json;
    use std::sync::Arc;

    fn target() -> PaneTarget {
        PaneTarget::NewWindow {
            session: "w4".into(),
            window_name: "overflow".into(),
        }
    }

    #[test]
    fn startup_waits_for_a_private_listener_and_never_replays_a_written_prepare() {
        use crate::runtime::control::test_support::{Endpoint, bound_socket};
        use nix::sys::socket::{Backlog, listen};
        use std::fs;
        use std::io::ErrorKind::WouldBlock;
        use std::os::unix::fs::{PermissionsExt, symlink};

        let endpoint = Endpoint::new();
        let mux = MuxBackend::Herdr.for_server("server", FakeRunner::with_binary("herdr"));
        let target = target();
        let wait = |deadline| {
            NativeLaunchHost::new(&*mux, &target, "/", Arc::new(SystemClock))
                .wait_prepared(&endpoint.descriptor, deadline)
        };
        let path = endpoint.path();
        let other = path.with_file_name("other.sock");
        let foreign = bound_socket(&other, 0o600, true);
        symlink(other, path).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let cause = wait(deadline).unwrap_err();
        assert_eq!(cause.message(), "private control socket identity required");
        assert_eq!(foreign.accept().unwrap_err().kind(), WouldBlock);
        fs::remove_file(path).unwrap();

        let prepared = endpoint.prepared();
        let reply = crate::runtime::control::encode_reply(Ok(&prepared)).unwrap();
        let cases = [("bound", false), ("nonprivate", true)];
        for (name, listening) in cases {
            let mode = if listening { 0o644 } else { 0o600 };
            let listener = bound_socket(path, mode, listening);
            let deadline = Instant::now() + Duration::from_secs(2);
            std::thread::scope(|scope| {
                let peer = scope.spawn(|| {
                    std::thread::sleep(Duration::from_millis(50));
                    if listening {
                        assert_eq!(listener.accept().unwrap_err().kind(), WouldBlock, "{name}");
                        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
                    } else {
                        listen(&listener, Backlog::new(8).unwrap()).unwrap();
                    }
                    let mut stream = loop {
                        assert!(Instant::now() < deadline, "{name}");
                        match listener.accept() {
                            Ok((stream, _)) => break stream,
                            Err(cause) if cause.kind() == WouldBlock => {
                                nap_until(&SystemClock, deadline)
                            }
                            Err(cause) => panic!("{name}: {cause}"),
                        }
                    };
                    stream.set_nonblocking(true).unwrap();
                    let mut header = [0; 4];
                    read_fixture_bytes(&mut stream, &mut header, deadline);
                    let len = usize::try_from(u32::from_be_bytes(header)).unwrap();
                    assert!((1..=65536).contains(&len), "{name}");
                    let mut body = vec![0; len];
                    read_fixture_bytes(&mut stream, &mut body, deadline);
                    if !listening {
                        write_fixture_bytes(&mut stream, &reply, deadline);
                    }
                    serde_json::from_slice::<Value>(&body).unwrap()
                });
                let result = wait(deadline);
                let request = peer.join().unwrap();
                assert_eq!(request["kind"], "prepare", "{name}");
                assert_eq!(request["protocol_version"], 3, "{name}");
                let identity = json!(endpoint.descriptor.identity);
                assert_eq!(request["identity"], identity, "{name}");
                let ms = request["remaining_ms"].as_u64().unwrap();
                assert!((1..=1950).contains(&ms), "{name}");
                if listening {
                    let lost = "control endpoint disconnected before reply";
                    assert_eq!(result.unwrap_err().message(), lost, "{name}");
                } else {
                    assert_eq!(result.unwrap().identity, prepared.identity, "{name}");
                }
            });
            assert_eq!(listener.accept().unwrap_err().kind(), WouldBlock, "{name}");
            fs::remove_file(path).unwrap();
        }
    }

    fn overflow<'a>(fixture: &Fixture) -> (PendingMemberSpec<'a>, RunSettings) {
        let mut slot = placement(None);
        slot.coding_agent = "codex".into();
        slot.window_ordinal = 1;
        let member = PendingMemberSpec {
            fleet_id: fixture.run.fleet_id,
            name: "pending-worker".into(),
            placement: slot,
            window_name: "overflow".into(),
            advances_window_ordinal_from: Some(0),
            managed: None,
        };
        let settings = RunSettings {
            database_identity_json: fixture.run.database_identity_json.clone(),
            creator: fixture.run.owner_process(),
            launch_nonce: "c".repeat(64),
            requested_mode: None,
            resolved_mode: "approve-for-me".into(),
            native_version: None,
        };
        (member, settings)
    }

    #[test]
    fn managed_registration_binds_exact_assignment_and_releases_failed_task() {
        use crate::agent::{Actor, evidence, execute, plan, workflow};
        use crate::digest::sha256_hex;

        let document = b"# Launch\n\n**Status**: Approved\n\n**Progress**: 0/1 tasks complete\n\n## Implementation\n\n### Step 1: Launch\n\n- [ ] Launch. <!-- completed: -->\n";
        let assignment = "Implement this literal: $(false) {member_id}\n日本語";
        let database_url = "sqlite:///synthetic/ready fixture.db";
        let cases = [
            ("generic fallback", false, false),
            ("managed ready", true, false),
            ("prepare refusal", true, true),
        ];
        for (name, messaging, refuse_prepare) in cases {
            let mut fixture = Fixture::new();
            let actor = Actor {
                fleet_id: fixture.run.fleet_id,
                member_id: fixture.run.director_member_id,
                director_id: fixture.run.director_member_id,
                generation: 1,
                run_id: None,
                operator: false,
            };
            let path = fixture._dir.path().join("launch.md");
            std::fs::write(&path, document).unwrap();
            for name in ["spawn-plan", "workflow", "messaging"] {
                if name == "messaging" && !messaging {
                    continue;
                }
                execute(
                    &mut fixture.conn,
                    &actor,
                    "capability",
                    &json!({
                        "version": 1, "request_id": name, "fleet_id": actor.fleet_id,
                        "params": {"name": name, "state": "enabled", "expected_generation": 0}
                    }),
                )
                .unwrap();
            }
            let tx = fixture
                .conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            let opened = workflow::handle(
                &tx,
                &actor,
                "workflow-open",
                &json!({
                    "kind": "execute", "entry_mode": "execute", "path": path,
                    "document_condition": {"digest": sha256_hex(document)},
                    "review_base": "0123456789abcdef0123456789abcdef01234567",
                }),
                "open",
            )
            .unwrap();
            let workflow_id = opened["workflow_id"].as_i64().unwrap();
            let current = workflow::handle(
                &tx,
                &actor,
                "workflow-view",
                &json!({"workflow_id": workflow_id}),
                "view",
            )
            .unwrap();
            let revision = current["revision"].as_i64().unwrap();
            let task = &current["tasks"][0];
            let task_id = task["task_id"].as_i64().unwrap();
            let task_revision = task["revision"].as_i64().unwrap();
            let prompt =
                evidence::publish(&tx, &actor, "prompt", "director", b"Read the assignment.")
                    .unwrap();
            let original =
                evidence::publish(&tx, &actor, "assignment", "director", assignment.as_bytes())
                    .unwrap();
            let planned = plan::handle(
                &tx,
                &actor,
                "spawn-plan",
                &json!({
                    "workflow_id": workflow_id, "expected_revision": revision, "role": "tester",
                    "prompt_evidence_id": prompt, "assignment_evidence_id": original,
                    "backend": "codex", "task_id": task_id, "expected_task_revision": task_revision,
                }),
                "plan",
            )
            .unwrap();
            let plan_id = planned["plan_id"].as_i64().unwrap();
            tx.commit().unwrap();
            let prepared = plan::test_support::load(&fixture.conn, actor.clone(), plan_id).unwrap();
            let (mut member, settings) = overflow(&fixture);
            member.managed = Some((&prepared, database_url));
            if refuse_prepare {
                let mut host = Host::new(&fixture, Launch::FastExit);
                let deadline = host.clock().now() + Duration::from_secs(5);
                let diagnostic = "test managed preparation refusal";
                let failure = create_registered(
                    &mut fixture.conn,
                    &member,
                    &settings,
                    |_, pending| {
                        assert!(pending.managed_prompt.is_some(), "{name}");
                        Err(error(diagnostic))
                    },
                    &mut host,
                    deadline,
                )
                .err()
                .expect("managed preparation must fail");
                assert_eq!(failure.message(), diagnostic, "{name}");
                assert!(host.calls.is_empty(), "{name}: {:?}", host.calls);
                let run = failed_run(&fixture.conn, name, CleanupState::Complete);
                let admitted_run: i64 = fixture
                    .conn
                    .query_row(
                        "SELECT run_id FROM agent_spawn_admissions WHERE plan_id=?1",
                        [plan_id],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(admitted_run, run.run_id, "{name}");
                let restored: (i64, String, Option<i64>) = fixture
                    .conn
                    .query_row(
                        "SELECT revision,state,member_id FROM agent_tasks WHERE task_id=?1",
                        [task_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .unwrap();
                assert_eq!(
                    restored,
                    (task_revision + 2, "pending".into(), None),
                    "{name}"
                );
                let recipient = Actor {
                    member_id: run.member_id,
                    run_id: Some(run.run_id),
                    ..actor.clone()
                };
                assert!(
                    evidence::read(&fixture.conn, &recipient, &original).is_err(),
                    "{name}"
                );
                assert!(
                    plan::test_support::load(&fixture.conn, actor, plan_id).is_err(),
                    "{name}"
                );
                continue;
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            let (pending, result) =
                register_pending_run(&mut fixture.conn, &member, &settings, deadline);
            result.unwrap();
            let pending = pending.unwrap();
            let startup = pending.managed_prompt.unwrap();
            let run = pending.run;
            assert!(startup.contains("ROLE: tester\n"));
            assert!(startup.contains(&format!("TASK REVISION: {}\n", task_revision + 1)));
            for binding in [
                format!("FLEET ID: {}", actor.fleet_id),
                format!("DIRECTOR MEMBER ID: {}", actor.member_id),
                format!("YOUR MEMBER ID: {}", run.member_id),
                format!("DATABASE URL: {database_url}"),
            ] {
                assert!(
                    startup.lines().any(|line| line == binding),
                    "{name}: {binding}"
                );
            }
            let generic_commands: Vec<_> = startup
                .lines()
                .filter(|line| line.contains("cafleet message send --from-member-id"))
                .collect();
            let managed_commands: Vec<_> = startup
                .lines()
                .filter(|line| line.contains("cafleet agent ready"))
                .collect();
            let ready_params = json!({
                "workflow_id": workflow_id,
                "assignment_revision": task_revision + 1,
            });
            if messaging {
                let expected = format!(
                    "MANAGED READY COMMAND: cafleet agent ready --params '{ready_params}' \
                     --request-id ready-{} --database-url '{database_url}'",
                    run.run_id
                );
                assert_eq!(managed_commands, [expected.as_str()], "{name}");
                assert!(generic_commands.is_empty(), "{name}: {generic_commands:?}");
            } else {
                let expected = format!(
                    "READY COMMAND: cafleet message send --from-member-id {} --to-member-id {} \
                     \"ready\" --database-url '{database_url}'",
                    run.member_id, actor.member_id
                );
                assert_eq!(generic_commands, [expected.as_str()], "{name}");
                assert!(managed_commands.is_empty(), "{name}: {managed_commands:?}");
            }
            assert_eq!(startup.contains("READY MODE: generic"), !messaging);
            assert!(startup.ends_with("Read the assignment."));
            let recipient = Actor {
                member_id: run.member_id,
                run_id: Some(run.run_id),
                ..actor.clone()
            };
            assert_eq!(
                evidence::read(&fixture.conn, &recipient, &original).unwrap(),
                assignment.as_bytes()
            );
            let (head, digest): (i64, String) = fixture.conn.query_row(
                "SELECT assignment_message_id,startup_digest FROM agent_spawn_admissions WHERE plan_id=?1",
                [plan_id], |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
            assert_eq!(digest, sha256_hex(startup.as_bytes()));
            let message = broker::messaging::oldest_queued_message(&fixture.conn, run.member_id)
                .unwrap()
                .unwrap();
            assert_eq!(
                (message.message_id, message.text.as_str()),
                (head, assignment)
            );
            assert_eq!(
                broker::messaging::awaiting_managed_ready(&fixture.conn, head).unwrap(),
                messaging
            );
            assert!(plan::test_support::load(&fixture.conn, actor.clone(), plan_id).is_err());

            let reuse = json!({
                    "workflow_id": workflow_id, "expected_revision": revision + 1,
                    "task_id": task_id, "expected_task_revision": task_revision + 1,
                    "role": "tester", "backend": "codex", "required_input_tokens": 100,
                    "observation": {"run_id": run.run_id, "remaining_tokens": 100}
            });
            let dispatch = |conn: &mut Connection, operation, request_id, params: &Value| {
                execute(
                    conn,
                    &actor,
                    operation,
                    &json!({
                        "version": 1, "request_id": request_id, "fleet_id": actor.fleet_id,
                        "params": params,
                    }),
                )
            };
            let select = |conn: &mut Connection, params: &Value| {
                dispatch(conn, "reuse-plan", "check-reuse", params).unwrap()
            };
            let view_reuse = |conn: &mut Connection, params: &Value| {
                dispatch(
                    conn,
                    "workflow-view",
                    "check-reuse-view",
                    &json!({
                        "workflow_id": workflow_id,
                        "task_id": task_id,
                        "reuse": {
                            "member_id": run.member_id,
                            "role": params["role"],
                            "backend": params["backend"],
                            "revision": params["expected_revision"],
                            "remaining_context": params["observation"]["remaining_tokens"],
                            "required_context": params["required_input_tokens"],
                            "independent_first_review": false,
                        }
                    }),
                )
                .unwrap()["session_reuse"]["eligible"]
                    .as_bool()
                    .expect("workflow-view reports session reuse eligibility")
            };
            let snapshot =
                |conn: &Connection| crate::db::test_support::table_snapshot(conn, |_| true);
            let before_pending = snapshot(&fixture.conn);
            assert_eq!(
                select(&mut fixture.conn, &reuse)["reason"],
                "no_eligible_session"
            );
            assert!(
                !view_reuse(&mut fixture.conn, &reuse),
                "{name}: pending run"
            );
            assert_eq!(snapshot(&fixture.conn), before_pending);
            fixture.run = run.clone();
            let (_artifacts, lock, _owner) = fixture.running_owner();
            drop(lock);
            let before_running = snapshot(&fixture.conn);
            let selected = select(&mut fixture.conn, &reuse);
            assert_eq!(selected["selection"], "reuse");
            assert_eq!(selected["member_id"], run.member_id);
            assert_eq!(selected["run_id"], run.run_id);
            assert!(
                view_reuse(&mut fixture.conn, &reuse),
                "{name}: current task"
            );
            for (scenario, role, remaining_tokens, reason) in [
                ("low context", "tester", 99, "insufficient_context"),
                ("stale role", "programmer", 100, "no_eligible_session"),
                ("first review", "reviewer", 100, "independent_review"),
            ] {
                let mut request = reuse.clone();
                request["observation"]["remaining_tokens"] = json!(remaining_tokens);
                request["role"] = json!(role);
                let selected = select(&mut fixture.conn, &request);
                assert_eq!(selected["selection"], "fresh", "{name}: {scenario}");
                assert_eq!(selected["reason"], reason, "{name}: {scenario}");
                assert!(
                    !view_reuse(&mut fixture.conn, &request),
                    "{name}: {scenario}"
                );
            }
            assert_eq!(snapshot(&fixture.conn), before_running);

            let (audit, audit_digest): (String, String) = fixture
                .conn
                .query_row(
                    "SELECT audit,audit_digest FROM agent_spawn_plans WHERE plan_id=?1",
                    [plan_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            let mut stale_audit: Value = serde_json::from_str(&audit).unwrap();
            stale_audit["prefix_digest"] = json!(sha256_hex(b"previous instruction policy"));
            let stale_audit = stale_audit.to_string();
            let set_audit = |conn: &Connection, audit: &str, digest: &str| {
                assert_eq!(
                    conn.execute(
                        "UPDATE agent_spawn_plans SET audit=?1,audit_digest=?2 WHERE plan_id=?3",
                        rusqlite::params![audit, digest, plan_id],
                    )
                    .unwrap(),
                    1
                );
            };
            set_audit(
                &fixture.conn,
                &stale_audit,
                &sha256_hex(stale_audit.as_bytes()),
            );
            assert_eq!(
                select(&mut fixture.conn, &reuse)["selection"],
                "fresh",
                "{name}: stale instruction policy"
            );
            assert!(
                !view_reuse(&mut fixture.conn, &reuse),
                "{name}: stale instruction policy"
            );
            set_audit(&fixture.conn, &audit, &audit_digest);
            assert_eq!(snapshot(&fixture.conn), before_running);

            for (state, generation) in [("disabled", 1), ("enabled", 2)] {
                let changed = dispatch(
                    &mut fixture.conn,
                    "capability",
                    state,
                    &json!({"name": "spawn-plan", "state": state, "expected_generation": generation}),
                )
                .unwrap();
                assert_eq!(changed["generation"], generation + 1, "{name}: {state}");
            }
            assert_eq!(
                select(&mut fixture.conn, &reuse)["selection"],
                "fresh",
                "{name}: re-enabled spawn-plan"
            );
            assert!(
                !view_reuse(&mut fixture.conn, &reuse),
                "{name}: re-enabled spawn-plan"
            );

            let ready = json!({
                "version": 1, "request_id": format!("ready-{}", run.run_id), "fleet_id": actor.fleet_id,
                "params": ready_params
            });
            if messaging {
                let direct = execute(&mut fixture.conn, &recipient, "ready", &ready).unwrap();
                assert_eq!(direct["assignment_message_id"], head);
                assert_eq!(direct["assignment_text"], assignment);
            } else {
                let error = execute(&mut fixture.conn, &recipient, "ready", &ready).unwrap_err();
                assert!(error.message().starts_with("unsupported"), "{error}");
                broker::send_message(&mut fixture.conn, run.member_id, actor.member_id, "ready")
                    .unwrap();
                assert!(!broker::messaging::awaiting_managed_ready(&fixture.conn, head).unwrap());
            }
        }
    }

    #[test]
    fn create_reviewer_can_reuse_workflow_session_after_full_review() {
        use crate::agent::{Actor, evidence, execute, plan};
        use crate::digest::sha256_hex;

        let mut fixture = Fixture::new();
        let director = Actor {
            fleet_id: fixture.run.fleet_id,
            member_id: fixture.run.director_member_id,
            director_id: fixture.run.director_member_id,
            generation: 1,
            run_id: None,
            operator: false,
        };
        let dispatch = |conn: &mut Connection, actor: &Actor, operation: &str, key, params| {
            execute(
                conn,
                actor,
                operation,
                &json!({
                    "version": 1, "request_id": key, "fleet_id": actor.fleet_id, "params": params,
                }),
            )
            .unwrap()
        };
        for name in ["spawn-plan", "workflow"] {
            dispatch(
                &mut fixture.conn,
                &director,
                "capability",
                name,
                json!({"name": name, "state": "enabled", "expected_generation": 0}),
            );
        }
        let path = fixture._dir.path().join("review.md");
        let document = b"# Example\n\n**Status**: Approved\n\n## Overview\n\nExisting wording.\n";
        std::fs::write(&path, document).unwrap();
        let digest = sha256_hex(document);
        let opened = dispatch(
            &mut fixture.conn,
            &director,
            "workflow-open",
            "open-review",
            json!({
                "kind": "create", "entry_mode": "review_only", "user_choice": "review_only",
                "path": path, "document_condition": {"digest": digest},
            }),
        );
        let workflow_id = opened["workflow_id"].as_i64().unwrap();
        let prompt =
            evidence::publish(&fixture.conn, &director, "prompt", "director", b"Review.").unwrap();
        let planned = dispatch(
            &mut fixture.conn,
            &director,
            "spawn-plan",
            "plan-reviewer",
            json!({
                "workflow_id": workflow_id, "expected_revision": opened["revision"],
                "role": "reviewer", "backend": "codex", "prompt_evidence_id": prompt,
            }),
        );
        let plan_id = planned["plan_id"].as_i64().unwrap();
        let prepared = plan::test_support::load(&fixture.conn, director.clone(), plan_id).unwrap();
        let (mut member, settings) = overflow(&fixture);
        member.managed = Some((&prepared, "sqlite:///synthetic/review.db"));
        let (pending, result) = register_pending_run(
            &mut fixture.conn,
            &member,
            &settings,
            Instant::now() + Duration::from_secs(5),
        );
        result.unwrap();
        fixture.run = pending.unwrap().run;
        let (_artifacts, lock, _owner) = fixture.running_owner();
        drop(lock);
        let reviewer = Actor {
            member_id: fixture.run.member_id,
            run_id: Some(fixture.run.run_id),
            ..director
        };
        let view = |conn: &mut Connection, revision: &Value, independent_first_review| {
            dispatch(
                conn,
                &reviewer,
                "workflow-view",
                "reviewer-reuse",
                json!({
                    "workflow_id": workflow_id,
                    "reuse": {
                        "member_id": reviewer.member_id, "role": "reviewer", "backend": "codex",
                        "revision": revision, "remaining_context": 100, "required_context": 100,
                        "independent_first_review": independent_first_review,
                    },
                }),
            )
        };
        let before = view(&mut fixture.conn, &opened["revision"], false);
        assert_eq!(before["tasks"], json!([]));
        assert_eq!(before["session_reuse"]["eligible"], false);

        let reviewed = dispatch(
            &mut fixture.conn,
            &reviewer,
            "workflow-transition",
            "record-full-review",
            json!({
                "workflow_id": workflow_id, "target_id": workflow_id, "action": "record-review",
                "expected_workflow_revision": before["revision"],
                "expected_document_revision": digest,
                "payload": {"coverage": "full", "outcome": "approved"},
            }),
        );
        let continuation = view(&mut fixture.conn, &reviewed["revision"], false);
        assert_eq!(continuation["tasks"], json!([]));
        assert_eq!(continuation["session_reuse"]["eligible"], true);
        let independent = view(&mut fixture.conn, &reviewed["revision"], true);
        assert_eq!(independent["session_reuse"]["eligible"], false);
    }

    #[test]
    fn rejected_overflow_run_rolls_back_member_placement_and_window_ordinal() {
        use crate::db::test_support::table_snapshot;

        let mut fixture = Fixture::new();
        let (member, settings) = overflow(&fixture);
        fixture
            .conn
            .execute_batch(
                "CREATE TRIGGER reject_run BEFORE INSERT ON member_runs
             BEGIN SELECT RAISE(ABORT,'pending run insert failure'); END",
            )
            .unwrap();
        let mut host = Host::new(&fixture, Launch::FastExit);
        let before = table_snapshot(&host.conn, |_| true);
        let deadline = virtual_clock().now() + Duration::from_secs(2);
        let cause = create_registered(
            &mut fixture.conn,
            &member,
            &settings,
            |_, _| panic!("prepare must follow registration"),
            &mut host,
            deadline,
        )
        .err()
        .expect("rejected run");
        assert_eq!(
            cause.message(),
            "database error: pending run insert failure"
        );
        assert_eq!(table_snapshot(&host.conn, |_| true), before);
        assert!(host.calls.is_empty());
    }

    #[test]
    fn creation_expiring_after_commit_rolls_back_the_registered_run() {
        let cases = [("rollback commits", false), ("rollback rejected", true)];
        for (name, reject_rollback) in cases {
            let mut fixture = Fixture::new();
            let mut host = Host::new(&fixture, Launch::FastExit);
            let (member, settings) = overflow(&fixture);
            let mode: String = fixture
                .conn
                .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
                .unwrap();
            assert_eq!(mode, "wal", "{name}");
            if reject_rollback {
                fixture
                    .conn
                    .execute_batch(
                        "CREATE TRIGGER reject_rollback BEFORE UPDATE OF status ON member_runs
                         WHEN NEW.status='failed'
                         BEGIN SELECT RAISE(ABORT,'pending run rollback failure'); END",
                    )
                    .unwrap();
            }
            let deadline = Instant::now() + Duration::from_secs(1);
            let mut first_commit = true;
            fixture
                .conn
                .wal_hook(Some(move |_: &mut rusqlite::hooks::Wal, _| {
                    if std::mem::take(&mut first_commit) {
                        std::thread::sleep(
                            deadline.saturating_duration_since(Instant::now())
                                + Duration::from_millis(1),
                        );
                    }
                    Ok(())
                }))
                .unwrap();
            let cause = create_registered(
                &mut fixture.conn,
                &member,
                &settings,
                |_, _| panic!("{name}: expired registration must skip preparation"),
                &mut host,
                deadline,
            )
            .err()
            .expect(name);
            assert!(host.calls.is_empty(), "{name}");
            let message = cause.message();
            let timeout = CafleetError::DeadlineExceeded.message();
            assert_eq!(message.lines().next(), Some(timeout.as_ref()), "{name}");
            if reject_rollback {
                let run_id: i64 = host
                    .conn
                    .query_row(
                        "SELECT run_id FROM member_runs WHERE launch_nonce=?1",
                        [&settings.launch_nonce],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert!(
                    message.contains("pending run rollback failure"),
                    "{name}: {message}"
                );
                assert!(
                    message.contains(&format!("run {run_id}")),
                    "{name}: {message}"
                );
            } else {
                let run = failed_run(&host.conn, name, CleanupState::Complete);
                assert!(run.ended_at.is_some(), "{name}");
                assert_eq!(run.started_at, None, "{name}");
                assert_eq!(run.child_pid, None, "{name}");
            }
        }
    }

    fn launch(
        fixture: &mut Fixture,
        host: &mut impl LaunchHost,
        unwind: bool,
    ) -> Result<LaunchOutcome> {
        let (member, settings) = overflow(fixture);
        let mut spec = fixture.spec();
        spec.argv.push("private-assignment".into());
        let deadline = host.clock().now() + Duration::from_secs(10);
        create_registered(
            &mut fixture.conn,
            &member,
            &settings,
            |conn, pending| {
                let id = pending.run.run_id;
                let artifacts = RunArtifacts::create_with_deadline(conn, id, deadline)?;
                if unwind {
                    let run = storage::get_run(conn, id)?;
                    artifacts.write_descriptor(&LaunchDescriptor::new(&run, spec)?)?;
                    panic!("preparation unwind");
                }
                Ok((artifacts, spec))
            },
            host,
            deadline,
        )
    }

    fn failed_run(conn: &Connection, name: &str, expected: CleanupState) -> RunRecord {
        let (id, status, ordinal): (i64, MemberStatus, i64) = conn
            .query_row(
                "SELECT r.run_id,m.status,f.last_window_ordinal FROM member_runs r
             JOIN members m USING(member_id) JOIN fleets f ON f.fleet_id=r.fleet_id
             WHERE m.name='pending-worker'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!((status, ordinal), (MemberStatus::Deregistered, 1), "{name}");
        let run = storage::get_run(conn, id).unwrap();
        assert_eq!(run.status, RunStatus::Failed, "{name}");
        assert_eq!(run.cleanup_state, expected, "{name}");
        let slot = crate::runtime::artifacts::placement_of(conn, run.member_id).unwrap();
        assert_eq!(slot, None, "{name}");
        let paths = RuntimePaths::for_run(&run.database_identity_json, id).unwrap();
        assert!(!paths.descriptor.try_exists().unwrap(), "{name}");
        run
    }

    #[test]
    fn adapter_failure_compensates_only_known_panes_and_records_private_diagnostics() {
        let known = format!("w4:p9\n{}", "界".repeat(200));
        let cases = [
            ("blank ID", " \t", CleanupState::Incomplete),
            ("failed close", known.as_str(), CleanupState::Incomplete),
            ("closed", "w4:p7", CleanupState::Complete),
        ];
        for (name, pane, state) in cases {
            let mut fixture = Fixture::new();
            let runner = FakeRunner::with_binary("herdr");
            runner.respond(Ok(herdr_envelope(json!({
                "tab": {"tab_id":"w4:t1"},
                "root_pane": {"pane_id":pane, "workspace_id":"w4", "tab_id":"w4:t1"}
            }))));
            let refused = |text: &str| {
                Err(RunError::Failed {
                    stderr: text.into(),
                })
            };
            runner.respond(refused("run refused"));
            runner.respond(Ok(herdr_envelope(json!({
                "pane": {"pane_id":pane, "workspace_id":"w4", "tab_id":"w4:t1"}
            }))));
            if state == CleanupState::Complete {
                runner.succeed(1);
                runner.respond(Ok(herdr_envelope(json!({"panes":[]}))));
            } else {
                runner.respond(refused("private-close-detail"));
            }
            let mux = MuxBackend::Herdr.for_server("server", runner.clone());
            let target = target();
            let mut host = NativeLaunchHost::new(&*mux, &target, "/private-cwd", virtual_clock());
            let failure = launch(&mut fixture, &mut host, false).err().expect(name);
            let run = failed_run(&fixture.conn, name, state);
            let diagnostics = run.cleanup_diagnostics_json.unwrap();
            let calls = runner.run_argvs();
            if pane.trim().is_empty() {
                assert!(failure.message().contains("empty pane ID"), "{name}");
                assert_eq!(calls.len(), 1, "{name}");
                assert_eq!(&calls[0][3..5], ["tab", "create"], "{name}");
                let note = "pane ID unknown; pane cleanup unconfirmed";
                assert_eq!(diagnostics, json!([note]), "{name}");
            } else {
                assert!(failure.message().contains("run refused"), "{name}");
                assert_eq!(
                    &calls[2][3..],
                    ["pane", "current", "--pane", pane],
                    "{name}"
                );
                assert_eq!(&calls[3][3..], ["pane", "close", pane], "{name}");
                if state == CleanupState::Complete {
                    assert_eq!(diagnostics, json!([]), "{name}");
                    assert_eq!(&calls[4][3..], ["pane", "list"], "{name}");
                    continue;
                }
                assert!(failure.message().contains("private-close-detail"), "{name}");
                assert_eq!(calls.len(), 4, "{name}");
                let note = diagnostics[0].as_str().unwrap();
                assert_eq!(diagnostics.as_array().unwrap().len(), 1, "{name}");
                assert!(note.starts_with("cleanup failed for pane w4:p9 "), "{name}");
                assert!(note.len() <= 512, "{name}");
                assert!(!note.contains(char::is_control), "{name}");
                for private in ["private", "--descriptor", "__member-run"] {
                    assert!(!note.contains(private), "{name}: {note}");
                }
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Launch {
        FastExit,
        Stale,
        Rejected,
        WrongChild,
        LostReply,
        DescriptorChanged,
        PreparePanic,
        SpawnPanic,
    }

    struct Host {
        conn: Connection,
        clock: Arc<TestClock>,
        case: Launch,
        calls: Vec<&'static str>,
        lock: Option<RunLock>,
    }

    impl Host {
        fn new(fixture: &Fixture, case: Launch) -> Self {
            let url = format!("sqlite:///{}", fixture.conn.path().unwrap());
            Self {
                conn: crate::db::connect(&url).unwrap(),
                clock: virtual_clock(),
                case,
                calls: Vec::new(),
                lock: None,
            }
        }
    }

    fn pane() -> SpawnedPane {
        SpawnedPane {
            pane_id: "%9".into(),
            window_id: "@4".into(),
        }
    }

    impl LaunchHost for Host {
        fn clock(&self) -> Arc<dyn Clock> {
            self.clock.clone()
        }

        fn current_executable(&self) -> Result<PathBuf> {
            Ok("/absolute/cafleet".into())
        }

        fn split_runner(
            &mut self,
            _: &str,
            argv: &[String],
            _: Instant,
        ) -> std::result::Result<SpawnedPane, PaneSpawnFailure> {
            self.calls.push("split");
            let descriptor = load_descriptor(&self.conn, std::path::Path::new(&argv[5]))?;
            assert_eq!(descriptor.spawn.argv.last().unwrap(), "private-assignment");
            Ok(pane())
        }

        fn wait_prepared(
            &mut self,
            descriptor: &LaunchDescriptor,
            deadline: Instant,
        ) -> Result<Prepared> {
            self.calls.push("prepare");
            let run = storage::get_run(&self.conn, descriptor.identity.run_id)?;
            assert_eq!(run.child_pid, None);
            let runner = ProcessIdentity::current()?;
            let lock = RunLock::acquire(&self.conn, &run.owner())?.unwrap();
            let owner = lock.transfer_to_runner_with_deadline(
                &mut self.conn,
                &run.owner(),
                runner.clone(),
                deadline,
                self.clock.as_ref(),
            )?;
            self.lock = Some(lock);
            let mut identity = descriptor.identity.clone();
            if self.case != Launch::Stale {
                identity.owner_epoch = owner.owner_epoch;
            }
            if self.case == Launch::Rejected {
                self.conn.execute_batch(
                    "CREATE TRIGGER veto BEFORE UPDATE OF mux_pane_id ON member_placements
                     BEGIN SELECT RAISE(ABORT,'publication rejected'); END",
                )?;
            }
            Ok(Prepared { identity, runner })
        }

        fn start(&mut self, prepared: &Prepared, slot: &Placement, _: Instant) -> Result<Started> {
            self.calls.push("start");
            let run = storage::get_run(&self.conn, prepared.identity.run_id)?;
            assert_eq!(run.status, RunStatus::Prepared);
            let stored = broker::get_member(&self.conn, run.member_id, run.fleet_id)?.unwrap();
            assert_eq!(&stored.placement, slot);
            assert_eq!(slot.mux_pane_id.as_deref(), Some("%9"));
            assert_eq!(slot.mux_window_id.as_deref(), Some("@4"));
            assert_eq!(slot.mux_window_name.as_deref(), Some("overflow"));
            assert_eq!(slot.window_ordinal, 1);
            let mut child = ProcessIdentity {
                pid: run.owner_pid + 1_000_000,
                start_identity: "child-start".into(),
            };
            let at = self.clock.wall_stamp();
            self.conn.execute(
                "UPDATE member_runs SET status='running',child_pid=?1,child_start_identity=?2,
                 started_at=?3 WHERE run_id=?4",
                params![child.pid, child.start_identity, at, run.run_id],
            )?;
            match self.case {
                Launch::WrongChild => child.pid += 1,
                Launch::LostReply => return Err(error("lost reply")),
                Launch::DescriptorChanged => {
                    let paths = RuntimePaths::for_run(&run.database_identity_json, run.run_id)?;
                    let original = paths.descriptor.with_extension("original");
                    std::fs::rename(&paths.descriptor, &original).map_err(io_error)?;
                    std::fs::copy(&original, &paths.descriptor).map_err(io_error)?;
                }
                Launch::SpawnPanic => panic!("spawn unwind"),
                Launch::FastExit => {
                    let exit = ObservedTransition {
                        run_id: run.run_id,
                        event_seq: 1,
                        episode_seq: None,
                        kind: RuntimeEventKind::RunnerExited,
                        classification: None,
                        observed_at: at,
                        evidence_json: run_evidence(&run, "native-exit", 1)?,
                        close_reason: None,
                        cause_json: Some(
                            json!({"kind":"native_exit","exit_code":7,"exit_signal":null}),
                        ),
                    };
                    persist_transition(&mut self.conn, &run.owner(), &exit, PersistenceMode::Live)?;
                }
                _ => unreachable!("start after {:?}", self.case),
            }
            Ok(Started {
                identity: prepared.identity.clone(),
                runner: prepared.runner.clone(),
                child,
            })
        }

        fn shutdown_owned(
            &mut self,
            run: &RunRecord,
            deadlines: ShutdownDeadlines,
        ) -> Result<ShutdownOutcome> {
            self.lock
                .take()
                .unwrap()
                .validate(&self.conn, &run.owner())?;
            assert_eq!(
                deadlines.storage_deadline(),
                self.clock.now() + Duration::from_secs(4)
            );
            self.calls.push("shutdown");
            if self.case == Launch::LostReply {
                return Err(error("shutdown failed"));
            }
            if self.case == Launch::DescriptorChanged {
                let paths = RuntimePaths::for_run(&run.database_identity_json, run.run_id)?;
                std::fs::rename(
                    paths.descriptor.with_extension("original"),
                    &paths.descriptor,
                )
                .map_err(io_error)?;
            }
            Ok(ShutdownOutcome::complete(None))
        }

        fn close_pane(&mut self, owned: &SpawnedPane, _: Instant) -> Result<()> {
            assert_eq!(owned, &pane());
            self.calls.push("close");
            if self.case == Launch::LostReply {
                return Err(error("close failed"));
            }
            Ok(())
        }
    }

    #[test]
    fn published_placement_precedes_one_start_even_when_the_child_exits_immediately() {
        let mut fixture = Fixture::new();
        let mut host = Host::new(&fixture, Launch::FastExit);
        let outcome = launch(&mut fixture, &mut host, false).unwrap();
        assert_eq!(host.calls, ["split", "prepare", "start"]);
        let run = outcome.run;
        assert_eq!(run.status, RunStatus::Exited);
        assert_eq!(run.exit_code, Some(7));
        assert_eq!(run.child_pid, Some(outcome.started.child.pid));
        assert_eq!(run.member_id, outcome.member.member_id);
        assert_eq!(outcome.placement.mux_pane_id, Some(pane().pane_id));
        let paths = RuntimePaths::for_run(&run.database_identity_json, run.run_id).unwrap();
        assert!(!paths.descriptor.try_exists().unwrap());
        let message =
            broker::messaging::oldest_queued_message(&fixture.conn, run.director_member_id)
                .unwrap()
                .unwrap();
        let payload: Value = serde_json::from_str(&message.text).unwrap();
        assert_eq!(payload["kind"], "runner_exited");
        assert_eq!(payload["cause"]["exit_code"], 7);
    }

    #[test]
    fn launch_failure_keeps_the_primary_error_and_compensates_owned_resources_once() {
        let cases = [
            (Launch::Stale, "identity mismatch", false),
            (Launch::Rejected, "publication rejected", false),
            (Launch::WrongChild, "matching completed native spawn", true),
            (Launch::LostReply, "lost reply", true),
            (
                Launch::DescriptorChanged,
                "descriptor identity changed before unlink",
                true,
            ),
        ];
        for (case, primary, started) in cases {
            let mut fixture = Fixture::new();
            let mut host = Host::new(&fixture, case);
            let cause = launch(&mut fixture, &mut host, false).err().expect(primary);
            let text = cause.message();
            assert!(
                text.lines().next().unwrap().contains(primary),
                "{case:?}: {cause}"
            );
            let calls: &[&str] = if started {
                &["split", "prepare", "start", "shutdown", "close"]
            } else {
                &["split", "prepare", "shutdown", "close"]
            };
            assert_eq!(host.calls, calls, "{case:?}");
            let (state, notes) = if case == Launch::LostReply {
                let expected = "lost reply\nshutdown failed\nclose failed";
                assert_eq!(text, expected, "{case:?}");
                let notes = json!(["shutdown failed", "close failed"]);
                (CleanupState::Incomplete, notes)
            } else {
                (CleanupState::Complete, json!([]))
            };
            let run = failed_run(&fixture.conn, primary, state);
            assert_eq!(run.cleanup_diagnostics_json, Some(notes), "{case:?}");
            assert_eq!(run.child_pid.is_some(), started, "{case:?}");
        }
    }

    #[test]
    fn unwind_cleans_up_only_the_effects_owned_at_interruption() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let owned = ["split", "prepare", "start", "shutdown", "close"];
        let cases = [
            (Launch::PreparePanic, "preparation unwind", &[][..]),
            (Launch::SpawnPanic, "spawn unwind", &owned[..]),
        ];
        for (case, message, calls) in cases {
            let mut fixture = Fixture::new();
            let mut host = Host::new(&fixture, case);
            let panic = catch_unwind(AssertUnwindSafe(|| {
                launch(&mut fixture, &mut host, case == Launch::PreparePanic)
            }))
            .err()
            .expect(message);
            assert_eq!(panic.downcast_ref::<&str>(), Some(&message), "{case:?}");
            assert_eq!(host.calls, calls, "{case:?}");
            failed_run(&fixture.conn, message, CleanupState::Complete);
        }
    }

    struct Shutdown {
        clock: Arc<TestClock>,
        calls: Vec<&'static str>,
        deadlines: Vec<Instant>,
    }

    impl ShutdownHost for Shutdown {
        fn clock(&self) -> &dyn Clock {
            self.clock.as_ref()
        }
        fn gate_programmatic_input(&mut self) {
            self.calls.push("gate");
        }
        fn term_verified_descendants(&mut self) -> Result<()> {
            self.calls.push("term");
            Err(error("term failed"))
        }
        fn drain_and_reap_until(&mut self, deadline: Instant) -> Result<Option<ChildExit>> {
            self.deadlines.push(deadline);
            self.clock.advance(deadline - self.clock.now());
            Ok(None)
        }
        fn kill_verified_survivors(&mut self) -> Result<()> {
            self.calls.push("kill");
            Ok(())
        }
        fn close_pty(&mut self) -> Result<()> {
            self.calls.push("close");
            Ok(())
        }
        fn final_native_exit(&mut self) -> Result<Option<ChildExit>> {
            Ok(Some(ChildExit::Signal(9)))
        }
        fn native_was_spawned(&self) -> bool {
            true
        }
        fn flush_display_until(&mut self, deadline: Instant) -> Result<u64> {
            self.deadlines.push(deadline);
            self.clock.advance(deadline - self.clock.now());
            Ok(13)
        }
        fn finish_events_until(
            &mut self,
            deadline: Instant,
            _: Option<ChildExit>,
        ) -> Result<(u64, u64)> {
            self.deadlines.push(deadline);
            Ok((2, 3))
        }
        fn restore_terminal(&mut self) -> Result<()> {
            self.calls.push("restore");
            Ok(())
        }
    }

    #[test]
    fn shutdown_retains_the_original_deadlines_and_restores_after_failures() {
        let clock = virtual_clock();
        let start = clock.now();
        let deadlines = ShutdownDeadlines::starting_now(&*clock);
        clock.advance(Duration::from_secs(1));
        let mut host = Shutdown {
            clock,
            calls: vec![],
            deadlines: vec![],
        };
        let outcome = shutdown(&mut host, deadlines, None);
        assert_eq!(host.calls, ["gate", "term", "kill", "close", "restore"]);
        assert_eq!(
            host.deadlines,
            [2, 3, 4].map(|s| start + Duration::from_secs(s))
        );
        assert_eq!(outcome.native_exit, Some(ChildExit::Signal(9)));
        assert_eq!(outcome.cleanup_state, CleanupState::Incomplete);
        assert_eq!(
            outcome.diagnostics,
            [
                "term failed",
                "display truncated: 13 undelivered bytes",
                "pending events=2 unsaved observation gap=3",
            ]
        );
    }

    #[test]
    fn runner_exit_status_keeps_native_code_signal_and_cleanup_outcome_distinct() {
        for (native, complete, expected) in [
            (Some(ChildExit::Code(0)), true, 0),
            (Some(ChildExit::Code(7)), true, 7),
            (Some(ChildExit::Signal(15)), true, 143),
            (Some(ChildExit::Code(0)), false, 1),
            (Some(ChildExit::Code(7)), false, 7),
            (Some(ChildExit::Signal(15)), false, 143),
            (None, false, 1),
        ] {
            assert_eq!(
                runner_exit_status(native, complete).unwrap(),
                expected,
                "native {native:?}, cleanup complete: {complete}"
            );
        }
        assert!(
            runner_exit_status(None, true).is_err(),
            "complete cleanup without a native exit"
        );
    }
}
