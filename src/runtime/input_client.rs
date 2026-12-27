use crate::broker::MemberStatus;
use crate::broker::Placement;
use crate::broker::runtime as storage;
use crate::broker::runtime::*;
use crate::config::Settings;
use crate::db::bounded_by_inherited;
use crate::db::with_database_budget;
use crate::pane_lock::PaneLock;
use crate::runtime::*;
use crate::time::Deadline;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use std::time::Instant;

pub(crate) struct PreparedSubmission<'a> {
    pub(crate) request: &'a SubmitInput,
    expiration: InputExpiration,
    deadline: Instant,
}
impl<'a> PreparedSubmission<'a> {
    pub(crate) fn new(
        request: &'a SubmitInput,
        deadline: Instant,
        clock: &dyn crate::time::Clock,
    ) -> Result<Self> {
        Ok(Self {
            request,
            expiration: InputExpiration::capture(deadline, clock)?,
            deadline,
        })
    }
}

#[derive(Debug)]
pub(crate) struct InputFailure {
    pub(crate) source: CafleetError,
    pub(crate) context: InputContext,
}
impl From<InputFailure> for CafleetError {
    fn from(failure: InputFailure) -> Self {
        let context = failure.context;
        let mut fields = Vec::new();
        for (name, value) in [
            ("run_id", context.run_id),
            ("interaction_id", context.interaction_id),
            ("input_id", context.input_id),
        ] {
            if let Some(value) = value {
                fields.push(format!("{name}={value}"));
            }
        }
        if let Some(key) = context.operation_key {
            fields.push(format!(
                "operation_key={}",
                serde_json::to_string(&key).expect("a string serializes")
            ));
        }
        if fields.is_empty() {
            failure.source
        } else {
            Self::WithDiagnostics {
                cause: Box::new(failure.source),
                diagnostics: vec![fields.join(" ")],
            }
        }
    }
}
#[derive(Debug, Default)]
pub(crate) struct InputContext {
    pub(crate) run_id: Option<i64>,
    pub(crate) interaction_id: Option<i64>,
    pub(crate) input_id: Option<i64>,
    pub(crate) operation_key: Option<String>,
}
impl InputContext {
    pub(crate) fn failure(self, source: CafleetError) -> InputFailure {
        InputFailure {
            source,
            context: self,
        }
    }
}
pub(crate) trait InputCommandHost {
    fn clock(&self) -> std::sync::Arc<dyn crate::time::Clock>;
    fn lock(
        &mut self,
        settings: &Settings,
        placement: &Placement,
        deadline: Deadline,
    ) -> Result<Option<PaneLock>>;
    fn health(&mut self, run: &RunRecord, deadline: Instant) -> Result<HealthSnapshot>;
    fn exchange(
        &mut self,
        run: &RunRecord,
        request: &InputControlRequest,
        deadline: Instant,
    ) -> Result<InputControlReply>;
}

pub(crate) struct NativeInputHost;
impl InputCommandHost for NativeInputHost {
    fn clock(&self) -> std::sync::Arc<dyn crate::time::Clock> {
        std::sync::Arc::new(crate::time::SystemClock)
    }

    fn lock(
        &mut self,
        settings: &Settings,
        placement: &Placement,
        deadline: Deadline,
    ) -> Result<Option<PaneLock>> {
        PaneLock::acquire_within(&settings.database_url, placement, deadline)
    }

    fn health(&mut self, run: &RunRecord, deadline: Instant) -> Result<HealthSnapshot> {
        probe_health(run, deadline, &*self.clock())
    }

    fn exchange(
        &mut self,
        run: &RunRecord,
        request: &InputControlRequest,
        deadline: Instant,
    ) -> Result<InputControlReply> {
        let paths = RuntimePaths::for_run(&run.database_identity_json, run.run_id)?;
        let mut client = crate::runtime::control::ControlClient::connect(
            &paths.control_socket,
            deadline,
            &*self.clock(),
        )?;
        client.exchange_input(request, deadline, &*self.clock())
    }
}

fn control_request(
    run: &RunRecord,
    expiration: &InputExpiration,
    operation: InputControlOperation,
) -> InputControlRequest {
    InputControlRequest {
        identity: ControlIdentity::from_run(run),
        expires_at_mono_ns: expiration.monotonic_ns(),
        operation,
    }
}

fn submission_context(run_id: i64, request: &SubmitInput) -> InputContext {
    InputContext {
        run_id: Some(run_id),
        operation_key: Some(request.operation_key.clone()),
        ..InputContext::default()
    }
}

fn validate_submission_request(run_id: i64, request: &SubmitInput) -> Result<()> {
    validate_operation_key(&request.operation_key)?;
    usage(
        run_id > 0 && crate::pane_lock::valid_input(&request.literal),
        "ordinary submission requires a positive run and one nonblank line without control characters",
    )
}

pub(crate) fn find_submission(
    conn: &mut Connection,
    identity: &PermissionReceiptIdentity,
    request: &SubmitInput,
    deadline: Deadline,
    clock: &dyn crate::time::Clock,
) -> std::result::Result<Option<InputOperation>, InputFailure> {
    let mut context = submission_context(identity.run_id, request);
    let result = (|| {
        validate_submission_request(identity.run_id, request)?;
        with_database_budget(conn, deadline, |conn| {
            let tx = conn.transaction()?;
            let run = selected_run(&tx, identity.run_id)?;
            ensure(
                run.database_identity_json == identity.database_identity_json,
                "submission database identity mismatch",
            )?;
            let retained = storage::find_input(&tx, identity.run_id, &request.operation_key)?;
            if let Some(input) = &retained {
                context.input_id = Some(input.input_id);
                let digest = storage::input_payload_digest(identity.run_id, request);
                ensure(
                    input.kind == request.input_kind && input.payload_digest == digest,
                    "conflicting input operation key reuse",
                )?;
            }
            deadline.remaining_at(clock.now())?;
            tx.commit()?;
            Ok(retained)
        })
    })();
    result.map_err(|source| context.failure(source))
}

/// The outcome a durable input already determines; a `Ready` input needs live revalidation.
pub(super) fn durable_outcome(
    input: &InputOperation,
) -> Option<(SubmissionStatus, SubmissionStage, Option<String>)> {
    match (input.state, input.disposition) {
        (InputState::Ready, _) if input.deferred_at.is_some() => Some((
            SubmissionStatus::Queued,
            SubmissionStage::ZeroBytes,
            input.defer_reason.clone(),
        )),
        (InputState::Ready, _) => None,
        (InputState::Accepted, _) | (InputState::Settled, Some(InputDisposition::Submitted)) => {
            Some((SubmissionStatus::Accepted, SubmissionStage::Submitted, None))
        }
        (InputState::InProgress | InputState::Uncertain, _) => Some((
            SubmissionStatus::Uncertain,
            SubmissionStage::Unknown,
            uncertain_reason(input),
        )),
        (InputState::Settled, _) => Some((
            SubmissionStatus::Rejected,
            SubmissionStage::ZeroBytes,
            Some("input operation key is consumed".into()),
        )),
    }
}

fn uncertain_reason(input: &InputOperation) -> Option<String> {
    input.stop_cause.map(|cause| cause.as_str().to_owned())
}

fn historical_submission(input: &InputOperation) -> Option<SubmissionResult> {
    let (status, stage, reason) = durable_outcome(input)?;
    Some(SubmissionResult {
        status,
        input_id: Some(input.input_id),
        stage,
        output_seq: None,
        reason,
        delivery: Some(input.delivery()),
    })
}

fn submission_deadline(
    conn: &Connection,
    deadline: Deadline,
    clock: &dyn crate::time::Clock,
) -> Result<Deadline> {
    let deadline = Deadline::until(bounded_by_inherited(conn, deadline.instant()));
    deadline.remaining_at(clock.now())?;
    Ok(deadline)
}

fn same_association(
    view: &storage::RuntimeEventView,
    original: &storage::RuntimeEventView,
) -> bool {
    let interaction = |view: &storage::RuntimeEventView| {
        view.interaction
            .as_ref()
            .map(|i| (i.interaction_id, i.run_id, i.episode_seq, i.classification))
    };
    view.event == original.event && interaction(view) == interaction(original)
}

fn permission_placement(conn: &Connection, run: &RunRecord) -> Result<Placement> {
    crate::broker::get_member(conn, run.member_id, run.fleet_id)?
        .map(|member| member.placement)
        .ok_or_else(|| error("permission member placement unavailable"))
}

/// `messages` are the identity, contradiction, missing-durable and unmatched errors, in that order.
fn validate_reply_against_durable(
    reply: &SubmissionResult,
    durable: Option<&InputOperation>,
    messages: [&str; 4],
) -> Result<()> {
    crate::runtime::control::validate_submission(reply)?;
    let [identity, contradiction, missing, unmatched] = messages;
    match (reply.input_id, durable) {
        (Some(id), Some(input)) => {
            ensure(id == input.input_id, identity)?;
            if reply.status == SubmissionStatus::Queued {
                return ensure(
                    reply.stage == SubmissionStage::ZeroBytes
                        && input.deferred_at.is_some()
                        && input.defer_reason.is_some()
                        && reply.reason == input.defer_reason
                        && reply.delivery.as_ref().is_some_and(|delivery| {
                            delivery.status == storage::DeliveryStatus::Queued
                                && delivery.method.is_none()
                                && delivery.reason == input.defer_reason
                        }),
                    contradiction,
                );
            }
            let consistent = match reply.status {
                SubmissionStatus::Accepted => {
                    reply.stage == SubmissionStage::Submitted
                        && matches!(
                            (input.state, input.disposition),
                            (InputState::Accepted, _)
                                | (InputState::Settled, Some(InputDisposition::Submitted))
                        )
                }
                SubmissionStatus::Queued => {
                    unreachable!("queued replies use the admission snapshot")
                }
                SubmissionStatus::Uncertain => {
                    matches!(input.state, InputState::InProgress | InputState::Uncertain)
                        && reply.reason == uncertain_reason(input)
                }
                SubmissionStatus::Held | SubmissionStatus::Rejected => {
                    reply.stage == SubmissionStage::ZeroBytes
                        && (input.state == InputState::Ready
                            || input.state == InputState::Settled
                                && input.disposition != Some(InputDisposition::Submitted))
                }
            };
            ensure(
                consistent && reply.delivery.as_ref() == Some(&input.delivery()),
                contradiction,
            )
        }
        (None, None) => ensure(
            matches!(
                reply.status,
                SubmissionStatus::Held | SubmissionStatus::Rejected
            ) && reply.stage == SubmissionStage::ZeroBytes,
            missing,
        ),
        _ => Err(error(unmatched)),
    }
}

pub(crate) fn validate_submission_target(
    conn: &Connection,
    settings: &Settings,
    expected: &RunRecord,
    placement: &Placement,
) -> Result<()> {
    validate_configured_database(
        conn,
        settings,
        "file-backed input database required",
        "submission connection and configured database differ",
    )?;
    let current = revalidate_run_snapshot(
        conn,
        expected,
        placement,
        SnapshotPolicy::Live,
        SnapshotMessages {
            run_changed: "submission run identity changed",
            placement_changed: "submission member placement changed",
        },
    )?;
    validate_run_paths(conn, &current)?;
    Ok(())
}

enum SubmissionPreparation<'a> {
    History(SubmissionResult),
    Locked {
        attempt: PreparedSubmission<'a>,
        held: PaneLock,
        deadline: Deadline,
    },
}

pub(crate) fn submit_wrapped_input(
    conn: &mut Connection,
    settings: &Settings,
    expected_run: &RunRecord,
    expected_placement: &Placement,
    request: &SubmitInput,
    deadline: Deadline,
) -> std::result::Result<SubmissionResult, InputFailure> {
    submit_wrapped_input_with_host(
        conn,
        settings,
        expected_run,
        expected_placement,
        request,
        deadline,
        &mut NativeInputHost,
    )
}

fn submit_wrapped_input_with_host(
    conn: &mut Connection,
    settings: &Settings,
    expected_run: &RunRecord,
    expected_placement: &Placement,
    request: &SubmitInput,
    deadline: Deadline,
    host: &mut impl InputCommandHost,
) -> std::result::Result<SubmissionResult, InputFailure> {
    match prepare_submission_with_host(
        conn,
        settings,
        expected_run,
        expected_placement,
        request,
        deadline,
        host,
    )? {
        SubmissionPreparation::History(result) => Ok(result),
        SubmissionPreparation::Locked {
            attempt,
            held,
            deadline,
        } => submit_wrapped_input_under_pane_lock_with_host(
            conn,
            settings,
            expected_run,
            expected_placement,
            &held,
            &attempt,
            deadline,
            host,
        ),
    }
}

fn prepare_submission_with_host<'a>(
    conn: &mut Connection,
    settings: &Settings,
    expected_run: &RunRecord,
    expected_placement: &Placement,
    request: &'a SubmitInput,
    deadline: Deadline,
    host: &mut impl InputCommandHost,
) -> std::result::Result<SubmissionPreparation<'a>, InputFailure> {
    let clock = host.clock();
    let identity = PermissionReceiptIdentity::for_run(expected_run);
    let retained = find_submission(conn, &identity, request, deadline, clock.as_ref())?;
    if let Some(result) = retained.as_ref().and_then(historical_submission) {
        return Ok(SubmissionPreparation::History(result));
    }
    let mut context = submission_context(expected_run.run_id, request);
    context.input_id = retained.as_ref().map(|input| input.input_id);
    (|| {
        let deadline = submission_deadline(conn, deadline, clock.as_ref())?;
        with_database_budget(conn, deadline, |conn| {
            validate_submission_target(conn, settings, expected_run, expected_placement)
        })?;
        let attempt = PreparedSubmission::new(request, deadline.instant(), clock.as_ref())?;
        let held = host
            .lock(settings, expected_placement, deadline)?
            .ok_or_else(|| error("pane input remained busy before submission"))?;
        deadline.remaining_at(clock.now())?;
        Ok(SubmissionPreparation::Locked {
            attempt,
            held,
            deadline,
        })
    })()
    .map_err(|source| context.failure(source))
}

#[expect(
    clippy::too_many_arguments,
    reason = "the approved borrowed submission entry adds its host to the same fixed arguments"
)]
pub(crate) fn submit_wrapped_input_under_pane_lock_with_host(
    conn: &mut Connection,
    settings: &Settings,
    expected_run: &RunRecord,
    expected_placement: &Placement,
    held: &PaneLock,
    attempt: &PreparedSubmission<'_>,
    deadline: Deadline,
    host: &mut impl InputCommandHost,
) -> std::result::Result<SubmissionResult, InputFailure> {
    let clock = host.clock();
    let deadline = submission_deadline(
        conn,
        Deadline::until(deadline.instant().min(attempt.deadline)),
        clock.as_ref(),
    )
    .map_err(|source| submission_context(expected_run.run_id, attempt.request).failure(source))?;
    let identity = PermissionReceiptIdentity::for_run(expected_run);
    let retained = find_submission(conn, &identity, attempt.request, deadline, clock.as_ref())?;
    if let Some(result) = retained.as_ref().and_then(historical_submission) {
        return Ok(result);
    }
    let mut context = submission_context(expected_run.run_id, attempt.request);
    context.input_id = retained.as_ref().map(|input| input.input_id);
    let result = (|| {
        deadline.remaining_at(clock.now())?;
        held.validate_binding(&settings.database_url, expected_placement)?;
        with_database_budget(conn, deadline, |conn| {
            validate_submission_target(conn, settings, expected_run, expected_placement)
        })?;
        host.health(expected_run, deadline.instant())?;
        deadline.remaining_at(clock.now())?;
        with_database_budget(conn, deadline, |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            held.validate_binding(&settings.database_url, expected_placement)?;
            validate_submission_target(&tx, settings, expected_run, expected_placement)?;
            let changed = tx.execute(
                "UPDATE member_runs SET last_health_at=?1 WHERE run_id=?2 AND owner_epoch=?3",
                rusqlite::params![
                    clock.wall_stamp(),
                    expected_run.run_id,
                    expected_run.owner_epoch
                ],
            )?;
            ensure(changed == 1, "submission health ownership changed")?;
            deadline.remaining_at(clock.now())?;
            tx.commit().map_err(crate::error::CafleetError::from)
        })?;
        let payload = SubmitPayload {
            operation_key: attempt.request.operation_key.clone(),
            literal: attempt.request.literal.clone(),
        };
        let operation = match attempt.request.input_kind {
            InputKind::Prompt => InputControlOperation::SubmitPrompt(payload),
            InputKind::Exec => InputControlOperation::SubmitExec(payload),
        };
        let request = control_request(expected_run, &attempt.expiration, operation);
        held.validate_binding(&settings.database_url, expected_placement)?;
        deadline.remaining_at(clock.now())?;
        held.release()?;
        let reply = {
            let _span = crate::time::DeferTermination::begin()?;
            host.exchange(expected_run, &request, deadline.instant())?
        };
        let InputControlReply::Submission(reply) = reply else {
            return Err(error("ordinary submission requires a submission reply"));
        };
        let recorded = find_submission(conn, &identity, attempt.request, deadline, clock.as_ref())?;
        context.input_id = recorded.as_ref().map(|input| input.input_id);
        let runner_owned = matches!(
            reply.status,
            SubmissionStatus::Accepted | SubmissionStatus::Queued
        );
        let bookkeeping = Deadline::until(
            deadline
                .instant()
                .max(clock.now() + std::time::Duration::from_secs(1)),
        );
        let reacquired = held.reacquire_within(bookkeeping)?;
        if !reacquired && !runner_owned {
            let suffix = crate::cli::database_option(settings.explicit_database_url());
            return Err(error(match context.input_id {
                Some(input_id) => format!(
                    "pane input lock remained busy after the runner reported {}; inspect the result with cafleet input show {input_id} --json{suffix}",
                    reply.status.as_str()
                ),
                None => format!(
                    "pane input lock remained busy after the runner reported {}",
                    reply.status.as_str()
                ),
            }));
        }
        let validate = |conn: &mut Connection| {
            held.validate_binding(&settings.database_url, expected_placement)?;
            validate_submission_target(conn, settings, expected_run, expected_placement)
        };
        if runner_owned {
            crate::db::complete_database_budget(conn, deadline, validate)?;
        } else {
            with_database_budget(conn, deadline, validate)?;
        }
        validate_reply_against_durable(
            &reply,
            recorded.as_ref(),
            [
                "submission reply input identity mismatch",
                "submission reply contradicts durable state",
                "submission outcome requires a durable input identity",
                "submission reply has no matching durable input",
            ],
        )?;
        if !runner_owned {
            deadline.remaining_at(clock.now())?;
        }
        Ok(reply)
    })();
    result.map_err(|source| context.failure(source))
}
fn validate_receipt_target(
    conn: &Connection,
    settings: &Settings,
    expected: &RunRecord,
    placement: &Placement,
) -> Result<()> {
    validate_receipt_database(conn, settings)?;
    let current = revalidate_run_snapshot(
        conn,
        expected,
        placement,
        SnapshotPolicy::HistoricalReceipt,
        SnapshotMessages {
            run_changed: "receipt run identity changed",
            placement_changed: "receipt member placement changed",
        },
    )?;
    validate_run_paths(conn, &current).map(|_| ())
}

pub(super) fn validate_receipt_database(conn: &Connection, settings: &Settings) -> Result<()> {
    validate_configured_database(
        conn,
        settings,
        "file-backed receipt database required",
        "receipt connection and configured database differ",
    )
}

fn validate_configured_database(
    conn: &Connection,
    settings: &Settings,
    memory_message: &str,
    mismatch_message: &str,
) -> Result<()> {
    let selected_path = conn.path().ok_or_else(|| error(memory_message))?;
    ensure(
        std::fs::canonicalize(selected_path).map_err(io_error)?
            == std::fs::canonicalize(crate::db::database_path(&settings.database_url)?)
                .map_err(io_error)?,
        mismatch_message,
    )
}

pub(crate) fn reconcile_input(
    conn: &mut Connection,
    settings: &Settings,
    input_id: i64,
    disposition: InputDisposition,
    evidence_ref: &str,
    deadline: Deadline,
) -> std::result::Result<InputOperation, InputFailure> {
    reconcile_receipt_with_host(
        conn,
        settings,
        input_id,
        disposition,
        evidence_ref,
        deadline,
        &mut NativeInputHost,
    )
}

fn reconcile_receipt_with_host(
    conn: &mut Connection,
    settings: &Settings,
    input_id: i64,
    disposition: InputDisposition,
    evidence_ref: &str,
    deadline: Deadline,
    host: &mut impl InputCommandHost,
) -> std::result::Result<InputOperation, InputFailure> {
    let clock = host.clock();
    let mut context = InputContext {
        input_id: (input_id > 0).then_some(input_id),
        ..InputContext::default()
    };
    let result = (|| {
        let deadline = submission_deadline(conn, deadline, clock.as_ref())?;
        usage(input_id > 0, "positive reconciliation input ID required")?;
        usage(
            !evidence_ref.trim().is_empty(),
            "nonempty reconciliation evidence required",
        )?;
        let (original, run, placement) = with_database_budget(conn, deadline, |conn| {
            let tx = conn.transaction()?;
            validate_receipt_database(&tx, settings)?;
            let input = storage::get_input(&tx, input_id)?;
            context.run_id = Some(input.run_id);
            context.operation_key = Some(input.operation_key.clone());
            let recorded_run = storage::get_run(&tx, input.run_id)?;
            let run = storage::validate_owner(&tx, &recorded_run.owner())?;
            let placement = if input.state == InputState::Settled {
                ensure(
                    input.disposition == Some(disposition),
                    "settled input disposition changed",
                )?;
                None
            } else {
                crate::runtime::input_client::receipt_placement(&tx, &run)?
            };
            deadline.remaining_at(clock.now())?;
            tx.commit()?;
            Ok((input, run, placement))
        })?;
        if original.state == InputState::Settled {
            return Ok(original);
        }
        validate_evidence_reference(evidence_ref)?;
        let placement = placement.ok_or_else(|| {
            error("receipt reconciliation requires the member's live runner; the input stays uncertain")
        })?;
        let expiration = InputExpiration::capture(deadline.instant(), clock.as_ref())?;
        let held = host
            .lock(settings, &placement, deadline)?
            .ok_or_else(|| error("receipt pane input remained busy"))?;
        let read_target = |conn: &mut Connection| {
            with_database_budget(conn, deadline, |conn| {
                let tx = conn.transaction()?;
                held.validate_binding(&settings.database_url, &placement)?;
                validate_receipt_target(&tx, settings, &run, &placement)?;
                let input = storage::get_input(&tx, input_id)?;
                ensure(
                    input.same_identity(&original),
                    "receipt immutable input identity changed",
                )?;
                deadline.remaining_at(clock.now())?;
                tx.commit()?;
                Ok(input)
            })
        };
        let require_original_state = |conn: &mut Connection| {
            ensure(
                read_target(conn)?.state == original.state,
                "settlement CAS failed",
            )
        };
        require_original_state(conn)?;
        host.health(&run, deadline.instant())?;
        deadline.remaining_at(clock.now())?;
        require_original_state(conn)?;
        let request =
            |action| control_request(&run, &expiration, InputControlOperation::Receipt(action));
        let query = request(ReceiptAction::Query {
            operation_key: original.operation_key.clone(),
        });
        let reply = host.exchange(&run, &query, deadline.instant())?;
        ensure(
            matches!(reply, InputControlReply::Receipt(ReceiptReply::Present { input_id: actual, .. })
                if actual == input_id),
            "receipt query has no matching durable input identity",
        )?;
        deadline.remaining_at(clock.now())?;
        require_original_state(conn)?;
        let reconcile = request(ReceiptAction::Reconcile {
            input_id,
            expected: original.state,
            disposition,
            evidence_ref: evidence_ref.into(),
        });
        host.exchange(&run, &reconcile, deadline.instant())?;
        let settled = read_target(conn)?;
        ensure(
            settled.state == InputState::Settled
                && settled.disposition == Some(disposition)
                && settled.evidence_ref.as_deref() == Some(evidence_ref),
            "receipt settlement acknowledgment has no matching durable settlement",
        )?;
        deadline.remaining_at(clock.now())?;
        let retirement = request(ReceiptAction::Retire { input_id });
        host.exchange(&run, &retirement, deadline.instant())?;
        deadline.remaining_at(clock.now())?;
        let recorded = read_target(conn)?;
        ensure(recorded == settled, "receipt changed after retirement")?;
        Ok(recorded)
    })();
    result.map_err(|source| context.failure(source))
}

fn usage(ok: bool, description: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(CafleetError::Usage(description.into()))
    }
}
pub(crate) fn validate_evidence_reference(value: &str) -> Result<()> {
    usage(
        !value.trim().is_empty()
            && value.len() <= 2048
            && !value.chars().any(|ch| ch <= '\u{1f}' || ch == '\u{7f}'),
        "a nonblank evidence reference of 1-2048 UTF-8 bytes without control characters is required",
    )
}
pub(crate) fn validate_request_token(value: &str) -> Result<()> {
    usage(
        value.len() == 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "a lowercase 64-hex request token is required",
    )
}
pub(crate) fn validate_operation_key(value: &str) -> Result<()> {
    usage(
        !value.trim().is_empty(),
        "a nonblank operation key is required",
    )
}
fn validate_respond(input: &PermissionRespondInput) -> Result<()> {
    usage(
        [
            input.interaction_id,
            input.event_id,
            input.director_member_id,
            input.expected_run_id,
            input.expected_owner_epoch,
        ]
        .iter()
        .all(|id| *id > 0),
        "positive permission request IDs and owner epoch are required",
    )?;
    validate_request_token(&input.request_token)
}
fn selected_run(conn: &Connection, run_id: i64) -> Result<RunRecord> {
    let identity = storage::database_identity(conn)?;
    let run = storage::get_run(conn, run_id)?;
    if identity != run.database_identity_json {
        return Err(CafleetError::InvalidStoredValue {
            field: "member_runs.database_identity_json".into(),
            value: "selected database identity mismatch".into(),
        });
    }
    Ok(run)
}
fn response_association(
    conn: &Connection,
    run: &RunRecord,
    input: &PermissionRespondInput,
) -> Result<RuntimeEventView> {
    let view = storage::get_event(conn, input.event_id)?;
    ensure(
        view.event.event_id == input.event_id
            && view.event.run_id == run.run_id
            && view.event.interaction_id == Some(input.interaction_id)
            && view.event.kind == RuntimeEventKind::InteractionOpened
            && view.event.notification_state == NotificationState::Inbox
            && input.director_member_id == run.director_member_id
            && view.interaction.as_ref().is_some_and(|value| {
                matches!(
                    value.classification,
                    InteractionClass::PermissionRequest | InteractionClass::Question
                )
            }),
        "permission run/event/interaction/Director association mismatch",
    )?;
    Ok(view)
}

fn response_context(input: &PermissionRespondInput) -> InputContext {
    InputContext {
        run_id: Some(input.expected_run_id),
        interaction_id: Some(input.interaction_id),
        input_id: None,
        operation_key: None,
    }
}

fn prepare_response(
    conn: &mut Connection,
    input: &PermissionRespondInput,
    deadline: Deadline,
    clock: &dyn crate::time::Clock,
) -> Result<(RunRecord, RuntimeEventView)> {
    with_database_budget(conn, deadline, |conn| {
        let tx = conn.transaction()?;
        let run = selected_run(&tx, input.expected_run_id)?;
        let original = response_association(&tx, &run, input)?;
        ensure(
            input.expected_owner_epoch == run.owner_epoch,
            "permission owner epoch changed",
        )?;
        crate::runtime::input::validate_inspection_association(
            &tx,
            &run,
            &PermissionInspectRequest {
                interaction_id: input.interaction_id,
                event_id: input.event_id,
            },
            &original,
        )?;
        deadline.remaining_at(clock.now())?;
        tx.commit()?;
        Ok((run, original))
    })
}

fn exchange_permission(
    conn: &mut Connection,
    settings: &Settings,
    host: &mut impl InputCommandHost,
    (run, placement, original): (&RunRecord, &Placement, &RuntimeEventView),
    operation: InputControlOperation,
    deadline: Deadline,
    clock: &dyn crate::time::Clock,
) -> Result<(PaneLock, InputControlReply)> {
    let expiration = InputExpiration::capture(deadline.instant(), clock)?;
    let held = host
        .lock(settings, placement, deadline)?
        .ok_or_else(|| error("permission pane input lock is busy"))?;
    let (input, changed) = match &operation {
        InputControlOperation::PermissionInspect(input) => {
            (*input, "permission inspection association changed")
        }
        InputControlOperation::PermissionRespond(input) => (
            input.inspection(),
            "permission response association changed",
        ),
        _ => unreachable!("permission exchange requires a permission operation"),
    };
    let validate_open = |conn: &mut Connection| -> Result<()> {
        deadline.remaining_at(clock.now())?;
        held.validate_binding(&settings.database_url, placement)?;
        with_database_budget(conn, deadline, |conn| {
            let tx = conn.transaction()?;
            validate_submission_target(&tx, settings, run, placement)?;
            let view = crate::runtime::input::inspection_association(&tx, run, &input)?;
            ensure(same_association(&view, original), changed)?;
            deadline.remaining_at(clock.now())?;
            tx.commit().map_err(crate::error::CafleetError::from)
        })
    };
    validate_open(conn)?;
    host.health(run, deadline.instant())?;
    validate_open(conn)?;
    let request = control_request(run, &expiration, operation);
    let reply = host.exchange(run, &request, deadline.instant())?;
    if matches!(
        request.operation,
        InputControlOperation::PermissionInspect(_)
    ) {
        validate_open(conn)?;
    }
    Ok((held, reply))
}

fn validate_response_identity(
    reply: &PermissionResponseResult,
    run: &RunRecord,
    input: &PermissionRespondInput,
) -> Result<()> {
    ensure(
        reply.member_id == run.member_id
            && reply.run_id == input.expected_run_id
            && reply.owner_epoch == input.expected_owner_epoch
            && reply.interaction_id == input.interaction_id
            && reply.event_id == input.event_id
            && reply.key == input.key
            && reply.submission.input_id.is_none(),
        "permission response reply identity mismatch",
    )
}

pub(crate) fn respond_permission_with_host(
    conn: &mut Connection,
    settings: &Settings,
    input: &PermissionRespondInput,
    deadline: Deadline,
    host: &mut impl InputCommandHost,
) -> std::result::Result<PermissionResponseResult, InputFailure> {
    let clock = host.clock();
    let context = response_context(input);
    let result = (|| {
        validate_respond(input)?;
        let deadline = submission_deadline(conn, deadline, clock.as_ref())?;
        let (run, original) = prepare_response(conn, input, deadline, clock.as_ref())?;
        let placement =
            with_database_budget(conn, deadline, |conn| permission_placement(conn, &run))?;
        let (held, reply) = exchange_permission(
            conn,
            settings,
            host,
            (&run, &placement, &original),
            InputControlOperation::PermissionRespond(PermissionRespondRequest {
                interaction_id: input.interaction_id,
                event_id: input.event_id,
                request_token: input.request_token.clone(),
                key: input.key.clone(),
            }),
            deadline,
            clock.as_ref(),
        )?;
        let InputControlReply::PermissionResponse(reply) = reply else {
            return Err(error("permission response requires its typed reply"));
        };
        validate_response_identity(&reply, &run, input)?;
        with_database_budget(conn, deadline, |conn| {
            let tx = conn.transaction()?;
            held.validate_binding(&settings.database_url, &placement)?;
            validate_submission_target(&tx, settings, &run, &placement)?;
            response_association(&tx, &run, input)?;
            deadline.remaining_at(clock.now())?;
            tx.commit().map_err(crate::error::CafleetError::from)
        })?;
        deadline.remaining_at(clock.now())?;
        Ok(reply)
    })();
    result.map_err(|source| context.failure(source))
}
pub(crate) fn inspect_permission(
    conn: &mut Connection,
    settings: &Settings,
    input: &PermissionInspectInput,
    deadline: Deadline,
) -> std::result::Result<(PermissionInspection, Vec<MissingEvidence>), InputFailure> {
    inspect_permission_with_host(conn, settings, input, deadline, &mut NativeInputHost)
}

fn inspect_permission_with_host(
    conn: &mut Connection,
    settings: &Settings,
    input: &PermissionInspectInput,
    deadline: Deadline,
    host: &mut impl InputCommandHost,
) -> std::result::Result<(PermissionInspection, Vec<MissingEvidence>), InputFailure> {
    let clock = host.clock();
    let mut context = InputContext {
        interaction_id: Some(input.interaction_id),
        ..InputContext::default()
    };
    let result = (|| {
        usage(
            [
                input.interaction_id,
                input.event_id,
                input.director_member_id,
            ]
            .iter()
            .all(|id| *id > 0),
            "positive permission request IDs are required",
        )?;
        let deadline = submission_deadline(conn, deadline, clock.as_ref())?;
        let request = PermissionInspectRequest {
            interaction_id: input.interaction_id,
            event_id: input.event_id,
        };
        let (run, placement, original) = with_database_budget(conn, deadline, |conn| {
            let tx = conn.transaction()?;
            tx.query_row(
                "SELECT 1 FROM member_interactions WHERE interaction_id=?1",
                [input.interaction_id],
                |_| Ok(()),
            )
            .optional()?
            .ok_or_else(|| {
                CafleetError::App(format!("Interaction {} not found", input.interaction_id))
            })?;
            let view = storage::get_event(&tx, input.event_id)?;
            let run = selected_run(&tx, view.event.run_id)?;
            context.run_id = Some(run.run_id);
            ensure(
                input.director_member_id == run.director_member_id,
                "permission inspection identity mismatch",
            )?;
            let placement = permission_placement(&tx, &run)?;
            validate_submission_target(&tx, settings, &run, &placement)?;
            crate::runtime::input::validate_inspection_association(&tx, &run, &request, &view)?;
            deadline.remaining_at(clock.now())?;
            tx.commit()?;
            Ok((run, placement, view))
        })?;
        let (_held, reply) = exchange_permission(
            conn,
            settings,
            host,
            (&run, &placement, &original),
            InputControlOperation::PermissionInspect(request),
            deadline,
            clock.as_ref(),
        )?;
        let InputControlReply::Inspection(reply) = reply else {
            return Err(error("permission inspection requires its typed reply"));
        };
        let interaction = original
            .interaction
            .as_ref()
            .expect("validated permission interaction");
        ensure(
            reply.message_id == original.event.message_id.expect("validated inbox message")
                && reply.episode_seq == interaction.episode_seq
                && reply.backend == run.backend
                && reply.native_version == run.native_version,
            "permission inspection reply identity mismatch",
        )?;
        ensure(
            reply.evidence["backend"].as_str() == Some(run.backend.as_str())
                && reply.evidence["native_version"].as_str() == run.native_version.as_deref()
                && reply.evidence["screen_seq"].as_u64() == Some(reply.output_seq),
            "permission inspection evidence identity mismatch",
        )?;
        storage::validate_evidence(&reply.evidence)?;
        match reply.answer_capability {
            Coverage::Tested => ensure(
                reply.request_token.is_some()
                    && match interaction.classification {
                        InteractionClass::Question => {
                            reply.supported_decisions.is_empty()
                                && !reply.supported_choices.is_empty()
                        }
                        _ => {
                            !reply.supported_decisions.is_empty()
                                && reply.supported_choices.is_empty()
                        }
                    }
                    && reply.classification == Some(interaction.classification)
                    && reply.visibility == Visibility::Visible
                    && reply.capability_reason.is_none(),
                "permission inspection capability fields disagree",
            )?,
            Coverage::Unknown => ensure(
                reply.request_token.is_none()
                    && reply.supported_decisions.is_empty()
                    && reply.supported_choices.is_empty()
                    && reply
                        .capability_reason
                        .as_ref()
                        .is_some_and(|text| !text.trim().is_empty()),
                "permission inspection unavailable fields disagree",
            )?,
        }
        if let Some(rule) = &reply.answer_rule_id {
            ensure(
                !rule.trim().is_empty() && rule.len() <= 256,
                "permission inspection answer rule is invalid",
            )?;
        }
        deadline.remaining_at(clock.now())?;
        let missing_evidence = if interaction.classification == InteractionClass::Question {
            Vec::new()
        } else {
            vec![
                MissingEvidence::Operation,
                MissingEvidence::Arguments,
                MissingEvidence::Cwd,
                MissingEvidence::Environment,
                MissingEvidence::Targets,
                MissingEvidence::Effects,
                MissingEvidence::ChoiceScope,
            ]
        };
        Ok((*reply, missing_evidence))
    })();
    result.map_err(|source| context.failure(source))
}

pub(super) enum SnapshotPolicy {
    Live,
    HistoricalReceipt,
}

pub(super) struct SnapshotMessages {
    pub(super) run_changed: &'static str,
    pub(super) placement_changed: &'static str,
}

pub(super) fn revalidate_run_snapshot(
    conn: &Connection,
    expected: &RunRecord,
    placement: &Placement,
    policy: SnapshotPolicy,
    messages: SnapshotMessages,
) -> Result<RunRecord> {
    let current = storage::validate_owner(conn, &expected.owner())?;
    match policy {
        SnapshotPolicy::Live => {
            ensure(
                stable_run_identity(&current) == stable_run_identity(expected)
                    && current.status == RunStatus::Running
                    && current.owner_kind == OwnerKind::Runner
                    && current.native_version == expected.native_version,
                messages.run_changed,
            )?;
            ensure(
                crate::broker::active_member_fleet(conn, expected.member_id)?
                    == Some(expected.fleet_id),
                "input member is inactive",
            )?;
            let member = crate::broker::get_member(conn, expected.member_id, expected.fleet_id)?
                .ok_or_else(|| error("input member is absent"))?;
            ensure(
                member.kind == crate::broker::MemberKind::Member && member.placement == *placement,
                messages.placement_changed,
            )?;
        }
        SnapshotPolicy::HistoricalReceipt => {
            ensure(
                stable_run_identity(&current) == stable_run_identity(expected),
                messages.run_changed,
            )?;
            ensure(
                receipt_placement(conn, &current)?.as_ref() == Some(placement),
                messages.placement_changed,
            )?;
        }
    }
    Ok(current)
}

pub(super) fn receipt_placement(conn: &Connection, run: &RunRecord) -> Result<Option<Placement>> {
    let (status, deleted): (MemberStatus, Option<String>) = conn
        .query_row(
            "SELECT m.status,f.deleted_at FROM members m JOIN fleets f ON f.fleet_id=m.fleet_id WHERE m.member_id=?1 AND m.fleet_id=?2",
            params![run.member_id, run.fleet_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
    let placement = crate::runtime::artifacts::placement_of(conn, run.member_id)?;
    ensure(
        placement.is_some() || status != MemberStatus::Active || deleted.is_some(),
        "active receipt member requires its recorded placement",
    )?;
    Ok(placement)
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::broker::runtime::test_support::{NOW, metadata, opening};
    use crate::runtime::input_client::*;
    use crate::runtime::test_support::Fixture;
    use std::sync::Arc;

    pub(crate) struct Case {
        pub(crate) fixture: Fixture,
        pub(crate) settings: Settings,
        _artifacts: RunArtifacts,
        _lock: RunLock,
    }

    impl Case {
        pub(crate) fn new() -> Self {
            Self::with_opening(InteractionClass::PermissionRequest)
        }

        pub(super) fn with_opening(classification: InteractionClass) -> Self {
            let mut fixture = Fixture::new();
            let (artifacts, lock, owner) = fixture.running_owner();
            assert_eq!(fixture.conn.execute(
                "UPDATE member_runs SET native_version='0.163.0',started_at=?1 WHERE run_id=?2",
                rusqlite::params![NOW, owner.run_id],
            ).unwrap(), 1);
            fixture.run = storage::get_run(&fixture.conn, owner.run_id).unwrap();
            let event = storage::ObservedTransition {
                classification: Some(classification),
                ..opening(owner.run_id, 1, 1, metadata())
            };
            storage::persist_transition(&mut fixture.conn, &owner, &event, PersistenceMode::Live)
                .unwrap();
            let settings =
                Settings::for_database(std::path::Path::new(fixture.conn.path().unwrap()));
            Self {
                fixture,
                settings,
                _artifacts: artifacts,
                _lock: lock,
            }
        }
    }

    pub(crate) struct PermissionReplyHost {
        pub(crate) envelope: Option<serde_json::Value>,
        pub(crate) decoder_error: Option<String>,
    }

    impl InputCommandHost for PermissionReplyHost {
        fn clock(&self) -> Arc<dyn crate::time::Clock> {
            NativeInputHost.clock()
        }

        fn lock(
            &mut self,
            settings: &Settings,
            placement: &Placement,
            deadline: Deadline,
        ) -> Result<Option<PaneLock>> {
            NativeInputHost.lock(settings, placement, deadline)
        }

        fn health(&mut self, run: &RunRecord, _: Instant) -> Result<HealthSnapshot> {
            let process = ProcessIdentity::current()?;
            Ok(HealthSnapshot {
                identity: ControlIdentity::from_run(run),
                runner: process.clone(),
                child: Some(process),
                output_seq: 1,
                observation: None,
                message_delivery: None,
            })
        }

        fn exchange(
            &mut self,
            _: &RunRecord,
            request: &InputControlRequest,
            _: Instant,
        ) -> Result<InputControlReply> {
            let envelope = self.envelope.take().expect("one permission reply");
            let bytes = serde_json::to_vec(&envelope).unwrap();
            let decoded = crate::runtime::control::decode_input_reply(&bytes, request);
            self.decoder_error = decoded.as_ref().err().map(|e| e.message().into_owned());
            decoded
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::db::test_support::record_read_budgets;
    use crate::runtime::control::{ControlClient, encode_input_request, pause};
    use crate::runtime::input_client::test_support::{Case, PermissionReplyHost};
    use crate::runtime::input_client::*;
    use crate::runtime::service::test_support::input_service::*;
    use crate::runtime::service::test_support::{
        ServiceConfiguration, ServiceFixture, ServiceScenario, observation_services,
    };
    use crate::runtime::test_support::write_fixture_bytes;
    use crate::time::{SystemClock, test_support::TestClock};
    use std::io::Write;
    use std::net::Shutdown;
    use std::time::Duration;

    type Exchange<'a> = dyn FnMut(&InputControlRequest) -> Result<InputControlReply> + 'a;

    #[derive(Default)]
    struct Probe<'a> {
        target: Option<(&'a Settings, &'a Placement, Instant)>,
        health: Option<HealthSnapshot>,
        after_lock: Option<&'a str>,
        after_health: Option<&'a str>,
        exchanged: bool,
        exchange: Option<&'a mut Exchange<'a>>,
    }

    impl<'a> Probe<'a> {
        fn live(settings: &'a Settings, placement: &'a Placement, until: Instant) -> Self {
            Self {
                target: Some((settings, placement, until)),
                ..Self::default()
            }
        }

        fn check(&self, deadline: Instant, held: bool) -> &'a Settings {
            let (settings, placement, until) = self.target.expect("unexpected live call");
            assert_eq!(deadline, until);
            let url = &settings.database_url;
            if held {
                assert!(PaneLock::try_acquire(url, placement).unwrap().is_none());
            } else {
                drop(acquire(url, placement));
            }
            settings
        }

        fn mock_health(&mut self, run: &RunRecord) {
            let mut host = PermissionReplyHost {
                envelope: None,
                decoder_error: None,
            };
            let (_, _, until) = self.target.expect("mock health requires a live target");
            self.health = Some(host.health(run, until).unwrap());
        }
    }

    impl InputCommandHost for Probe<'_> {
        fn clock(&self) -> std::sync::Arc<dyn crate::time::Clock> {
            NativeInputHost.clock()
        }

        fn lock(
            &mut self,
            settings: &Settings,
            placement: &Placement,
            deadline: Deadline,
        ) -> Result<Option<PaneLock>> {
            assert_eq!(deadline.instant(), self.target.expect("unexpected lock").2);
            let held = NativeInputHost.lock(settings, placement, deadline)?;
            if let Some(sql) = self.after_lock.take() {
                assert!(held.is_some());
                let conn = crate::db::connect(&settings.database_url)?;
                assert_eq!(conn.execute(sql, [])?, 1);
            }
            Ok(held)
        }

        fn health(&mut self, run: &RunRecord, deadline: Instant) -> Result<HealthSnapshot> {
            let settings = self.check(deadline, true);
            let snapshot = match self.health.take() {
                Some(snapshot) => snapshot,
                None => NativeInputHost.health(run, deadline)?,
            };
            if let Some(sql) = self.after_health.take() {
                let conn = crate::db::connect(&settings.database_url)?;
                assert_eq!(conn.execute(sql, [])?, 1);
            }
            Ok(snapshot)
        }

        fn exchange(
            &mut self,
            run: &RunRecord,
            request: &InputControlRequest,
            deadline: Instant,
        ) -> Result<InputControlReply> {
            let ordinary = matches!(
                request.operation,
                InputControlOperation::SubmitPrompt(_) | InputControlOperation::SubmitExec(_)
            );
            self.check(deadline, !ordinary);
            self.exchanged = true;
            match &mut self.exchange {
                Some(exchange) => exchange(request),
                None => NativeInputHost.exchange(run, request, deadline),
            }
        }
    }

    fn acquire(url: &str, placement: &Placement) -> PaneLock {
        PaneLock::acquire_released(url, placement).unwrap().unwrap()
    }

    fn service_target(fixture: &ServiceFixture) -> (Settings, RunRecord, Placement) {
        let conn = &fixture.fixture.conn;
        let run = storage::get_run(conn, fixture.fixture.run.run_id).unwrap();
        let placement = permission_placement(conn, &run).unwrap();
        (
            Settings::for_database(std::path::Path::new(conn.path().unwrap())),
            run,
            placement,
        )
    }

    fn ordinary(run: &RunRecord, key: &str) -> SubmitInput {
        SubmitInput {
            operation_key: format!("prompt:{}:{key}", run.run_id),
            input_kind: InputKind::Prompt,
            literal: format!("external {key} λ"),
        }
    }

    fn reserve(conn: &mut Connection, run: &RunRecord, request: &SubmitInput) -> InputOperation {
        let new = NewInput {
            operation_key: request.operation_key.clone(),
            kind: request.input_kind,
            payload_digest: storage::input_payload_digest(run.run_id, request),
        };
        storage::test_support::reserve_input(conn, &run.owner(), &new).unwrap()
    }

    fn opened(conn: &Connection, run: &RunRecord) -> Option<(i64, i64, i64)> {
        conn.query_row(
            "SELECT event_id,interaction_id,message_id FROM member_runtime_events WHERE run_id=?1 AND kind='interaction_opened'",
            [run.run_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).optional().unwrap()
    }

    #[test]
    fn permission_inspection_uses_the_durable_question_when_live_classification_is_absent() {
        let mut case = Case::with_opening(InteractionClass::Question);
        let run = &case.fixture.run;
        let conn = &mut case.fixture.conn;
        let (event_id, interaction_id, message_id) = opened(conn, run).unwrap();
        let evidence = storage::test_support::metadata();
        let mut host = PermissionReplyHost {
            envelope: Some(serde_json::json!({"protocol_version":3,"result":{
                "kind":"inspection","request":{
                    "event_id":event_id,"message_id":message_id,"member_id":run.member_id,
                    "fleet_id":run.fleet_id,"director_member_id":run.director_member_id,
                    "run_id":run.run_id,"owner_epoch":run.owner_epoch,"interaction_id":interaction_id,
                    "episode_seq":1,"classification":null,"visibility":"not_visible",
                    "backend":run.backend,"native_version":run.native_version,"answer_rule_id":null,
                    "answer_capability":"unknown","capability_reason":"request not visible",
                    "supported_decisions":[],"supported_choices":[],"request_token":null,
                    "output_seq":evidence["screen_seq"],"evidence":evidence
                }
            }})),
            decoder_error: None,
        };
        let (inspection, missing) = inspect_permission_with_host(
            conn,
            &case.settings,
            &PermissionInspectInput {
                event_id,
                interaction_id,
                director_member_id: run.director_member_id,
            },
            Deadline::new(),
            &mut host,
        )
        .unwrap();
        assert_eq!(inspection.classification, None);
        assert!(missing.is_empty());
    }

    #[test]
    fn permission_inspection_binds_live_evidence_and_sender_without_answering() {
        let mut fixture = ServiceFixture::configured(false, |fixture, spec| {
            observation_services::configure(
                fixture,
                spec,
                ServiceConfiguration::new(ServiceScenario::Inspection),
            );
        });
        fixture.start_running();
        let outer = Instant::now() + Duration::from_secs(4);
        fixture
            .master
            .write_all(b"form-executable-inspection\r")
            .unwrap();
        fixture.read_until("Operation: write form-executable-inspection.txt");
        let output_start = fixture.output.len();
        let (settings, run, placement) = service_target(&fixture);
        let conn = &mut fixture.fixture.conn;
        let (event_id, interaction_id, message_id) = loop {
            if let Some(ids) = opened(conn, &run) {
                break ids;
            }
            pause(outer, &SystemClock).unwrap();
        };
        let request = PermissionInspectInput {
            event_id,
            interaction_id,
            director_member_id: run.director_member_id,
        };
        let until = outer - Duration::from_millis(100);
        let deadline = Deadline::until(outer);
        let inspect = |conn: &mut Connection, host: &mut Probe<'_>| {
            with_database_budget(conn, Deadline::until(until), |conn| {
                inspect_permission_with_host(conn, &settings, &request, deadline, host)
                    .map_err(CafleetError::from)
            })
        };
        let (value, missing) =
            inspect(conn, &mut Probe::live(&settings, &placement, until)).unwrap();
        assert_eq!(
            missing,
            [
                MissingEvidence::Operation,
                MissingEvidence::Arguments,
                MissingEvidence::Cwd,
                MissingEvidence::Environment,
                MissingEvidence::Targets,
                MissingEvidence::Effects,
                MissingEvidence::ChoiceScope,
            ]
        );
        assert_eq!(
            (value.event_id, value.interaction_id, value.message_id),
            (event_id, interaction_id, message_id)
        );
        assert_eq!(value.answer_capability, Coverage::Tested);
        assert_eq!(value.request_token.unwrap().len(), 64);
        assert_eq!(
            value.supported_decisions,
            [PermissionDecision::Allow, PermissionDecision::Deny]
        );

        let context = format!("run_id={} interaction_id={interaction_id}", run.run_id);
        for field in ["native_version", "output_seq"] {
            let mut forge = |req: &InputControlRequest| {
                let mut reply = NativeInputHost.exchange(&run, req, until)?;
                let InputControlReply::Inspection(value) = &mut reply else {
                    panic!("expected inspection")
                };
                if field == "native_version" {
                    value.evidence["native_version"] = "foreign".into();
                } else {
                    value.output_seq = value.output_seq.checked_add(1).unwrap();
                }
                Ok(reply)
            };
            let mut host = Probe::live(&settings, &placement, until);
            host.exchange = Some(&mut forge);
            assert_eq!(
                inspect(conn, &mut host).err().unwrap().message(),
                format!("permission inspection evidence identity mismatch\n{context}"),
                "{field}"
            );
        }
        let update = format!(
            "UPDATE messages SET from_member_id={} WHERE message_id={message_id}",
            run.director_member_id
        );
        let mut changed = Probe::live(&settings, &placement, until);
        changed.after_health = Some(&update);
        assert_eq!(
            inspect(conn, &mut changed).err().unwrap().message(),
            format!(
                "invalid stored value for message_id: event/message association mismatch\n{context}"
            )
        );
        assert!(!changed.exchanged);
        assert_eq!(
            crate::broker::get_message(conn, message_id).unwrap().status,
            crate::broker::MessageStatus::Queued
        );
        fixture.master.write_all(b"inspection-barrier\r").unwrap();
        fixture.read_until("review-answer=inspection-barrier\r\n");
        let output = String::from_utf8_lossy(&fixture.output[output_start..]);
        assert_eq!(output.matches("review-answer=").count(), 1);
        fixture.finish();
    }

    #[test]
    fn permission_response_rejects_stale_owners_and_allows_its_own_closure() {
        use crate::coding_agent::terminal::AnswerKey;
        let mut case = Case::new();
        let run = &case.fixture.run;
        let conn = &mut case.fixture.conn;
        let (event_id, interaction_id, _) = opened(conn, run).unwrap();
        let mut input = PermissionRespondInput {
            event_id,
            interaction_id,
            director_member_id: run.director_member_id,
            expected_run_id: run.run_id,
            expected_owner_epoch: run.owner_epoch + 1,
            request_token: "a".repeat(64),
            key: AnswerKey::Decision(PermissionDecision::Deny),
        };
        let deadline = Deadline::new();
        let respond =
            |conn: &mut Connection, input: &PermissionRespondInput, host: &mut Probe<'_>| {
                respond_permission_with_host(conn, &case.settings, input, deadline, host)
            };
        let placement = permission_placement(conn, run).unwrap();
        let busy = acquire(&case.settings.database_url, &placement);
        let before = storage::runtime_snapshot(conn, run.run_id).unwrap();
        assert_eq!(before.current_interaction_id, Some(interaction_id));
        let failure = respond(conn, &input, &mut Probe::default()).err().unwrap();
        assert_eq!(failure.source.message(), "permission owner epoch changed");
        let after = storage::runtime_snapshot(conn, run.run_id).unwrap();
        assert_eq!(after.current_interaction_id, Some(interaction_id));
        assert_eq!(after.unresolved_input_ids, before.unresolved_input_ids);
        drop(busy);
        input.expected_owner_epoch = run.owner_epoch;
        let mut host = Probe::live(&case.settings, &placement, deadline.instant());
        let mut reply = PermissionReplyHost {
            envelope: Some(serde_json::json!({"protocol_version":3,"result":{
                "kind":"permission_response","response":{
                    "status":"accepted","member_id":run.member_id,"run_id":run.run_id,"owner_epoch":run.owner_epoch,
                    "interaction_id":interaction_id,"event_id":event_id,"decision":"deny","choice":null,
                    "stage":"submitted","output_seq":null,"reason":null
                }
            }})),
            decoder_error: None,
        };
        host.health = Some(reply.health(run, deadline.instant()).unwrap());
        let mut close = |req: &InputControlRequest| {
            let mut conn = crate::db::connect(&case.settings.database_url)?;
            let event = storage::test_support::closure(run.run_id, 2, 1);
            storage::persist_transition(&mut conn, &run.owner(), &event, PersistenceMode::Live)?;
            reply.exchange(run, req, deadline.instant())
        };
        host.exchange = Some(&mut close);
        assert_eq!(
            respond(conn, &input, &mut host).unwrap().submission.status,
            SubmissionStatus::Accepted
        );
    }

    #[test]
    fn reconciliation_validates_the_winning_receipt_at_each_race_boundary() {
        use InputDisposition::Submitted;
        for (phase, evidence, legs, failed) in [
            ("lock", "audit:concurrent", 0, Some("settlement CAS failed")),
            (
                "health",
                "audit:concurrent",
                0,
                Some("settlement CAS failed"),
            ),
            (
                "query",
                "audit:concurrent",
                1,
                Some("settlement CAS failed"),
            ),
            (
                "reconcile",
                "audit:concurrent",
                2,
                Some("receipt settlement acknowledgment has no matching durable settlement"),
            ),
            ("reconcile", "audit:requested", 3, None),
        ] {
            let mut case = Case::new();
            let run = &case.fixture.run;
            let conn = &mut case.fixture.conn;
            let placement = permission_placement(conn, run).unwrap();
            let input = reserve(conn, run, &ordinary(run, "receipt-race"));
            let id = input.input_id;
            conn.execute(
                "UPDATE member_input_operations SET state='accepted', delivery_method='profile' WHERE input_id=?1",
                [id],
            )
            .unwrap();
            let settle = format!(
                "UPDATE member_input_operations SET state='settled', disposition='submitted',
                 evidence_ref='{evidence}' WHERE input_id={id}"
            );
            let mut reader = crate::db::connect(&case.settings.database_url).unwrap();
            let mut winner = None;
            let mut actions = Vec::new();
            let mut exchange = |req: &InputControlRequest| -> Result<InputControlReply> {
                let InputControlOperation::Receipt(action) = &req.operation else {
                    panic!("receipt exchange required");
                };
                let (stage, reply) = match action {
                    ReceiptAction::Query { .. } => {
                        ("query", ReceiptReply::Present { input_id: id })
                    }
                    ReceiptAction::Reconcile { expected, .. } => {
                        assert_eq!(*expected, InputState::Accepted, "{phase} {evidence}");
                        ("reconcile", ReceiptReply::Settled { input_id: id })
                    }
                    ReceiptAction::Retire { .. } => {
                        ("retire", ReceiptReply::Retired { input_id: id })
                    }
                };
                actions.push(stage);
                if stage == phase {
                    winner = Some(
                        storage::test_support::settle_input(
                            &mut reader,
                            &run.owner(),
                            id,
                            InputState::Accepted,
                            Submitted,
                            evidence,
                        )
                        .unwrap(),
                    );
                }
                Ok(InputControlReply::Receipt(reply))
            };
            let deadline = Deadline::new();
            let mut host = Probe::live(&case.settings, &placement, deadline.instant());
            host.mock_health(run);
            host.after_lock = (phase == "lock").then_some(settle.as_str());
            host.after_health = (phase == "health").then_some(settle.as_str());
            host.exchange = Some(&mut exchange);
            let result = reconcile_receipt_with_host(
                conn,
                &case.settings,
                id,
                Submitted,
                "audit:requested",
                deadline,
                &mut host,
            );
            assert_eq!(host.health.is_some(), phase == "lock", "{phase}");
            assert_eq!(host.exchanged, legs > 0, "{phase}");
            assert_eq!(actions, ["query", "reconcile", "retire"][..legs], "{phase}");
            let recorded = storage::get_input(&reader, id).unwrap();
            assert_eq!(recorded.state, InputState::Settled, "{phase}");
            assert_eq!(recorded.evidence_ref.as_deref(), Some(evidence), "{phase}");
            if let Some(winner) = winner {
                assert_eq!(recorded, winner, "{phase}");
            }
            if let Some(message) = failed {
                let failure = result.unwrap_err();
                assert_eq!(failure.context.input_id, Some(id), "{phase}");
                assert_eq!(failure.source.message(), message, "{phase}");
            } else {
                assert_eq!(result.unwrap(), recorded, "{phase}");
            }
        }
    }

    #[test]
    fn live_receipt_client_binds_query_and_commit_ack_before_one_real_retirement() {
        use InputDisposition::{AbandonedUncertain, Submitted};
        with_input_service(|fixture, outer| {
            let (settings, run, placement) = service_target(fixture);
            let request = ordinary(&run, "receipt");
            let conn = &mut fixture.fixture.conn;
            let deadline = Deadline::until(outer);
            let result =
                submit_wrapped_input(conn, &settings, &run, &placement, &request, deadline)
                    .unwrap();
            let id = result.input_id.unwrap();
            let original = storage::get_input(conn, id).unwrap();
            assert_eq!(original.state, InputState::Accepted);
            let other = reserve(conn, &run, &ordinary(&run, "other"));
            let until = outer - Duration::from_millis(100);
            let url = &settings.database_url;
            let observer = crate::db::connect(url).unwrap();
            let current = || storage::get_input(&observer, id).unwrap();
            let reconcile = |conn: &mut Connection, mode, evidence: &str, host: &mut Probe<'_>| {
                reconcile_receipt_with_host(conn, &settings, id, mode, evidence, deadline, host)
            };
            let evidence = "é".repeat(1024);
            assert_eq!(evidence.len(), 2048);
            let oversized = format!("{evidence}x");
            assert_eq!(oversized.len(), 2049);
            let invalid_references = [
                ("interior LF", "two\nlines"),
                ("2049 UTF-8 bytes", oversized.as_str()),
            ];
            for (name, invalid) in invalid_references {
                let failure = reconcile(conn, Submitted, invalid, &mut Probe::default())
                    .expect_err("invalid evidence is rejected before any host call");
                assert_eq!(failure.source.exit_code(), 2, "{name}");
                assert_eq!(
                    failure.source.message(),
                    "a nonblank evidence reference of 1-2048 UTF-8 bytes without control characters is required",
                    "{name}"
                );
                assert_eq!(current(), original, "{name}");
            }
            let cases = [("wrong id", 1), ("false settlement", 2), ("live", 3)];
            for (name, steps) in cases {
                let mut actions = Vec::new();
                let mut expiry = None;
                let mut exchange = |req: &InputControlRequest| {
                    let expires = req.expires_at_mono_ns;
                    assert_eq!(*expiry.get_or_insert(expires), expires, "{name}");
                    let wire: Value =
                        serde_json::from_slice(&encode_input_request(req)?[4..]).unwrap();
                    let action = wire["action"].as_str().unwrap();
                    actions.push(action.to_owned());
                    assert!(wire.get("literal").is_none(), "{name}");
                    if steps == 1 {
                        return Ok(InputControlReply::Receipt(ReceiptReply::Present {
                            input_id: other.input_id,
                        }));
                    }
                    if action == "reconcile" {
                        assert_eq!(wire["expected_state"], "accepted", "{name}");
                        assert_eq!(wire["evidence_ref"], evidence.as_str(), "{name}");
                        if steps == 2 {
                            return Ok(InputControlReply::Receipt(ReceiptReply::Settled {
                                input_id: id,
                            }));
                        }
                    }
                    if action == "retire" {
                        let row = current();
                        assert_eq!(wire["input_id"], id, "{name}");
                        assert_eq!(row.state, InputState::Settled, "{name}");
                        assert_eq!(row.disposition, Some(Submitted), "{name}");
                        assert_eq!(
                            row.evidence_ref.as_deref(),
                            Some(evidence.as_str()),
                            "{name}"
                        );
                    }
                    NativeInputHost.exchange(&run, req, until)
                };
                let mut host = Probe::live(&settings, &placement, until);
                host.exchange = Some(&mut exchange);
                let result = with_database_budget(conn, Deadline::until(until), |conn| {
                    Ok(reconcile(conn, Submitted, &evidence, &mut host))
                })
                .unwrap();
                assert_eq!(actions, ["query", "reconcile", "retire"][..steps], "{name}");
                if steps < 3 {
                    assert_eq!(result.unwrap_err().context.input_id, Some(id), "{name}");
                    assert_eq!(current(), original, "{name}");
                } else {
                    assert_eq!(result.unwrap(), current(), "{name}");
                }
            }
            let held = acquire(url, &placement);
            let settled = current();
            let changes = conn.total_changes();
            let mut offline = Probe::default();
            let mut reads = record_read_budgets(conn, "member_input_operations");
            let repeat = with_database_budget(&mut reads, Deadline::until(until), |conn| {
                Ok(reconcile(conn, Submitted, "replacement", &mut offline))
            })
            .unwrap();
            assert_eq!(repeat.unwrap(), settled);
            let budgets = reads.take();
            assert!(!budgets.is_empty() && budgets.iter().all(|d| *d <= until));
            drop(reads);
            let conflict = reconcile(conn, AbandonedUncertain, "conflict", &mut offline);
            assert_eq!(
                conflict.unwrap_err().source.message(),
                "settled input disposition changed"
            );
            assert_eq!(conn.total_changes(), changes);
            assert_eq!(current(), settled);
            assert_eq!(storage::get_input(conn, other.input_id).unwrap(), other);
            held.validate_binding(url, &placement).unwrap();
            drop(held);
            input_service_barrier(fixture, outer);
            let records = input_service_records(fixture);
            assert_eq!(records.len(), 2);
            assert_eq!(records[0]["line"], request.literal);
            assert_eq!(records[1]["line"], "barrier");
        });
    }

    #[test]
    fn borrowed_history_uses_the_prepared_deadline_before_first_sql() {
        let mut case = Case::new();
        let run = &case.fixture.run;
        let conn = &mut case.fixture.conn;
        let request = ordinary(run, "history");
        let row = reserve(conn, run, &request);
        let placement = permission_placement(conn, run).unwrap();
        let settings = &case.settings;
        let held = acquire(&settings.database_url, &placement);
        let mut reads = record_read_budgets(conn, "member_input_operations");
        let now = Instant::now();
        let deadline = Deadline::new();
        let mut offline = Probe::default();
        let clock = TestClock::starting_at(now - Duration::from_secs(1));
        let mut submit = |conn: &mut Connection, until| {
            let attempt = PreparedSubmission::new(&request, until, &clock).unwrap();
            submit_wrapped_input_under_pane_lock_with_host(
                conn,
                settings,
                run,
                &placement,
                &held,
                &attempt,
                deadline,
                &mut offline,
            )
        };
        let expired = submit(&mut reads, now).err().unwrap();
        assert!(matches!(expired.source, CafleetError::DeadlineExceeded));
        assert!(reads.take().is_empty());
        let active = now + Duration::from_secs(2);
        let outcome = submit(&mut reads, active).unwrap();
        assert_eq!(outcome.input_id, Some(row.input_id));
        assert_eq!(outcome.status, SubmissionStatus::Uncertain);
        let budgets = reads.take();
        assert!(!budgets.is_empty() && budgets.iter().all(|budget| *budget <= active));
    }

    #[test]
    fn borrowed_submission_checks_target_before_releasing_the_lock_for_exchange() {
        with_input_service(|fixture, outer| {
            let (settings, run, placement) = service_target(fixture);
            let request = ordinary(&run, "contention");
            let until = outer.min(Instant::now() + Duration::from_secs(3));
            let deadline = Deadline::until(outer);
            let attempt = PreparedSubmission::new(&request, until, &SystemClock).unwrap();
            let url = &settings.database_url;
            let mut foreign = placement.clone();
            foreign.mux_pane_id = Some("%foreign".into());
            let conn = &mut fixture.fixture.conn;
            let mut submit = |target: &RunRecord, held: &PaneLock, host: &mut Probe<'_>| {
                submit_wrapped_input_under_pane_lock_with_host(
                    conn, &settings, target, &placement, held, &attempt, deadline, host,
                )
            };
            let mut offline = Probe::default();
            assert!(submit(&run, &acquire(url, &foreign), &mut offline).is_err());
            let mut host = Probe::live(&settings, &placement, until);
            let drift = format!(
                "UPDATE member_placements SET mux_session='foreign' WHERE member_id={}",
                run.member_id
            );
            host.after_health = Some(&drift);
            let held = acquire(url, &placement);
            let mut other = run.clone();
            other.director_member_id += 1;
            assert!(submit(&other, &held, &mut offline).is_err());
            assert!(submit(&run, &held, &mut host).is_err());
            assert!(host.after_health.is_none() && !host.exchanged);
            let observer = crate::db::connect(url).unwrap();
            let row = storage::find_input(&observer, run.run_id, &request.operation_key).unwrap();
            assert!(row.is_none());
            observer
                .execute(
                    "UPDATE member_placements SET mux_session=?1 WHERE member_id=?2",
                    params![placement.mux_session, run.member_id],
                )
                .unwrap();
            let mut taken = None;
            let mut take = |req: &InputControlRequest| {
                assert_eq!(req.expires_at_mono_ns, attempt.expiration.monotonic_ns());
                let reply = NativeInputHost.exchange(&run, req, until)?;
                taken = Some(acquire(url, &placement));
                Ok(reply)
            };
            host.exchange = Some(&mut take);
            let result = submit(&run, &held, &mut host).unwrap();
            assert_eq!(result.status, SubmissionStatus::Accepted);
            let row = storage::get_input(conn, result.input_id.unwrap()).unwrap();
            assert_eq!(row.operation_key, request.operation_key);
            drop(taken.unwrap());
            wait_input_service_record(fixture, &request.literal, outer);
        });
    }

    #[test]
    fn external_input_ready_and_incompatible_reply_preserve_live_write_authority() {
        with_input_service(|fixture, outer| {
            let (settings, run, placement) = service_target(fixture);
            let conn = &mut fixture.fixture.conn;
            let ready = ordinary(&run, "ready-without-live-proof");
            let reserved = reserve(conn, &run, &ready);
            let row = storage::record_input_state(
                conn,
                &run.owner(),
                reserved.input_id,
                InputState::InProgress,
                InputState::Ready,
            )
            .unwrap();
            let until = outer.min(Instant::now() + Duration::from_secs(2));
            let deadline = Deadline::until(until);
            let mut host = Probe::live(&settings, &placement, until);
            let result = submit_wrapped_input_with_host(
                conn, &settings, &run, &placement, &ready, deadline, &mut host,
            )
            .unwrap();
            assert!(host.exchanged);
            assert_eq!(result.status, SubmissionStatus::Held);
            assert_eq!(result.stage, SubmissionStage::ZeroBytes);
            assert_eq!(result.input_id, Some(row.input_id));
            assert_eq!(storage::get_input(conn, row.input_id).unwrap(), row);

            let request = ordinary(&run, "legacy\"reply");
            let deadline = Deadline::until(outer);
            let mut attempts = 0;
            let mut incompatible_reply = |req: &InputControlRequest| {
                attempts += 1;
                assert_eq!(attempts, 1, "submission was dispatched twice");
                let paths = RuntimePaths::for_run(&run.database_identity_json, run.run_id)?;
                let mut client =
                    ControlClient::connect(&paths.control_socket, outer, &SystemClock)?;
                let stream = client.stream_mut();
                stream.shutdown(Shutdown::Read).map_err(io_error)?;
                write_fixture_bytes(stream, &encode_input_request(req)?, outer);
                let mut observer = crate::db::connect(&settings.database_url)?;
                loop {
                    let row = with_database_budget(&mut observer, deadline, |conn| {
                        storage::find_input(conn, run.run_id, &request.operation_key)
                    })?;
                    if let Some(row) = row.filter(|row| row.state == InputState::Accepted) {
                        let reply = serde_json::json!({
                            "protocol_version": 1,
                            "result": {
                                "kind": "submission",
                                "submission": historical_submission(&row)
                                    .expect("accepted input has a durable submission projection")
                            }
                        });
                        return crate::runtime::control::decode_input_reply(
                            &serde_json::to_vec(&reply).unwrap(),
                            req,
                        );
                    }
                    pause(outer, &SystemClock)?;
                }
            };
            let mut host = Probe::live(&settings, &placement, outer);
            host.exchange = Some(&mut incompatible_reply);
            let mut submit = |input: &SubmitInput, host: &mut Probe<'_>| {
                submit_wrapped_input_with_host(
                    conn, &settings, &run, &placement, input, deadline, host,
                )
            };
            let failure = submit(&request, &mut host).err().unwrap();
            let CafleetError::WithDiagnostics { cause, diagnostics } = failure.into() else {
                panic!("missing context")
            };
            assert!(cause.message().contains("protocol_version"), "{cause}");
            assert_eq!(attempts, 1);
            let key = serde_json::to_string(&request.operation_key).unwrap();
            assert_eq!(
                diagnostics,
                [format!("run_id={} operation_key={key}", run.run_id)]
            );
            let mut changed = request.clone();
            changed.literal.push('!');
            assert!(submit(&changed, &mut Probe::default()).is_err());
            let result = submit(&request, &mut Probe::default()).unwrap();
            assert_eq!(result.status, SubmissionStatus::Accepted);
            let id = result.input_id.unwrap();
            let mut unrelated = Some(result);
            let mut fake = |_: &InputControlRequest| {
                Ok(InputControlReply::Submission(unrelated.take().unwrap()))
            };
            let mut forged = Probe::live(&settings, &placement, outer);
            forged.exchange = Some(&mut fake);
            let failure = submit(&ordinary(&run, "unverified"), &mut forged)
                .err()
                .unwrap();
            assert_eq!(
                failure.source.message(),
                "submission reply has no matching durable input"
            );
            let row = storage::find_input(conn, run.run_id, &request.operation_key)
                .unwrap()
                .unwrap();
            assert_eq!(id, row.input_id);
            let foreign = PermissionReceiptIdentity::for_run(
                &crate::runtime::test_support::Fixture::new().run,
            );
            assert_eq!(foreign.run_id, run.run_id);
            assert!(find_submission(conn, &foreign, &request, deadline, &SystemClock).is_err());
            input_service_barrier(fixture, outer);
            let records = input_service_records(fixture);
            assert_eq!(records.len(), 2);
            assert_eq!(records[0]["line"], request.literal);
            assert_eq!(records[1]["line"], "barrier");
        });
    }

    #[test]
    fn missing_rejection_cause_rejects_rowless_and_durable_replies_without_retry() {
        for durable in [false, true] {
            let mut case = Case::new();
            let run = &case.fixture.run;
            let placement = permission_placement(&case.fixture.conn, run).unwrap();
            let request = ordinary(run, "missing-rejection-cause");
            let mut observer = crate::db::connect(&case.settings.database_url).unwrap();
            let mut calls = 0;
            let mut recorded = None;
            let mut exchange = |_: &InputControlRequest| {
                calls += 1;
                assert_eq!(calls, 1, "submission retried");
                recorded = durable.then(|| reserve(&mut observer, run, &request));
                let delivery = recorded.as_ref().map_or(
                    DeliveryProjection {
                        status: storage::DeliveryStatus::Held,
                        method: None,
                        reason: None,
                    },
                    InputOperation::delivery,
                );
                Ok(InputControlReply::Submission(SubmissionResult {
                    status: SubmissionStatus::Rejected,
                    input_id: recorded.as_ref().map(|input| input.input_id),
                    stage: SubmissionStage::ZeroBytes,
                    output_seq: None,
                    reason: None,
                    delivery: Some(delivery),
                }))
            };
            let deadline = Deadline::new();
            let mut host = Probe::live(&case.settings, &placement, deadline.instant());
            host.mock_health(run);
            host.exchange = Some(&mut exchange);
            let failure = submit_wrapped_input_with_host(
                &mut case.fixture.conn,
                &case.settings,
                run,
                &placement,
                &request,
                deadline,
                &mut host,
            )
            .err()
            .expect("a missing cause invalidates the reply");
            assert_eq!(failure.source.exit_code(), 1);
            assert_eq!(calls, 1);
            assert_eq!(
                storage::find_input(&case.fixture.conn, run.run_id, &request.operation_key)
                    .unwrap(),
                recorded
            );
        }
    }

    #[test]
    fn post_reply_pane_lock_error_retains_the_original_explicit_database_selector() {
        let mut case = Case::new();
        let run = &case.fixture.run;
        let placement = permission_placement(&case.fixture.conn, run).unwrap();
        let path = std::path::Path::new(case.fixture.conn.path().unwrap());
        let alias = path.with_file_name("O'Brien team.db");
        std::os::unix::fs::symlink(path, &alias).unwrap();
        let settings = Settings::for_database(&alias);
        let request = ordinary(run, "lock-hint");
        let mut observer = crate::db::connect(&settings.database_url).unwrap();
        let mut competing = None;
        let mut input_id = None;
        let mut exchange = |_: &InputControlRequest| {
            let input = reserve(&mut observer, run, &request);
            input_id = Some(input.input_id);
            competing = Some(acquire(&settings.database_url, &placement));
            Ok(InputControlReply::Submission(SubmissionResult {
                status: SubmissionStatus::Rejected,
                input_id,
                stage: SubmissionStage::ZeroBytes,
                output_seq: None,
                reason: Some("fixture_rejection".into()),
                delivery: None,
            }))
        };
        let deadline = Deadline::until(Instant::now() + Duration::from_secs(2));
        let mut host = Probe::live(&settings, &placement, deadline.instant());
        host.mock_health(run);
        host.exchange = Some(&mut exchange);
        let failure = submit_wrapped_input_with_host(
            &mut case.fixture.conn,
            &settings,
            run,
            &placement,
            &request,
            deadline,
            &mut host,
        )
        .err()
        .expect("competing pane lock");
        let input_id = input_id.unwrap();
        let url = settings.database_url.replace('\'', r"'\''");
        assert_eq!(
            failure.source.message(),
            format!(
                "pane input lock remained busy after the runner reported rejected; inspect the result with cafleet input show {input_id} --json --database-url '{url}'"
            ),
        );
        assert!(competing.is_some());
    }

    #[test]
    fn queued_acknowledgment_preserves_admission_after_durable_dispatch_advances() {
        let cases = [
            ("ready", InputState::Ready, None),
            ("started", InputState::InProgress, None),
            ("accepted", InputState::Accepted, None),
            ("uncertain", InputState::Uncertain, None),
            ("settled", InputState::Settled, None),
            ("wrong reply reason", InputState::Ready, Some("reason")),
            (
                "wrong delivery reason",
                InputState::Ready,
                Some("delivery_reason"),
            ),
            ("selected method", InputState::Ready, Some("method")),
        ];
        for (name, state, changed) in cases {
            let mut case = Case::new();
            let run = &case.fixture.run;
            let placement = permission_placement(&case.fixture.conn, run).unwrap();
            let request = ordinary(run, "queued-ack");
            let new = NewInput {
                operation_key: request.operation_key.clone(),
                kind: request.input_kind,
                payload_digest: storage::input_payload_digest(run.run_id, &request),
            };
            let deadline = Deadline::new();
            let mut observer = crate::db::connect(&case.settings.database_url).unwrap();
            let mut sent = None;
            let mut exchange = |_: &InputControlRequest| {
                let owner = run.owner();
                let storage::InputReservation::Inserted(queued) =
                    storage::reserve_input_with_provenance(
                        &mut observer,
                        &owner,
                        &new,
                        Some("composer_busy"),
                    )?
                else {
                    panic!("{name}: expected the first reservation");
                };
                let id = queued.input_id;
                let mut reply = historical_submission(&queued).expect("queued acknowledgment");
                if state != InputState::Ready {
                    storage::begin_deferred_attempt(&mut observer, &owner, id)?;
                }
                match state {
                    InputState::Accepted => {
                        storage::record_input_state(
                            &mut observer,
                            &owner,
                            id,
                            InputState::InProgress,
                            state,
                        )?;
                    }
                    InputState::Uncertain | InputState::Settled => {
                        storage::record_input_uncertain(
                            &mut observer,
                            &owner,
                            id,
                            StopCause::ShortWrite,
                        )?;
                        if state == InputState::Settled {
                            storage::test_support::settle_input(
                                &mut observer,
                                &owner,
                                id,
                                InputState::Uncertain,
                                InputDisposition::AbandonedUncertain,
                                "audit:queued-ack",
                            )?;
                        }
                    }
                    InputState::Ready | InputState::InProgress => {}
                }
                let durable = storage::get_input(&observer, id)?;
                assert_eq!(durable.state, state, "{name}");
                match changed {
                    Some("reason") => reply.reason = Some("earlier_input".into()),
                    Some("delivery_reason") => {
                        reply.delivery.as_mut().unwrap().reason = Some("earlier_input".into());
                    }
                    Some("method") => {
                        reply.delivery.as_mut().unwrap().method = Some(DeliveryMethod::Profile);
                    }
                    None => {}
                    Some(other) => panic!("unknown reply field {other}"),
                }
                sent = Some(serde_json::to_value(&reply).unwrap());
                Ok(InputControlReply::Submission(reply))
            };
            let mut host = Probe::live(&case.settings, &placement, deadline.instant());
            host.mock_health(run);
            host.exchange = Some(&mut exchange);
            let result = submit_wrapped_input_with_host(
                &mut case.fixture.conn,
                &case.settings,
                run,
                &placement,
                &request,
                deadline,
                &mut host,
            );
            assert!(host.exchanged, "{name}");
            if changed.is_none() {
                let reply = result.unwrap_or_else(|failure| panic!("{name}: {failure:?}"));
                assert_eq!(Some(serde_json::to_value(reply).unwrap()), sent, "{name}");
            } else {
                let failure = result.err().expect(name);
                assert_eq!(
                    failure.source.message(),
                    "submission reply contradicts durable state",
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn uncertain_receipt_requires_a_matching_cause_and_live_placement() {
        let mut case = Case::new();
        let conn = &mut case.fixture.conn;
        let run = &case.fixture.run;
        let id = reserve(conn, run, &ordinary(run, "absent")).input_id;
        let cause = StopCause::ShortWrite;
        let input = storage::record_input_uncertain(conn, &run.owner(), id, cause).unwrap();
        let mut reply = historical_submission(&input).unwrap();
        assert_eq!(reply.reason.as_deref(), Some("short_write"));
        let messages = ["id", "cause", "missing", "unmatched"];
        let validate = |reply: &SubmissionResult| {
            validate_reply_against_durable(reply, Some(&input), messages)
        };
        validate(&reply).unwrap();
        reply.reason = Some("write_failed".into());
        assert_eq!(validate(&reply).unwrap_err().message(), "cause");
        let member = [run.member_id];
        conn.execute(
            "UPDATE members SET status='deregistered' WHERE member_id=?1",
            member,
        )
        .unwrap();
        conn.execute("DELETE FROM member_placements WHERE member_id=?1", member)
            .unwrap();
        let failure = reconcile_receipt_with_host(
            conn,
            &case.settings,
            id,
            InputDisposition::Submitted,
            "absent",
            Deadline::new(),
            &mut Probe::default(),
        )
        .unwrap_err();
        assert!(failure.source.message().contains("input stays uncertain"));
        assert_eq!(storage::get_input(conn, id).unwrap(), input);
    }
}
