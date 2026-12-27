use crate::broker::Placement;
use crate::broker::runtime as storage;
use crate::broker::runtime::*;
use crate::config::Settings;
use crate::pane_lock::PaneLock;
use crate::runtime::*;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::Transaction;
use rusqlite::params;
use serde_json::json;
use std::sync::Arc;
use std::time::Instant;

use super::artifacts::{RecoveryArtifactLoss, RecoveryLock, recovery_paths};

#[derive(Debug)]
pub(crate) enum ProcessEvidence {
    Alive,
    Terminated,
    Unknown,
}
#[derive(Debug)]
pub(crate) enum RecoveryHealth {
    Matching,
    Unavailable(String),
}
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum RecoveryBoundary {
    AfterSnapshot,
    BeforeTakeover,
    AfterTakeover,
    AfterCommit,
    BeforeFinish,
}
pub(crate) trait RecoveryHost {
    fn clock(&self) -> std::sync::Arc<dyn crate::time::Clock>;
    fn current_process(&mut self) -> Result<ProcessIdentity>;
    fn process_evidence(
        &mut self,
        process: &ProcessIdentity,
        deadline: Instant,
    ) -> Result<ProcessEvidence>;
    fn health(&mut self, run: &RunRecord, deadline: Instant) -> Result<RecoveryHealth>;
    fn cleanup_owned(
        &mut self,
        run: &RunRecord,
        deadlines: ShutdownDeadlines,
    ) -> Result<ShutdownOutcome>;
    fn unlink_descriptor(&mut self, path: &std::path::Path, deadline: Instant) -> Result<()> {
        unlink_descriptor_file(path, deadline, &*self.clock())
    }
    #[cfg(test)]
    fn checkpoint(&mut self, _: RecoveryBoundary, _: &RunRecord, _: Instant) -> Result<()> {
        Ok(())
    }
}

fn unlink_descriptor_file(
    path: &std::path::Path,
    deadline: Instant,
    clock: &dyn crate::time::Clock,
) -> Result<()> {
    check_deadline(clock.now(), deadline)?;
    std::fs::remove_file(path).map_err(|cause| error(format!("descriptor unlink failed: {cause}")))
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecoveryOutcome {
    Recovered,
    Recovering,
    LiveOrUnreachable,
}
#[derive(Debug)]
pub(crate) struct RecoveryReport {
    pub(crate) member_id: i64,
    pub(crate) run_id: i64,
    pub(crate) outcome: RecoveryOutcome,
    pub(crate) status: RunStatus,
    pub(crate) cleanup_diagnostics: Vec<Value>,
}
#[derive(Debug)]
pub(crate) struct RecoveryCompletion {
    pub(crate) report: RecoveryReport,
    pub(crate) run: RunRecord,
}

pub(crate) fn validate_recovery_completion(
    expected: &RunRecord,
    completion: &RecoveryCompletion,
) -> Result<()> {
    let mut proven = expected.clone();
    proven.owner_epoch = completion.run.owner_epoch;
    proven.owner_kind = completion.run.owner_kind;
    proven.owner_pid = completion.run.owner_pid;
    proven.owner_start_identity = completion.run.owner_start_identity.clone();
    ensure(
        stable_run_identity(&proven) == stable_run_identity(&completion.run)
            && completion.report.member_id == expected.member_id
            && completion.report.run_id == expected.run_id
            && completion.report.status == completion.run.status
            && (completion.run.owner() == expected.owner()
                || (expected.owner_epoch.checked_add(1) == Some(completion.run.owner_epoch)
                    && completion.run.owner_kind == OwnerKind::Reconciler)),
        "recovery completion does not match the pinned deletion target",
    )
}

pub(crate) fn stable_run_identity(run: &RunRecord) -> Value {
    json!({"database":run.database_identity_json,"fleet_id":run.fleet_id,"member_id":run.member_id,
        "director_member_id":run.director_member_id,"backend":run.backend,"run_id":run.run_id,
        "nonce":run.launch_nonce,"epoch":run.owner_epoch,"owner_kind":run.owner_kind,
        "owner_pid":run.owner_pid,"owner_start":run.owner_start_identity,"runtime_path":run.runtime_path,
        "directory":run.runtime_dir_identity_json,"lock":run.run_lock_identity_json,
        "runner_pid":run.runner_pid,"runner_start":run.runner_start_identity,
        "child_pid":run.child_pid,"child_start":run.child_start_identity})
}
fn diagnostics(run: &RunRecord) -> Result<Vec<Value>> {
    match &run.cleanup_diagnostics_json {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => Ok(items.clone()),
        Some(_) => Err(error("runtime cleanup diagnostics must be an array")),
    }
}
fn completion(run: RunRecord, outcome: RecoveryOutcome) -> Result<RecoveryCompletion> {
    Ok(RecoveryCompletion {
        report: RecoveryReport {
            member_id: run.member_id,
            run_id: run.run_id,
            outcome,
            status: run.status,
            cleanup_diagnostics: diagnostics(&run)?,
        },
        run,
    })
}

struct RecoverySnapshot {
    run: RunRecord,
    pinned: Option<Placement>,
    deadlines: ShutdownDeadlines,
    until: Instant,
}

fn snapshot(
    conn: &mut Connection,
    member_id: i64,
    until: Instant,
    host: &impl RecoveryHost,
) -> Result<RecoverySnapshot> {
    let deadlines = ShutdownDeadlines::starting_now(&*host.clock()).clipped(until);
    check_deadline(host.clock().now(), until)?;
    ensure(member_id > 0, "positive recovery member ID required")?;
    with_database_deadline(conn, until, |conn| {
        let run = storage::member_runtime(conn, member_id)?
            .ok_or_else(|| crate::broker::members::missing_run(member_id))?
            .run;
        ensure_same_database(conn, &run.database_identity_json)?;
        Ok(RecoverySnapshot {
            run,
            pinned: crate::runtime::artifacts::placement_of(conn, member_id)?,
            deadlines,
            until,
        })
    })
}
fn check_snapshot(
    conn: &Connection,
    expected: &RunRecord,
    expected_placement: Option<&Placement>,
) -> Result<RunRecord> {
    let current = storage::member_runtime(conn, expected.member_id)?
        .ok_or_else(|| error("recorded runtime disappeared during recovery"))?
        .run;
    ensure_same_database(conn, &expected.database_identity_json)?;
    ensure(
        stable_run_identity(&current) == stable_run_identity(expected)
            && crate::runtime::artifacts::placement_of(conn, expected.member_id)?.as_ref()
                == expected_placement,
        "runtime ownership or placement changed during recovery",
    )?;
    Ok(current)
}
pub(super) fn advance_recovery_owner(
    tx: &Transaction<'_>,
    expected: &RunRecord,
    process: &ProcessIdentity,
) -> Result<RunRecord> {
    let current = storage::validate_owner(tx, &expected.owner())?;
    ensure_same_database(tx, &expected.database_identity_json)?;
    ensure(
        stable_run_identity(&current) == stable_run_identity(expected),
        "recovery ownership changed before CAS",
    )?;
    let epoch = current
        .owner_epoch
        .checked_add(1)
        .ok_or_else(|| error("owner epoch exhausted"))?;
    let changed = tx.execute("UPDATE member_runs SET owner_epoch=?1,owner_kind='reconciler',owner_pid=?2,owner_start_identity=?3,recovery_origin_status=COALESCE(recovery_origin_status,status),status='recovering' WHERE run_id=?4 AND owner_epoch=?5",
        params![epoch,process.pid,process.start_identity,current.run_id,current.owner_epoch])?;
    ensure(changed == 1, "recovery takeover lost CAS")?;
    if let Some(message_id) = crate::broker::retire_preview(tx, current.member_id, None)? {
        let mut entries = diagnostics(&current)?;
        entries.push(json!(format!(
            "message {message_id}: preview delivery uncertain after recovery takeover"
        )));
        tx.execute(
            "UPDATE member_runs SET cleanup_diagnostics_json=?1 WHERE run_id=?2",
            params![Value::Array(entries).to_string(), current.run_id],
        )?;
    }
    storage::get_run(tx, expected.run_id)
}

pub(crate) fn recover_member_under_pane_lock(
    conn: &mut Connection,
    settings: &Settings,
    expected_run: &RunRecord,
    expected_placement: &Placement,
    deadline: Instant,
    held: &PaneLock,
) -> Result<RecoveryCompletion> {
    recover_member_with_held_pane_lock(
        conn,
        settings,
        expected_run,
        expected_placement,
        deadline,
        held,
        &mut NativeRecoveryHost,
    )
}

pub(crate) fn recover_member_with_held_pane_lock(
    conn: &mut Connection,
    settings: &Settings,
    expected_run: &RunRecord,
    expected_placement: &Placement,
    until: Instant,
    held: &PaneLock,
    host: &mut impl RecoveryHost,
) -> Result<RecoveryCompletion> {
    let snapshot = snapshot(conn, expected_run.member_id, until, host)?;
    ensure(
        stable_run_identity(&snapshot.run) == stable_run_identity(expected_run)
            && snapshot.pinned.as_ref() == Some(expected_placement),
        "borrowed recovery starting identity mismatch",
    )?;
    held.validate_binding(&settings.database_url, expected_placement)?;
    check_deadline(host.clock().now(), until)?;
    #[cfg(test)]
    host.checkpoint(RecoveryBoundary::AfterSnapshot, &snapshot.run, until)?;
    recover_snapshot(conn, settings, snapshot, Some(held), host)
}

fn recover_snapshot(
    conn: &mut Connection,
    settings: &Settings,
    snapshot: RecoverySnapshot,
    pane_proof: Option<&PaneLock>,
    host: &mut impl RecoveryHost,
) -> Result<RecoveryCompletion> {
    let RecoverySnapshot {
        run,
        pinned,
        deadlines,
        until,
    } = snapshot;
    let check_pane = || -> Result<()> {
        if let Some(guard) = pane_proof {
            guard.validate_binding(
                &settings.database_url,
                pinned.as_ref().expect("held concrete placement"),
            )?;
        }
        Ok(())
    };
    check_pane()?;
    let run = with_database_deadline(conn, until, |conn| {
        check_snapshot(conn, &run, pinned.as_ref())
    })?;
    if run.is_settled() {
        return completion(run, RecoveryOutcome::Recovered);
    }
    if run.owner_kind == OwnerKind::Creator {
        return completion(run, RecoveryOutcome::LiveOrUnreachable);
    }
    let owned = with_database_deadline(conn, until, |conn| {
        RunLock::acquire_for_recovery(conn, &run.owner())
    })?;
    if matches!(owned, RecoveryLock::Held) {
        return completion(run, RecoveryOutcome::LiveOrUnreachable);
    }
    let process = run.owner_process();
    let owner = host.process_evidence(&process, until)?;
    let health = host.health(&run, until)?;
    let health_live = match &health {
        RecoveryHealth::Matching => true,
        RecoveryHealth::Unavailable(reason) => {
            ensure(
                !reason.is_empty(),
                "health uncertainty requires a diagnostic",
            )?;
            false
        }
    };
    if !matches!(owner, ProcessEvidence::Terminated) || health_live {
        return completion(run, RecoveryOutcome::LiveOrUnreachable);
    }
    check_deadline(host.clock().now(), until)?;
    #[cfg(test)]
    host.checkpoint(RecoveryBoundary::BeforeTakeover, &run, until)?;
    let process = host.current_process()?;
    let recheck = |conn: &Connection| {
        check_pane()?;
        check_snapshot(conn, &run, pinned.as_ref())
    };
    let lock = match owned {
        RecoveryLock::Acquired(lock) => Arc::new(lock),
        RecoveryLock::Held => unreachable!("a held lock defers recovery"),
        RecoveryLock::ArtifactLoss(loss) => {
            return reconcile_missing_runtime(conn, &process, loss, until, recheck, &*host.clock());
        }
    };
    let current = lock.transfer_to_reconciler_checked(
        conn,
        &run,
        process,
        until,
        |conn| recheck(conn).map(drop),
        &*host.clock(),
    )?;
    if current.is_settled() {
        return completion(current, RecoveryOutcome::Recovered);
    }
    with_database_deadline(conn, until, |conn| {
        storage::settle_lost_deferred(conn, &current.owner())
    })?;
    reconcile_retained_runtime(conn, current, pinned, lock, host, deadlines, until)
}

pub(super) struct NativeRecoveryHost;
impl RecoveryHost for NativeRecoveryHost {
    fn clock(&self) -> std::sync::Arc<dyn crate::time::Clock> {
        std::sync::Arc::new(crate::time::SystemClock)
    }
    fn current_process(&mut self) -> Result<ProcessIdentity> {
        ProcessIdentity::current()
    }
    fn process_evidence(
        &mut self,
        process: &ProcessIdentity,
        until: Instant,
    ) -> Result<ProcessEvidence> {
        check_deadline(self.clock().now(), until)?;
        match process.is_alive() {
            Ok(true) => Ok(ProcessEvidence::Alive),
            Ok(false) => Ok(ProcessEvidence::Terminated),
            Err(_) => Ok(ProcessEvidence::Unknown),
        }
    }
    fn health(&mut self, run: &RunRecord, until: Instant) -> Result<RecoveryHealth> {
        match crate::runtime::control::request(
            run,
            LifecycleRequest::health(run),
            until,
            &*self.clock(),
        ) {
            Ok(value) => match HealthSnapshot::decode(value, run) {
                Ok(_) => Ok(RecoveryHealth::Matching),
                Err(cause) => Ok(RecoveryHealth::Unavailable(cause.message().into_owned())),
            },
            Err(cause) => Ok(RecoveryHealth::Unavailable(cause.message().into_owned())),
        }
    }
    fn cleanup_owned(
        &mut self,
        run: &RunRecord,
        deadlines: ShutdownDeadlines,
    ) -> Result<ShutdownOutcome> {
        crate::runtime::process::recover_descendants(run, deadlines, &*self.clock())
    }
}

fn delivery_result_transition(
    run_id: i64,
    event_seq: i64,
    receipt: &storage::UnpublishedDeliveryResult,
    observed_at: String,
    evidence_json: Value,
) -> ObservedTransition {
    let &(input_id, stage, cause) = receipt;
    ObservedTransition {
        run_id,
        event_seq,
        episode_seq: None,
        kind: RuntimeEventKind::InputDeliveryResult,
        classification: None,
        observed_at,
        evidence_json,
        close_reason: None,
        cause_json: Some(storage::input_delivery_result_cause(input_id, stage, cause)),
    }
}

fn reconcile_missing_runtime(
    conn: &mut Connection,
    process: &ProcessIdentity,
    loss: RecoveryArtifactLoss,
    until: Instant,
    check: impl FnOnce(&Connection) -> Result<RunRecord>,
    clock: &dyn crate::time::Clock,
) -> Result<RecoveryCompletion> {
    with_database_deadline(conn, until, |conn| {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current = check(&tx)?;
        if current.is_settled() {
            check_deadline(clock.now(), until)?;
            tx.commit()?;
            return completion(current, RecoveryOutcome::Recovered);
        }
        if !matches!(recovery_paths(&tx, &current)?, Err(rechecked) if rechecked == loss) {
            return completion(current, RecoveryOutcome::LiveOrUnreachable);
        }
        let established = terminal_outcome(&tx, &current)?;
        let run = advance_recovery_owner(&tx, &current, process)?;
        let mut report = completion(run.clone(), RecoveryOutcome::Recovering)?.report;
        report
            .cleanup_diagnostics
            .push(json!("runtime_path_missing"));
        tx.execute(
            "UPDATE member_runs SET cleanup_diagnostics_json=?1 WHERE run_id=?2",
            params![
                serde_json::to_string(&report.cleanup_diagnostics).map_err(io_error)?,
                run.run_id
            ],
        )?;
        let target = match established {
            Some(status) => status,
            None => {
                let first = next_event_seq(&tx, &run)?;
                for transition in loss_transitions(&tx, &run, first, true, clock)? {
                    let (_, inserted) = storage::persist_transition_in_transaction(
                        &tx,
                        &run,
                        &transition,
                        PersistenceMode::Recovery,
                    )?;
                    ensure(inserted, "missing-path recovery requires fresh transitions")?;
                }
                RunStatus::Lost
            }
        };
        storage::settle_lost_deferred_in_transaction(&tx, &run)?;
        let unpublished = storage::unpublished_delivery_results(&tx, run.run_id)?;
        if !unpublished.is_empty() {
            let evidence = storage::run_evidence(&run, "runtime-recovery", 0)?;
            for (event_seq, receipt) in (next_event_seq(&tx, &run)?..).zip(unpublished) {
                let transition = delivery_result_transition(
                    run.run_id,
                    event_seq,
                    &receipt,
                    clock.wall_stamp(),
                    evidence.clone(),
                );
                storage::persist_transition_in_transaction(
                    &tx,
                    &run,
                    &transition,
                    PersistenceMode::Recovery,
                )?;
            }
        }
        tx.execute("UPDATE member_runs SET status=?1,cleanup_state='complete',ended_at=COALESCE(ended_at,?2) WHERE run_id=?3",
            params![target.as_str(),clock.wall_stamp(),run.run_id])?;
        let run = storage::get_run(&tx, run.run_id)?;
        check_deadline(clock.now(), until)?;
        tx.commit()?;
        report.outcome = RecoveryOutcome::Recovered;
        report.status = run.status;
        Ok(RecoveryCompletion { report, run })
    })
}

fn next_event_seq(conn: &Connection, run: &RunRecord) -> Result<i64> {
    Ok(storage::latest_event_seq(conn, run.run_id)?.unwrap_or(0) + 1)
}

fn reconcile_retained_runtime(
    conn: &mut Connection,
    run: RunRecord,
    pinned: Option<Placement>,
    lock: Arc<RunLock>,
    host: &mut impl RecoveryHost,
    deadlines: ShutdownDeadlines,
    until: Instant,
) -> Result<RecoveryCompletion> {
    let mut result = completion(run, RecoveryOutcome::Recovering)?;
    let attempt = perform(
        conn,
        &mut result,
        pinned.as_ref(),
        lock,
        host,
        deadlines,
        until,
    );
    match attempt {
        Ok(()) => Ok(result),
        Err(cause)
            if matches!(cause, CafleetError::DeadlineExceeded) || host.clock().now() >= until =>
        {
            result
                .report
                .cleanup_diagnostics
                .push(json!(cause.message()));
            Ok(result)
        }
        Err(cause) => Err(cause),
    }
}
fn refresh(conn: &mut Connection, result: &mut RecoveryCompletion, until: Instant) -> Result<()> {
    result.run = with_database_deadline(conn, until, |conn| {
        storage::get_run(conn, result.run.run_id)
    })?;
    result.report.status = result.run.status;
    Ok(())
}
fn persist(
    conn: &mut Connection,
    result: &mut RecoveryCompletion,
    transition: &ObservedTransition,
    host: &mut impl RecoveryHost,
    until: Instant,
) -> Result<()> {
    with_database_deadline(conn, until, |conn| {
        storage::persist_transition(
            conn,
            &result.run.owner(),
            transition,
            PersistenceMode::Recovery,
        )
    })?;
    refresh(conn, result, until)?;
    check_deadline(host.clock().now(), until)?;
    #[cfg(test)]
    host.checkpoint(RecoveryBoundary::AfterCommit, &result.run, until)?;
    Ok(())
}
fn loss_transitions(
    conn: &Connection,
    run: &RunRecord,
    first: i64,
    missing: bool,
    clock: &dyn crate::time::Clock,
) -> Result<Vec<ObservedTransition>> {
    let snapshot = storage::runtime_snapshot(conn, run.run_id)?;
    let mut next = first;
    let now = clock.wall_stamp();
    let mut transitions = Vec::new();
    if let Some(interaction_id) = snapshot.current_interaction_id {
        let interaction = storage::get_event(conn, conn.query_row(
            "SELECT event_id FROM member_runtime_events WHERE interaction_id=?1 ORDER BY event_seq LIMIT 1",
            [interaction_id], |row| row.get::<_, i64>(0))?)?.interaction
            .ok_or_else(|| error("pending recovery interaction missing"))?;
        transitions.push(ObservedTransition {
            run_id: run.run_id,
            event_seq: next,
            episode_seq: Some(interaction.episode_seq),
            kind: RuntimeEventKind::InteractionClosed,
            classification: Some(interaction.classification),
            observed_at: now.clone(),
            evidence_json: interaction.evidence_json,
            close_reason: Some(InteractionCloseReason::MonitorLost),
            cause_json: None,
        });
        next = next
            .checked_add(1)
            .ok_or_else(|| error("recovery sequence overflow"))?;
    }
    let evidence = storage::run_evidence(run, "runtime-recovery", 0)?;
    transitions.push(ObservedTransition {
        run_id: run.run_id,
        event_seq: next,
        episode_seq: None,
        kind: RuntimeEventKind::RunnerLost,
        classification: None,
        observed_at: now,
        evidence_json: evidence,
        close_reason: None,
        cause_json: Some(json!({"kind":if missing {
            RuntimeCauseKind::RuntimePathMissing
        } else {
            RuntimeCauseKind::MonitorLost
        }.as_str()})),
    });
    Ok(transitions)
}
fn publish_delivery_results(
    conn: &mut Connection,
    result: &mut RecoveryCompletion,
    host: &mut impl RecoveryHost,
    until: Instant,
) -> Result<()> {
    let (unpublished, first) = with_database_deadline(conn, until, |conn| {
        Ok((
            storage::unpublished_delivery_results(conn, result.run.run_id)?,
            next_event_seq(conn, &result.run)?,
        ))
    })?;
    let evidence = storage::run_evidence(&result.run, "runtime-recovery", 0)?;
    for (event_seq, receipt) in (first..).zip(&unpublished) {
        let transition = delivery_result_transition(
            result.run.run_id,
            event_seq,
            receipt,
            host.clock().wall_stamp(),
            evidence.clone(),
        );
        persist(conn, result, &transition, host, until)?;
    }
    Ok(())
}
fn terminal_outcome(conn: &Connection, run: &RunRecord) -> Result<Option<RunStatus>> {
    let terminal: Option<String> = conn.query_row(
        "SELECT kind FROM member_runtime_events WHERE run_id=?1 AND kind IN ('runner_exited','runner_lost') ORDER BY event_seq DESC LIMIT 1",
        [run.run_id], |row| row.get(0)).optional()?;
    match terminal.as_deref() {
        Some("runner_exited") => Ok(Some(RunStatus::Exited)),
        Some("runner_lost") => Ok(Some(RunStatus::Lost)),
        Some(_) => Err(error("unexpected terminal recovery event")),
        None => Ok(run
            .recovery_origin_status
            .filter(|status| status.terminal())
            .or_else(|| run.status.terminal().then_some(run.status))),
    }
}
fn perform(
    conn: &mut Connection,
    result: &mut RecoveryCompletion,
    pinned: Option<&Placement>,
    lock: Arc<RunLock>,
    host: &mut impl RecoveryHost,
    deadlines: ShutdownDeadlines,
    until: Instant,
) -> Result<()> {
    check_deadline(host.clock().now(), until)?;
    #[cfg(test)]
    host.checkpoint(RecoveryBoundary::AfterTakeover, &result.run, until)?;
    let mut descriptor = RecoveryDescriptor::pin(conn, &result.run, &lock, until, &*host.clock())?;
    let existing = with_database_deadline(conn, until, |conn| terminal_outcome(conn, &result.run))?;
    let target = match existing {
        Some(status) => status,
        None => {
            let transitions = with_database_deadline(conn, until, |conn| {
                loss_transitions(
                    conn,
                    &result.run,
                    next_event_seq(conn, &result.run)?,
                    false,
                    &*host.clock(),
                )
            })?;
            for transition in transitions {
                persist(conn, result, &transition, host, until)?;
            }
            RunStatus::Lost
        }
    };
    publish_delivery_results(conn, result, host, until)?;
    let cleanup = host.cleanup_owned(&result.run, deadlines)?;
    for diagnostic in &cleanup.diagnostics {
        result.report.cleanup_diagnostics.push(json!(diagnostic));
    }
    if cleanup.cleanup_state != CleanupState::Complete {
        result
            .report
            .cleanup_diagnostics
            .push(json!("owned recovery cleanup remains incomplete"));
        return Ok(());
    }
    check_deadline(host.clock().now(), until)?;
    #[cfg(test)]
    host.checkpoint(RecoveryBoundary::BeforeFinish, &result.run, until)?;
    with_database_deadline(conn, until, |conn| {
        check_snapshot(conn, &result.run, pinned)
    })?;
    let clock = host.clock();
    descriptor.remove(
        conn,
        &result.run,
        &lock,
        until,
        clock.as_ref(),
        |path, deadline| host.unlink_descriptor(path, deadline),
    )?;
    result.run = with_database_deadline(conn, until, |conn| {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        check_snapshot(&tx, &result.run, pinned)?;
        lock.validate(&tx, &result.run.owner())?;
        storage::validate_owner(&tx, &result.run.owner())?;
        tx.execute("UPDATE member_runs SET status=?1,cleanup_state='complete',ended_at=COALESCE(ended_at,?2),cleanup_diagnostics_json=?3 WHERE run_id=?4 AND owner_epoch=?5",
            params![target.as_str(),host.clock().wall_stamp(),serde_json::to_string(&result.report.cleanup_diagnostics).map_err(io_error)?,result.run.run_id,result.run.owner_epoch])?;
        let current = storage::get_run(&tx, result.run.run_id)?;
        check_deadline(host.clock().now(), until)?;
        tx.commit()?;
        Ok(current)
    })?;
    result.report.status = result.run.status;
    result.report.outcome = RecoveryOutcome::Recovered;
    Ok(())
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::db::test_support::TableSnapshot;
    use crate::runtime::test_support::Fixture;
    use crate::time::Clock;
    use std::path::Path;

    pub(crate) const NOW: &str = "2026-10-26T20:00:00.000000+00:00";

    pub(crate) struct Case {
        pub(crate) fixture: Fixture,
        pub(crate) artifacts: RunArtifacts,
        held: Option<RunLock>,
        pub(crate) settings: Settings,
        pub(super) placement: Placement,
    }

    impl Case {
        pub(crate) fn new() -> Self {
            let mut fixture = Fixture::new();
            let (artifacts, lock, _) = fixture.running_owner();
            Self::locked(fixture, artifacts, lock)
        }

        pub(super) fn creator() -> Self {
            let mut fixture = Fixture::new();
            let artifacts = fixture.artifacts();
            let lock = RunLock::acquire(&fixture.conn, &fixture.run.owner())
                .unwrap()
                .unwrap();
            Self::locked(fixture, artifacts, lock)
        }

        fn locked(fixture: Fixture, artifacts: RunArtifacts, lock: RunLock) -> Self {
            let settings = Settings::for_database(Path::new(fixture.conn.path().unwrap()));
            let placement =
                crate::runtime::artifacts::placement_of(&fixture.conn, fixture.run.member_id)
                    .unwrap()
                    .unwrap();
            Self {
                fixture,
                artifacts,
                held: Some(lock),
                settings,
                placement,
            }
        }

        pub(crate) fn release(&mut self) {
            drop(self.held.take().expect("case owns the run lock"));
            self.verify_release();
        }

        pub(super) fn verify_release(&self) {
            // A parallel fork can share the released flock until exec.
            RunLock::acquire_released(&self.fixture.conn, &self.fixture.run.owner())
                .unwrap()
                .expect("released owner lock");
        }

        pub(crate) fn refresh(&mut self) {
            self.fixture.run =
                storage::get_run(&self.fixture.conn, self.fixture.run.run_id).unwrap();
        }
    }

    pub(crate) fn bump_epoch(conn: &Connection, run_id: i64) {
        let changed = conn
            .execute(
                "UPDATE member_runs SET owner_epoch=owner_epoch+1 WHERE run_id=?1",
                [run_id],
            )
            .unwrap();
        assert_eq!(changed, 1);
    }

    pub(crate) fn events(case: &Case) -> Vec<RuntimeEventView> {
        let conn = &case.fixture.conn;
        conn.prepare(
            "SELECT event_id FROM member_runtime_events WHERE run_id=?1 ORDER BY event_seq",
        )
        .unwrap()
        .query_map([case.fixture.run.run_id], |row| row.get(0))
        .unwrap()
        .map(|id| storage::get_event(conn, id.unwrap()).unwrap())
        .collect()
    }

    pub(crate) fn rows(conn: &Connection) -> Vec<TableSnapshot> {
        crate::db::test_support::table_snapshot(conn, |_| true)
    }

    type Checkpoint = Box<dyn FnMut(RecoveryBoundary, &RunRecord)>;
    pub(crate) struct Host {
        pub(super) deadline: Instant,
        pub(super) clock: Arc<dyn Clock>,
        pub(super) process: fn() -> ProcessEvidence,
        pub(super) matching_health: bool,
        pub(super) cleanup: Option<ShutdownDeadlines>,
        pub(super) action: Checkpoint,
        pub(super) unlinks: usize,
        pub(super) fail_unlink: bool,
    }

    impl Host {
        pub(crate) fn new(deadline: Instant) -> Self {
            Self {
                deadline,
                clock: Arc::new(crate::time::SystemClock),
                process: || ProcessEvidence::Terminated,
                matching_health: false,
                cleanup: None,
                action: Box::new(|_, _| {}),
                unlinks: 0,
                fail_unlink: false,
            }
        }
    }

    impl RecoveryHost for Host {
        fn clock(&self) -> Arc<dyn Clock> {
            self.clock.clone()
        }
        fn current_process(&mut self) -> Result<ProcessIdentity> {
            ProcessIdentity::current()
        }
        fn process_evidence(
            &mut self,
            _: &ProcessIdentity,
            until: Instant,
        ) -> Result<ProcessEvidence> {
            assert_eq!(until, self.deadline);
            Ok((self.process)())
        }
        fn health(&mut self, _: &RunRecord, until: Instant) -> Result<RecoveryHealth> {
            assert_eq!(until, self.deadline);
            if self.matching_health {
                Ok(RecoveryHealth::Matching)
            } else {
                Ok(RecoveryHealth::Unavailable("offline".into()))
            }
        }
        fn cleanup_owned(
            &mut self,
            _: &RunRecord,
            deadlines: ShutdownDeadlines,
        ) -> Result<ShutdownOutcome> {
            self.cleanup = Some(deadlines);
            Ok(ShutdownOutcome::complete(None))
        }
        fn checkpoint(
            &mut self,
            boundary: RecoveryBoundary,
            run: &RunRecord,
            until: Instant,
        ) -> Result<()> {
            assert_eq!(until, self.deadline);
            (self.action)(boundary, run);
            Ok(())
        }
        fn unlink_descriptor(&mut self, path: &Path, until: Instant) -> Result<()> {
            self.unlinks += 1;
            if self.fail_unlink {
                return Err(error("injected unlink failure"));
            }
            unlink_descriptor_file(path, until, &*self.clock)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use crate::broker;
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::runtime::artifacts::test_support::mutate_descriptor_identity;
    use crate::runtime::test_support::{virtual_clock, zombie};
    use crate::time::Clock;
    use crate::time::test_support::TestClock;
    use ArchiveReason::DirectorInactive;
    use InputDisposition::NotSubmitted;
    use InteractionCloseReason::MonitorLost;
    use RecoveryOutcome::{LiveOrUnreachable, Recovered};
    use std::fs;
    use std::time::Duration;
    use storage::test_support::{assert_one_inbox_result, metadata, opening, persist_result};

    fn timed_host() -> (Host, Arc<TestClock>) {
        let clock = virtual_clock();
        let mut host = Host::new(clock.now() + Duration::from_millis(3300));
        host.clock = clock.clone();
        (host, clock)
    }

    fn new_host() -> Host {
        timed_host().0
    }

    impl Case {
        fn recover(&mut self, host: &mut Host) -> Result<RecoveryReport> {
            let held =
                PaneLock::acquire_released(&self.settings.database_url, &self.placement)?.unwrap();
            recover_member_with_held_pane_lock(
                &mut self.fixture.conn,
                &self.settings,
                &self.fixture.run,
                &self.placement,
                host.deadline,
                &held,
                host,
            )
            .map(|completion| completion.report)
        }

        fn remove_lock(&mut self) {
            self.release();
            fs::remove_file(&self.artifacts.paths.owner_lock).unwrap();
        }

        fn seed(&mut self, transition: ObservedTransition) -> RuntimeEventRecord {
            storage::persist_transition(
                &mut self.fixture.conn,
                &self.fixture.run.owner(),
                &transition,
                PersistenceMode::Live,
            )
            .unwrap()
            .0
        }

        fn open_interaction(&mut self) -> RuntimeEventRecord {
            self.seed(opening(self.fixture.run.run_id, 1, 1, metadata()))
        }

        fn recover_after_release(&mut self) -> Result<RecoveryReport> {
            let before = rows(&self.fixture.conn);
            let retry_by = Instant::now() + PaneLock::RELEASED_LOCK_GRACE;
            loop {
                match self.recover(&mut new_host()) {
                    Ok(report) if report.outcome == LiveOrUnreachable => {
                        assert_eq!(rows(&self.fixture.conn), before);
                        assert!(Instant::now() < retry_by, "recovery lock stayed held");
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    outcome => return outcome,
                }
            }
        }

        fn refuse_commit(&mut self) {
            use std::sync::atomic::{AtomicUsize, Ordering};

            let before = rows(&self.fixture.conn);
            let refused = Arc::new(AtomicUsize::new(0));
            let hook = refused.clone();
            self.fixture
                .conn
                .commit_hook(Some(move || {
                    hook.fetch_add(1, Ordering::SeqCst);
                    true
                }))
                .unwrap();
            let outcome = self.recover_after_release();
            self.fixture.conn.commit_hook(None::<fn() -> bool>).unwrap();
            outcome.unwrap_err();
            assert_eq!(refused.load(Ordering::SeqCst), 1);
            assert_eq!(rows(&self.fixture.conn), before);
        }
    }

    #[test]
    fn only_committed_exclusive_takeover_retires_the_reserved_head() {
        let mut case = Case::new();
        let run = case.fixture.run.clone();
        let conn = &mut case.fixture.conn;
        let send = |conn: &mut Connection, text| {
            broker::send_message(conn, run.director_member_id, run.member_id, text).unwrap()
        };
        let mut expected_head = send(conn, "first");
        let head = expected_head.message_id;
        let next = send(conn, "next");
        let tx = conn.transaction().unwrap();
        let reservation = broker::PreviewReservation {
            recipient: run.member_id,
            message_id: head,
            total: 2,
            written: 0,
        };
        reservation.reserve(&tx, NOW).unwrap();
        reservation
            .complete(&tx, NOW, "2026-10-26T20:00:02.000000+00:00")
            .unwrap();
        tx.commit().unwrap();

        let reader = Connection::open(conn.path().unwrap()).unwrap();
        let counters = || {
            reader
                .query_row(
                    "SELECT preview_total,preview_written,preview_reserved_at FROM messages WHERE message_id=?1",
                    [head],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, Option<String>>(2)?)),
                )
                .unwrap()
        };
        assert_eq!(counters(), (2, 1, Some(NOW.into())));
        let before = rows(conn);
        let mut host = new_host();
        let report = case.recover(&mut host).unwrap();
        assert_eq!(report.outcome, LiveOrUnreachable);
        assert_eq!(rows(&case.fixture.conn), before);
        case.release();
        case.refuse_commit();
        assert_eq!(rows(&reader), before);
        case.verify_release();
        let report = case.recover_after_release().unwrap();
        assert_eq!(report.outcome, Recovered);
        expected_head.status = broker::MessageStatus::Uncertain;
        expected_head.status_timestamp = NOW.into();
        assert_eq!(broker::get_message(&reader, head).unwrap(), expected_head);
        assert_eq!(counters(), (0, 0, None));
        assert_eq!(
            broker::oldest_queued_message(&reader, run.member_id).unwrap(),
            Some(next)
        );
    }

    const SECRET: &str = "private-recovery-argument";

    fn described_run() -> Case {
        let case = Case::new();
        let mut spec = case.fixture.spec();
        spec.argv.push(SECRET.into());
        spec.environment.push(("PRIVATE_ARG".into(), SECRET.into()));
        let descriptor = LaunchDescriptor::new(&case.fixture.run, spec).unwrap();
        case.artifacts.write_descriptor(&descriptor).unwrap();
        case
    }

    #[test]
    fn missing_lock_preserves_terminal_history_and_surviving_descriptor() {
        let mut case = described_run();
        let path = case.artifacts.paths.descriptor.clone();
        let bytes = fs::read(&path).unwrap();
        let run = &case.fixture.run;
        let exit = case.seed(ObservedTransition {
            kind: RuntimeEventKind::RunnerExited,
            classification: None,
            episode_seq: None,
            cause_json: Some(json!({"kind":"native_exit","exit_code":null,"exit_signal":15})),
            run_id: run.run_id,
            event_seq: 1,
            observed_at: NOW.into(),
            evidence_json: storage::run_evidence(run, "exit", 1).unwrap(),
            close_reason: None,
        });
        let id = exit.message_id.unwrap();
        case.refresh();
        assert_eq!(case.fixture.run.cleanup_state, CleanupState::Incomplete);
        let before = broker::get_message(&case.fixture.conn, id).unwrap();
        case.remove_lock();
        let mut host = new_host();
        let report = case.recover(&mut host).unwrap();
        case.refresh();
        assert_eq!(report.status, RunStatus::Exited);
        assert!(case.fixture.run.is_settled());
        assert_eq!(case.fixture.run.exit_code, None);
        assert_eq!(events(&case).len(), 1);
        assert_eq!(events(&case)[0].event, exit);
        assert_eq!(broker::get_message(&case.fixture.conn, id).unwrap(), before);
        assert!(host.cleanup.is_none());
        assert_eq!(fs::read(path).unwrap(), bytes);
        assert!(!case.artifacts.paths.owner_lock.exists());
    }

    fn deferred_receipt(case: &Case, key: &str, reason: Option<&str>) -> i64 {
        let conn = &case.fixture.conn;
        conn.execute(
            "INSERT INTO member_input_operations(run_id,operation_key,kind,payload_digest,state,
             disposition,delivery_reason,created_at,updated_at,deferred_at,defer_reason)
             VALUES(?1,?2,'prompt',?3,?4,?5,?6,?7,?7,?7,'interaction_open')",
            params![
                case.fixture.run.run_id,
                key,
                "d".repeat(64),
                if reason.is_some() { "settled" } else { "ready" },
                reason.map(|_| "not_submitted"),
                reason,
                NOW
            ],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    #[test]
    fn result_replay_preserves_first_outcomes_and_inbox_identity_across_takeover() {
        for path in ["retained", "missing"] {
            let mut case = Case::new();
            let queued = deferred_receipt(&case, "prompt:queued", None);
            let stopped = deferred_receipt(&case, "prompt:stopped", Some("runner_stopped"));
            let published = deferred_receipt(&case, "prompt:published", Some("runner_stopped"));
            let silent = deferred_receipt(&case, "prompt:silent", None);
            let attempted = deferred_receipt(&case, "prompt:attempted", None);
            let owner = case.fixture.run.owner();
            let conn = &mut case.fixture.conn;
            let settle = storage::test_support::settle_input;
            settle(
                conn,
                &owner,
                silent,
                InputState::Ready,
                NotSubmitted,
                "audit:cancelled",
            )
            .unwrap();
            storage::begin_deferred_attempt(conn, &owner, attempted).unwrap();
            storage::record_input_uncertain(conn, &owner, attempted, StopCause::ShortWrite)
                .unwrap();
            let reconciled = settle(
                conn,
                &owner,
                attempted,
                InputState::Uncertain,
                NotSubmitted,
                "audit:short-write",
            )
            .unwrap();
            persist_result(
                conn,
                &case.fixture.run,
                1,
                storage::input_delivery_result_cause(published, "zero_bytes", None),
            );
            let original = events(&case).pop().unwrap().event;
            let message_id = original.message_id.unwrap();
            let original_message = broker::get_message(&case.fixture.conn, message_id).unwrap();
            if path == "missing" {
                case.remove_lock();
                case.refuse_commit();
            } else {
                case.release();
            }
            let reader = case.fixture.reopen();
            let run_id = case.fixture.run.run_id;
            let before = rows(&reader);
            let faults = [
                "NEW.kind='runner_lost'",
                "NEW.kind='input_delivery_result' AND NEW.event_seq=3",
                "NEW.kind='input_delivery_result' AND NEW.event_seq=4",
            ];
            for (prefix, fault) in faults.iter().enumerate() {
                case.fixture
                    .conn
                    .execute_batch(&format!(
                        "CREATE TEMP TRIGGER recovery_prefix BEFORE INSERT ON member_runtime_events
                     WHEN {fault} BEGIN SELECT RAISE(ABORT,'recovery prefix probe'); END"
                    ))
                    .unwrap();
                let error = case.recover_after_release().unwrap_err();
                assert!(
                    error.message().contains("recovery prefix probe"),
                    "{path}: {error}"
                );
                case.fixture
                    .conn
                    .execute_batch("DROP TRIGGER recovery_prefix")
                    .unwrap();
                if path == "missing" {
                    assert_eq!(rows(&reader), before, "{prefix}");
                    continue;
                }
                let run = storage::get_run(&reader, run_id).unwrap();
                assert_eq!(run.owner_kind, OwnerKind::Reconciler, "{prefix}");
                assert_ne!(run.cleanup_state, CleanupState::Complete, "{prefix}");
                let history: Vec<String> = reader
                    .prepare(
                        "SELECT kind FROM member_runtime_events WHERE run_id=?1 ORDER BY event_seq",
                    )
                    .unwrap()
                    .query_map([run_id], |row| row.get(0))
                    .unwrap()
                    .collect::<rusqlite::Result<_>>()
                    .unwrap();
                assert_eq!(
                    history,
                    [
                        "input_delivery_result",
                        "runner_lost",
                        "input_delivery_result"
                    ][..=prefix]
                );
                let receipt = storage::get_input(&reader, queued).unwrap();
                if prefix == 2 {
                    assert_eq!(receipt.state, InputState::Settled);
                    assert_eq!(receipt.disposition, Some(NotSubmitted));
                    assert_eq!(receipt.delivery_reason.as_deref(), Some("runner_lost"));
                    assert_one_inbox_result(&reader, &run, queued);
                } else {
                    assert_eq!(receipt.state, InputState::Ready, "{prefix}");
                }
                case.refresh();
            }
            for _ in 0..2 {
                let report = case.recover(&mut new_host()).expect(path);
                assert_eq!(report.status, RunStatus::Lost, "{path}");
                case.refresh();
                let conn = &case.fixture.conn;
                let row = storage::get_input(conn, queued).unwrap();
                assert_eq!(row.state, InputState::Settled, "{path}");
                assert_eq!(row.disposition, Some(NotSubmitted), "{path}");
                assert_eq!(
                    row.delivery_reason.as_deref(),
                    Some("runner_lost"),
                    "{path}"
                );
                let prior = storage::get_input(conn, stopped).unwrap();
                assert_eq!(
                    prior.delivery_reason.as_deref(),
                    Some("runner_stopped"),
                    "{path}"
                );
                for id in [queued, stopped, published, attempted] {
                    assert_one_inbox_result(conn, &case.fixture.run, id);
                }
                let replayed: Vec<_> = events(&case)
                    .into_iter()
                    .map(|view| view.event)
                    .filter(|event| event.kind == RuntimeEventKind::InputDeliveryResult)
                    .collect();
                assert_eq!(replayed.len(), 4, "{path}");
                assert_eq!(replayed[0], original, "{path}");
                assert_eq!(
                    replayed
                        .iter()
                        .map(|event| event.payload_json["input_id"].as_i64().unwrap())
                        .collect::<Vec<_>>(),
                    [published, queued, stopped, attempted],
                    "{path}"
                );
                assert_eq!(
                    broker::get_message(conn, message_id).unwrap(),
                    original_message,
                    "{path}"
                );
                let result = replayed
                    .iter()
                    .find(|event| event.payload_json["input_id"] == attempted)
                    .expect(path);
                assert_eq!(result.payload_json["stage"], "unknown", "{path}");
                assert_eq!(
                    result.payload_json["cause"],
                    json!({"kind":"short_write"}),
                    "{path}"
                );
                assert_eq!(
                    result.payload_json["delivery"],
                    json!({"status":"uncertain","method":"profile","reason":null}),
                    "{path}"
                );
                assert_eq!(
                    storage::get_input(conn, attempted).unwrap(),
                    reconciled,
                    "{path}"
                );
            }
        }
    }

    #[test]
    fn held_lock_defers_but_verified_replacement_permits_database_only_recovery() {
        let mut case = described_run();
        let before = rows(&case.fixture.conn);
        let mut host = new_host();
        assert_eq!(case.recover(&mut host).unwrap().outcome, LiveOrUnreachable);
        assert_eq!(rows(&case.fixture.conn), before);
        assert!(host.cleanup.is_none());

        case.release();
        let lock = case.artifacts.paths.owner_lock.clone();
        let original = lock.with_extension("saved");
        fs::rename(&lock, &original).unwrap();
        let mut replacement = super::super::artifacts::open_private(&lock, true).unwrap();
        use std::io::Write;
        replacement.write_all(b"replacement lock bytes").unwrap();
        let descriptor = case.artifacts.paths.descriptor.clone();
        let bytes = fs::read(&descriptor).unwrap();

        let report = case.recover(&mut host).unwrap();
        assert_eq!(report.outcome, Recovered);
        assert_eq!(report.status, RunStatus::Lost);
        assert!(host.cleanup.is_none());
        assert_eq!(fs::read(&descriptor).unwrap(), bytes);
        assert_eq!(fs::read(&lock).unwrap(), b"replacement lock bytes");
        case.refresh();
        assert!(case.fixture.run.is_settled());
        let before = rows(&case.fixture.conn);
        assert_eq!(case.recover(&mut new_host()).unwrap().outcome, Recovered);
        assert_eq!(rows(&case.fixture.conn), before);
    }

    #[test]
    fn unsafe_owner_lock_leaves_recovery_pending_until_repaired() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        for defect in ["inaccessible file", "symlink"] {
            let mut case = Case::new();
            case.open_interaction();
            case.release();
            let lock = case.artifacts.paths.owner_lock.clone();
            let original = lock.with_extension("saved");
            if defect == "symlink" {
                fs::rename(&lock, &original).unwrap();
                symlink(&original, &lock).unwrap();
            } else {
                fs::set_permissions(&lock, fs::Permissions::from_mode(0o000)).unwrap();
            }
            let before = rows(&case.fixture.conn);
            let mut host = new_host();
            let result = case.recover(&mut host);
            if defect == "symlink" {
                fs::remove_file(&lock).unwrap();
                fs::rename(&original, &lock).unwrap();
            } else {
                fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
            }
            assert!(result.is_err(), "{defect}: {result:?}");
            assert_eq!(rows(&case.fixture.conn), before, "{defect}");
            assert!(host.cleanup.is_none(), "{defect}");

            let mut host = new_host();
            let report = case.recover(&mut host).unwrap();
            assert_eq!(report.outcome, Recovered, "{defect}");
            assert!(host.cleanup.is_some(), "{defect}");
            case.refresh();
            assert!(case.fixture.run.is_settled(), "{defect}");
            let before = rows(&case.fixture.conn);
            assert_eq!(
                case.recover(&mut new_host()).unwrap().outcome,
                Recovered,
                "{defect}"
            );
            assert_eq!(rows(&case.fixture.conn), before, "{defect}");
        }
    }

    #[test]
    fn lock_acquisition_database_failure_leaves_the_original_owner_and_events() {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut case = Case::new();
        case.open_interaction();
        case.release();
        let before = rows(&case.fixture.conn);
        let mut host = new_host();
        let snapshot = snapshot(
            &mut case.fixture.conn,
            case.fixture.run.member_id,
            host.deadline,
            &host,
        )
        .unwrap();
        let reads = std::sync::Arc::new(AtomicUsize::new(0));
        let acquired = reads.clone();
        case.fixture
            .conn
            .authorizer(Some(move |context: AuthContext<'_>| match context.action {
                AuthAction::Read {
                    table_name: "runtime_database_identity",
                    column_name: "instance_id",
                } if acquired.fetch_add(1, Ordering::Relaxed) == 1 => Authorization::Deny,
                _ => Authorization::Allow,
            }))
            .unwrap();
        let result = recover_snapshot(
            &mut case.fixture.conn,
            &case.settings,
            snapshot,
            None,
            &mut host,
        );
        case.fixture
            .conn
            .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
            .unwrap();
        assert!(reads.load(Ordering::Relaxed) >= 2);
        assert!(result.is_err(), "{result:?}");
        assert_eq!(rows(&case.fixture.conn), before);
        assert!(host.cleanup.is_none());
        assert_eq!(case.recover(&mut new_host()).unwrap().outcome, Recovered);
    }

    #[test]
    fn lock_evidence_is_rechecked_before_database_only_takeover() {
        let mut case = Case::new();
        let lock = case.artifacts.paths.owner_lock.clone();
        let saved = lock.with_extension("saved");
        case.release();
        fs::rename(&lock, &saved).unwrap();
        let before = rows(&case.fixture.conn);

        let mut host = new_host();
        host.action = Box::new(move |boundary, _| {
            if matches!(boundary, RecoveryBoundary::BeforeTakeover) {
                fs::rename(&saved, &lock).unwrap();
            }
        });
        let result = case.recover(&mut host);
        assert!(
            !matches!(&result, Ok(report) if report.outcome != LiveOrUnreachable),
            "{result:?}"
        );
        assert_eq!(rows(&case.fixture.conn), before);
        assert!(host.cleanup.is_none());

        let mut host = new_host();
        let report = case.recover(&mut host).unwrap();
        assert_eq!(report.outcome, Recovered);
        assert!(host.cleanup.is_some());
        case.refresh();
        assert_eq!(
            events(&case)
                .iter()
                .filter(|entry| entry.event.kind == RuntimeEventKind::RunnerLost)
                .count(),
            1
        );
    }

    #[test]
    fn missing_lock_archives_interaction_closure_before_loss() {
        let mut case = Case::new();
        let opening = case.open_interaction();
        let run = case.fixture.run.clone();
        let sql = "UPDATE members SET status='deregistered' WHERE member_id=?1";
        case.fixture
            .conn
            .execute(sql, [run.director_member_id])
            .unwrap();
        case.remove_lock();
        let report = case.recover(&mut new_host()).unwrap();
        assert_eq!(report.outcome, Recovered);
        case.refresh();
        assert_eq!(case.fixture.run.owner_epoch, run.owner_epoch + 1);
        let diagnostics = report.cleanup_diagnostics;
        assert!(diagnostics.contains(&json!("runtime_path_missing")));
        assert_eq!(case.fixture.run.owner_kind, OwnerKind::Reconciler);
        let history = events(&case);
        assert_eq!(history.len(), 3);
        assert_eq!(history[0].event, opening);
        assert_eq!(history[1].event.kind, RuntimeEventKind::InteractionClosed);
        let closed = history[1].interaction.as_ref().unwrap();
        assert_eq!(closed.close_reason, Some(MonitorLost));
        assert_eq!(history[2].event.kind, RuntimeEventKind::RunnerLost);
        assert_eq!(
            history[2].event.payload_json["cause"]["kind"],
            "runtime_path_missing"
        );
        for item in &history[1..] {
            assert_eq!(item.event.notification_state, NotificationState::Archived);
            assert_eq!(item.event.archive_reason, Some(DirectorInactive));
            assert_eq!(item.event.message_id, None);
        }
    }

    #[test]
    fn runner_recovery_missing_path_expiry_after_takeover_rolls_back_the_transaction() {
        let mut case = Case::new();
        case.open_interaction();
        case.remove_lock();
        let before = rows(&case.fixture.conn);
        let (mut host, clock) = timed_host();
        let deadline = host.deadline;
        case.fixture
            .conn
            .update_hook(Some(move |_, _: &str, table: &str, _| {
                if table == "member_runs" && clock.now() < deadline {
                    clock.advance(deadline.duration_since(clock.now()));
                }
            }))
            .unwrap();
        let result = case.recover(&mut host);
        assert!(matches!(result, Err(CafleetError::DeadlineExceeded)));
        assert_eq!(host.clock.now(), deadline);
        assert_eq!(rows(&case.fixture.conn), before);
    }

    #[test]
    fn recovery_refuses_changed_descriptor_evidence_before_unlink() {
        for fault in ["nonce", "owner", "inode", "content", "appearance", "expiry"] {
            let mut case = described_run();
            let path = case.artifacts.paths.descriptor.clone();
            let spare = path.with_extension("spare");
            if fault == "nonce" {
                mutate_descriptor_identity(&path, |id| id.launch_nonce = "b".repeat(64));
            }
            let mut expected = fs::read(&path).unwrap();
            if fault == "appearance" {
                fs::rename(&path, &spare).unwrap();
            }
            if fault == "content" {
                expected.push(b' ');
            }
            case.release();
            let (mut host, clock) = timed_host();
            let deadline = host.deadline;
            let writer = Connection::open(case.fixture.conn.path().unwrap()).unwrap();
            let replacement = expected.clone();
            let target = path.clone();
            host.action = Box::new(move |boundary, run| {
                if matches!(boundary, RecoveryBoundary::BeforeFinish) {
                    match fault {
                        "owner" => bump_epoch(&writer, run.run_id),
                        "inode" => {
                            fs::copy(&target, &spare).unwrap();
                            fs::rename(&spare, &target).unwrap();
                        }
                        "content" => fs::write(&target, &replacement).unwrap(),
                        "appearance" => fs::rename(&spare, &target).unwrap(),
                        "expiry" => clock.advance(deadline.duration_since(clock.now())),
                        _ => unreachable!(),
                    }
                }
            });
            let diagnostic = match case.recover(&mut host) {
                Err(cause) => cause.message().into_owned(),
                Ok(report) => {
                    assert_eq!(fault, "expiry");
                    assert_eq!(report.outcome, RecoveryOutcome::Recovering);
                    json!(report.cleanup_diagnostics).to_string()
                }
            };
            assert_eq!(host.unlinks, 0, "{fault}");
            assert_eq!(host.cleanup.is_none(), fault == "nonce", "{fault}");
            assert!(!diagnostic.contains(SECRET), "{fault}");
            assert!(!diagnostic.contains("PRIVATE_ARG"), "{fault}");
            assert!(fs::read(path).unwrap() == expected, "{fault}");
            case.refresh();
            let state = case.fixture.run.cleanup_state;
            assert_eq!(state, CleanupState::Incomplete, "{fault}");
        }
    }

    #[test]
    fn unlink_retry_keeps_entry_deadlines_first_origin_and_one_loss() {
        let mut case = described_run();
        let path = case.artifacts.paths.descriptor.clone();
        let bytes = fs::read(&path).unwrap();
        case.release();
        let (mut host, clock) = timed_host();
        let start = clock.now();
        host.action = Box::new(move |boundary, _| {
            if matches!(boundary, RecoveryBoundary::AfterSnapshot) {
                clock.advance(Duration::from_millis(150));
            }
        });
        host.fail_unlink = true;
        assert_eq!(
            case.recover(&mut host).unwrap_err().message(),
            "injected unlink failure"
        );
        let cleanup = host.cleanup.unwrap();
        assert_eq!(cleanup.child_deadline(), start + Duration::from_secs(2));
        assert_eq!(cleanup.display_deadline(), start + Duration::from_secs(3));
        assert_eq!(cleanup.storage_deadline(), host.deadline);
        assert_eq!(host.unlinks, 1);
        assert!(fs::read(&path).unwrap() == bytes);
        case.refresh();
        assert_eq!(case.fixture.run.cleanup_state, CleanupState::Incomplete);
        let epoch = case.fixture.run.owner_epoch;
        let lost = events(&case)[0].event.clone();
        assert_eq!(lost.kind, RuntimeEventKind::RunnerLost);
        let report = case.recover_after_release().unwrap();
        case.refresh();
        assert_eq!(report.outcome, Recovered);
        assert_eq!(case.fixture.run.owner_epoch, epoch + 1);
        assert_eq!(
            case.fixture.run.recovery_origin_status,
            Some(RunStatus::Running)
        );
        assert!(!path.exists());
        assert_eq!(events(&case).len(), 1);
        assert_eq!(events(&case)[0].event, lost);
    }

    #[test]
    fn borrowed_lock_requires_matching_nonce_and_placement() {
        let mut case = Case::new();
        case.release();
        let before = rows(&case.fixture.conn);
        case.fixture.run.launch_nonce = "b".repeat(64);
        case.recover(&mut new_host()).unwrap_err();
        case.refresh();
        case.placement.mux_pane_id = Some("%999".into());
        case.recover(&mut new_host()).unwrap_err();
        assert_eq!(rows(&case.fixture.conn), before);
    }

    #[test]
    fn takeover_rechecks_completion_epoch_and_fleet_on_both_paths() {
        for path in ["missing", "retained"] {
            for change in ["completed", "foreign epoch", "foreign fleet", "placement"] {
                let mut case = Case::new();
                if path == "missing" {
                    case.remove_lock();
                } else {
                    case.release();
                }
                let conn = &mut case.fixture.conn;
                let other = create_fleet_fixture(conn, "other").0;
                let writer = Connection::open(conn.path().unwrap()).unwrap();
                let (tx, rx) = std::sync::mpsc::channel();
                let mut host = new_host();
                host.action = Box::new(move |boundary, run| {
                    if matches!(boundary, RecoveryBoundary::BeforeTakeover) {
                        let moved = "UPDATE members SET fleet_id=?1 WHERE member_id=?2";
                        let placed = "UPDATE member_placements SET mux_session='changed'
                                      WHERE member_id=?1";
                        let complete = "UPDATE member_runs SET status='exited',exit_code=7,
                            cleanup_state='complete',ended_at=?1,owner_epoch=owner_epoch+?2";
                        let count = match change {
                            "completed" => writer.execute(complete, (NOW, 0)),
                            "foreign epoch" => writer.execute(complete, (NOW, 1)),
                            "foreign fleet" => writer.execute(moved, (other, run.member_id)),
                            "placement" => writer.execute(placed, [run.member_id]),
                            _ => unreachable!(),
                        };
                        assert_eq!(count.unwrap(), 1, "{path}: {change}");
                        tx.send(rows(&writer)).unwrap();
                    }
                });
                let result = case.recover(&mut host);
                if change == "completed" {
                    let report = result.expect(path);
                    assert_eq!(report.outcome, Recovered, "{path}");
                    assert_eq!(report.status, RunStatus::Exited, "{path}");
                } else {
                    assert!(result.is_err(), "{path}: {change}");
                }
                let before = rx.try_recv().unwrap();
                assert_eq!(rows(&case.fixture.conn), before, "{path}: {change}");
                assert!(host.cleanup.is_none(), "{path}: {change}");
            }
        }
    }

    #[test]
    fn creator_pid_uncertainty_and_health_independently_veto_takeover() {
        for witness in ["creator", "alive", "unknown", "health"] {
            let mut host = new_host();
            let mut case = if witness == "creator" {
                let mut case = Case::creator();
                case.release();
                case
            } else {
                let mut case = Case::new();
                case.open_interaction();
                case.remove_lock();
                match witness {
                    "alive" => host.process = || ProcessEvidence::Alive,
                    "unknown" => host.process = || ProcessEvidence::Unknown,
                    "health" => host.matching_health = true,
                    _ => unreachable!(),
                }
                case
            };
            let before = rows(&case.fixture.conn);
            let report = case.recover(&mut host).expect(witness);
            assert_eq!(report.outcome, LiveOrUnreachable, "{witness}");
            assert_eq!(rows(&case.fixture.conn), before, "{witness}");
        }
    }

    fn evidence(process: &ProcessIdentity) -> ProcessEvidence {
        NativeRecoveryHost
            .process_evidence(process, Instant::now() + Duration::from_secs(5))
            .unwrap()
    }

    #[test]
    fn owner_process_evidence_follows_the_recorded_identity() {
        let observed = evidence(&ProcessIdentity::current().unwrap());
        assert!(
            matches!(observed, ProcessEvidence::Alive),
            "a running owner with its recorded identity is alive: {observed:?}"
        );
        for reaped in [false, true] {
            let (mut child, identity) = zombie();
            if reaped {
                child.wait().unwrap();
            }
            let observed = evidence(&identity);
            if !reaped {
                child.wait().unwrap();
            }
            assert!(
                matches!(observed, ProcessEvidence::Terminated),
                "reaped={reaped}: {observed:?}"
            );
        }
    }
}
