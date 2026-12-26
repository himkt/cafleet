use crate::broker::runtime::*;
use crate::time::now_stamp;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use std::collections::HashSet;

fn map_input(row: &rusqlite::Row<'_>) -> rusqlite::Result<InputOperation> {
    Ok(InputOperation {
        input_id: row.get("input_id")?,
        run_id: row.get("run_id")?,
        operation_key: row.get("operation_key")?,
        kind: row.get("kind")?,
        payload_digest: row.get("payload_digest")?,
        state: row.get("state")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        disposition: row.get("disposition")?,
        evidence_ref: row.get("evidence_ref")?,
        delivery_method: row.get("delivery_method")?,
        delivery_reason: row.get("delivery_reason")?,
        deferred_at: row.get("deferred_at")?,
        defer_reason: row.get("defer_reason")?,
        stop_cause: row.get("stop_cause")?,
    })
}

impl InputOperation {
    pub(crate) fn delivery(&self) -> DeliveryProjection {
        delivery_projection(self).expect("validated input receipts project their delivery")
    }
}

const FALLBACK_REASONS: [&str; 1] = ["submission_plan_unavailable"];

fn delivery_projection(input: &InputOperation) -> Result<DeliveryProjection, CafleetError> {
    let unknown = || {
        invalid(
            "member_input_operations.delivery_method",
            "unknown stored delivery combination",
        )
    };
    let method = input.delivery_method;
    let recorded = || match method {
        Some(DeliveryMethod::Profile) if input.delivery_reason.is_none() => Ok(None),
        Some(DeliveryMethod::Fallback)
            if input
                .delivery_reason
                .as_deref()
                .is_some_and(|reason| FALLBACK_REASONS.contains(&reason)) =>
        {
            Ok(input.delivery_reason.clone())
        }
        _ => Err(unknown()),
    };
    let (status, reason) = match (input.state, input.disposition) {
        (InputState::Ready, _) if input.deferred_at.is_some() => {
            require(
                method.is_none() && input.delivery_reason.is_none(),
                "member_input_operations.delivery_method",
                "a queued input has no selected method",
            )?;
            (DeliveryStatus::Queued, input.defer_reason.clone())
        }
        (InputState::Ready, _) => {
            require(
                method.is_none() && input.delivery_reason.is_none(),
                "member_input_operations.delivery_method",
                "a ready input has no selected method",
            )?;
            (DeliveryStatus::Held, Some("zero_bytes_ready".to_owned()))
        }
        (InputState::InProgress | InputState::Uncertain, _)
        | (InputState::Settled, Some(InputDisposition::AbandonedUncertain)) => {
            (DeliveryStatus::Uncertain, recorded()?)
        }
        (InputState::Accepted, _) | (InputState::Settled, Some(InputDisposition::Submitted)) => {
            (DeliveryStatus::Submitted, recorded()?)
        }
        (InputState::Settled, Some(InputDisposition::NotSubmitted)) => match method {
            Some(_) => (DeliveryStatus::NotSubmitted, recorded()?),
            None => (
                DeliveryStatus::NotSubmitted,
                Some(
                    input
                        .delivery_reason
                        .clone()
                        .unwrap_or_else(|| "method_unrecorded".to_owned()),
                ),
            ),
        },
        (InputState::Settled, None) => return Err(unknown()),
    };
    Ok(DeliveryProjection {
        status,
        method,
        reason,
    })
}

fn validate_input(
    conn: &Connection,
    input: InputOperation,
    validated_run: Option<&RunRecord>,
) -> Result<InputOperation, CafleetError> {
    if validated_run.is_none_or(|run| run.run_id != input.run_id) {
        get_run(conn, input.run_id)?;
    }
    validate_input_fields(&input)?;
    Ok(input)
}

fn validate_input_fields(input: &InputOperation) -> Result<(), CafleetError> {
    require(
        input.stop_cause.is_none()
            || matches!(input.state, InputState::Uncertain | InputState::Settled),
        "member_input_operations.stop_cause",
        "a stop cause requires an uncertain or settled input",
    )?;
    delivery_projection(input)?;
    Ok(())
}

pub(crate) fn input_payload_digest(run_id: i64, input: &crate::runtime::SubmitInput) -> String {
    let mut payload = json!({
        "run_id": run_id,
        "kind": input.input_kind.as_str(),
        "literal": input.literal,
    });
    crate::digest::sha256_hex(crate::digest::canonical_json_in_place(&mut payload).as_bytes())
}

/// How a new ordinary receipt is reserved: the delivery selected before its first byte, or a
/// zero-byte queue admission with its defer reason.
#[derive(Clone, Copy)]
pub(crate) struct NewReservation<'a> {
    pub(crate) selection: Option<(DeliveryMethod, Option<&'a str>)>,
    pub(crate) defer_reason: Option<&'a str>,
}

#[cfg(test)]
impl NewReservation<'_> {
    pub(crate) const PLAIN: Self = Self {
        selection: Some((DeliveryMethod::Profile, None)),
        defer_reason: None,
    };
}

#[derive(Clone, Copy)]
pub(crate) enum DeferredChange {
    Begin(DeliveryMethod, Option<&'static str>),
    Requeue,
    Settle(&'static str),
}

impl DeferredChange {
    pub(crate) fn matches(self, prior: &InputOperation, current: &InputOperation) -> bool {
        let mut expected = prior.clone();
        expected.updated_at.clone_from(&current.updated_at);
        match self {
            Self::Begin(method, reason) => {
                expected.state = InputState::InProgress;
                expected.delivery_method = Some(method);
                expected.delivery_reason = reason.map(str::to_owned);
            }
            Self::Requeue => {
                expected.state = InputState::Ready;
                expected.delivery_method = None;
                expected.delivery_reason = None;
            }
            Self::Settle(reason) => {
                expected.state = InputState::Settled;
                expected.disposition = Some(InputDisposition::NotSubmitted);
                expected.delivery_method = None;
                expected.delivery_reason = Some(reason.into());
            }
        }
        expected == *current
    }

    pub(crate) fn apply(
        self,
        conn: &mut Connection,
        owner: &RunOwner,
        prior: &InputOperation,
    ) -> Result<InputOperation, CafleetError> {
        owned_transaction(conn, owner, |conn, run| {
            let current = owned_input(conn, run, prior.input_id)?;
            if current != *prior {
                require(
                    self.matches(prior, &current),
                    "member_input_operations",
                    "deferred receipt conflicts with its pending transition",
                )?;
                return Ok(current);
            }
            match self {
                Self::Begin(method, reason) => {
                    begin_deferred_attempt_in_transaction(conn, &current, method, reason)
                }
                Self::Requeue => record_input_state_in_transaction(
                    conn,
                    &current,
                    InputState::InProgress,
                    InputState::Ready,
                ),
                Self::Settle(reason) => {
                    settle_zero_byte_deferred_in_transaction(conn, &current, prior.state, reason)
                }
            }
        })
    }
}

#[cfg(test)]
pub(crate) fn begin_deferred_attempt(
    conn: &mut Connection,
    owner: &RunOwner,
    input_id: i64,
    method: DeliveryMethod,
    reason: Option<&str>,
) -> Result<InputOperation, CafleetError> {
    owned_transaction(conn, owner, |conn, run| {
        let input = owned_input(conn, run, input_id)?;
        begin_deferred_attempt_in_transaction(conn, &input, method, reason)
    })
}

fn begin_deferred_attempt_in_transaction(
    conn: &Connection,
    input: &InputOperation,
    method: DeliveryMethod,
    reason: Option<&str>,
) -> Result<InputOperation, CafleetError> {
    require(
        input.state == InputState::Ready && input.deferred_at.is_some(),
        "member_input_operations.state",
        "a deferred attempt starts from its queued receipt",
    )?;
    update_input(
        conn,
        input.input_id,
        "UPDATE member_input_operations SET state='in_progress',updated_at=?1,delivery_method=?2,delivery_reason=?3 WHERE input_id=?4 AND state='ready'",
        params![now_stamp(), method.as_str(), reason, input.input_id],
        CAS_FAILED,
    )
}

/// Whether an ordinary attempt of the run, deferred or immediate, may have written bytes and
/// awaits reconciliation, which stops automatic ordinary dispatch until it settles.
pub(crate) fn has_unresolved_ordinary_attempt(
    conn: &Connection,
    run_id: i64,
) -> Result<bool, CafleetError> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM member_input_operations WHERE run_id=?1 AND kind IN ('prompt','exec') AND state IN ('in_progress','uncertain'))",
        [run_id],
        |row| row.get(0),
    )?)
}

/// Returns a reserved immediate request that wrote zero bytes to the queue, clearing its unexecuted
/// selection and recording why it was deferred.
pub(crate) fn requeue_zero_byte_immediate(
    conn: &mut Connection,
    owner: &RunOwner,
    prior: &InputOperation,
    defer_reason: &str,
) -> Result<InputOperation, CafleetError> {
    owned_transaction(conn, owner, |conn, run| {
        let input = owned_input(conn, run, prior.input_id)?;
        require(
            input == *prior && input.state == InputState::InProgress && input.deferred_at.is_none(),
            "member_input_operations.state",
            "the pinned immediate ordinary attempt must remain unchanged before requeue",
        )?;
        let now = now_stamp();
        update_input(
            conn,
            input.input_id,
            "UPDATE member_input_operations SET state='ready',updated_at=?1,delivery_method=NULL,delivery_reason=NULL,deferred_at=?1,defer_reason=?2 WHERE input_id=?3 AND state='in_progress'",
            params![now, defer_reason, input.input_id],
            CAS_FAILED,
        )
    })
}

pub(crate) type UnpublishedDeliveryResult = (i64, &'static str, Option<StopCause>);

pub(crate) struct FirstDeliveryResult {
    pub(crate) delivery: DeliveryProjection,
    pub(crate) stage: &'static str,
    pub(crate) cause: Option<StopCause>,
}

pub(crate) fn first_delivery_result(
    input: &InputOperation,
    stage: Option<&'static str>,
) -> Result<Option<FirstDeliveryResult>, CafleetError> {
    validate_input_fields(input)?;
    let method = input.delivery_method;
    let reason = input.delivery_reason.clone();
    let observed_stage = stage.unwrap_or("unknown");
    let (status, stage) = if input.stop_cause.is_some() {
        require(
            method.is_some(),
            "delivery_method",
            "a stopped attempt retains its selection",
        )?;
        (DeliveryStatus::Uncertain, observed_stage)
    } else if input.deferred_at.is_none() || input.state == InputState::Ready {
        return Ok(None);
    } else {
        match (input.state, input.disposition, method) {
            (InputState::Settled, Some(InputDisposition::NotSubmitted), None) => {
                if reason.is_none() {
                    require(
                        input
                            .evidence_ref
                            .as_ref()
                            .is_some_and(|evidence| !evidence.trim().is_empty()),
                        "evidence_ref",
                        "an explicitly cancelled queue entry requires reconciliation evidence",
                    )?;
                    return Ok(None);
                }
                require(
                    input.evidence_ref.is_none(),
                    "evidence_ref",
                    "automatic cancellation has a delivery reason",
                )?;
                (DeliveryStatus::NotSubmitted, "zero_bytes")
            }
            (InputState::Accepted, _, _)
            | (InputState::Settled, Some(InputDisposition::Submitted), _) => {
                (DeliveryStatus::Submitted, "submitted")
            }
            (InputState::Settled, Some(InputDisposition::NotSubmitted), Some(_)) => {
                (DeliveryStatus::NotSubmitted, observed_stage)
            }
            _ => (DeliveryStatus::Uncertain, observed_stage),
        }
    };
    Ok(Some(FirstDeliveryResult {
        delivery: DeliveryProjection {
            status,
            method,
            reason,
        },
        stage,
        cause: input.stop_cause,
    }))
}

pub(crate) fn unpublished_delivery_results(
    conn: &Connection,
    run_id: i64,
) -> Result<Vec<UnpublishedDeliveryResult>, CafleetError> {
    let mut statement = conn.prepare(
        "SELECT input.input_id
         FROM member_input_operations AS input
         WHERE input.run_id=?1 AND input.kind IN ('prompt','exec')
           AND (input.deferred_at IS NOT NULL OR input.stop_cause IS NOT NULL)
           AND NOT EXISTS (
               SELECT 1 FROM member_runtime_events AS event
               WHERE event.run_id=input.run_id AND event.kind='input_delivery_result'
                 AND json_extract(event.payload_json,'$.input_id')=input.input_id
           )
         ORDER BY input.input_id",
    )?;
    let ids = statement
        .query_map([run_id], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut results = Vec::new();
    for input_id in ids {
        let input = get_input(conn, input_id)?;
        if let Some(result) = first_delivery_result(&input, None)? {
            results.push((input_id, result.stage, result.cause));
        }
    }
    Ok(results)
}

/// Settles every queued receipt of a run whose runner was lost, after ownership fencing has
/// established that its in-memory payload and writer are gone.
pub(crate) fn settle_lost_deferred(
    conn: &mut Connection,
    owner: &RunOwner,
) -> Result<(), CafleetError> {
    owned_transaction(conn, owner, settle_lost_deferred_in_transaction)
}

/// `settle_lost_deferred` inside a caller's transaction that already holds the run's reconciler
/// ownership.
pub(crate) fn settle_lost_deferred_in_transaction(
    conn: &Connection,
    run: &RunRecord,
) -> Result<(), CafleetError> {
    require(
        run.owner_kind == OwnerKind::Reconciler,
        "owner_kind",
        "lost queued input settles under reconciler ownership",
    )?;
    conn.execute(
        "UPDATE member_input_operations SET state='settled',disposition='not_submitted',updated_at=?1,delivery_method=NULL,delivery_reason='runner_lost' WHERE run_id=?2 AND state='ready' AND deferred_at IS NOT NULL",
        params![now_stamp(), run.run_id],
    )?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn settle_zero_byte_deferred(
    conn: &mut Connection,
    owner: &RunOwner,
    input_id: i64,
    expected: InputState,
    reason: &str,
) -> Result<InputOperation, CafleetError> {
    owned_transaction(conn, owner, |conn, run| {
        let input = owned_input(conn, run, input_id)?;
        settle_zero_byte_deferred_in_transaction(conn, &input, expected, reason)
    })
}

fn settle_zero_byte_deferred_in_transaction(
    conn: &Connection,
    input: &InputOperation,
    expected: InputState,
    reason: &str,
) -> Result<InputOperation, CafleetError> {
    require(
        matches!(expected, InputState::Ready | InputState::InProgress),
        "member_input_operations.state",
        "only a zero-byte deferred input is cancelled",
    )?;
    require(
        input.state == expected && input.deferred_at.is_some(),
        "member_input_operations.state",
        "deferred input state changed",
    )?;
    update_input(
        conn,
        input.input_id,
        "UPDATE member_input_operations SET state='settled',disposition='not_submitted',updated_at=?1,delivery_method=NULL,delivery_reason=?2 WHERE input_id=?3 AND state=?4",
        params![now_stamp(), reason, input.input_id, expected.as_str()],
        CAS_FAILED,
    )
}

const INPUT_BY_ID: &str = "SELECT * FROM member_input_operations WHERE input_id=?1";

fn read_input(
    statement: &mut rusqlite::Statement<'_>,
    input_id: i64,
) -> Result<InputOperation, CafleetError> {
    statement
        .query_row([input_id], map_input)
        .optional()?
        .ok_or_else(|| CafleetError::App(format!("Input {input_id} not found")))
}

pub(crate) fn get_input(conn: &Connection, input_id: i64) -> Result<InputOperation, CafleetError> {
    let input = read_input(&mut conn.prepare(INPUT_BY_ID)?, input_id)?;
    validate_input(conn, input, None)
}

pub(crate) fn first_changed_queued_input(
    tx: &rusqlite::Transaction<'_>,
    input_ids: impl ExactSizeIterator<Item = i64>,
) -> Result<Option<(i64, InputState)>, CafleetError> {
    if input_ids.len() == 0 {
        return Ok(None);
    }
    let mut statement = tx.prepare(INPUT_BY_ID)?;
    let mut parents = HashSet::new();
    let mut first_changed = None;
    for input_id in input_ids {
        let input = read_input(&mut statement, input_id)?;
        if parents.insert(input.run_id) {
            get_run(tx, input.run_id)?;
        }
        validate_input_fields(&input)?;
        if first_changed.is_none() && input.state != InputState::Ready {
            first_changed = Some((input_id, input.state));
        }
    }
    Ok(first_changed)
}

pub(crate) fn find_input(
    conn: &Connection,
    run_id: i64,
    key: &str,
) -> Result<Option<InputOperation>, CafleetError> {
    find_input_by_key(conn, run_id, key, None)
}

fn find_input_by_key(
    conn: &Connection,
    run_id: i64,
    key: &str,
    validated_run: Option<&RunRecord>,
) -> Result<Option<InputOperation>, CafleetError> {
    let input = conn
        .query_row(
            "SELECT * FROM member_input_operations WHERE run_id=?1 AND operation_key=?2",
            params![run_id, key],
            map_input,
        )
        .optional()?;
    input
        .map(|input| validate_input(conn, input, validated_run))
        .transpose()
}

pub(crate) fn first_uncertain_ordinary_input(
    conn: &Connection,
    run_id: i64,
) -> Result<Option<i64>, CafleetError> {
    Ok(conn.query_row(
        "SELECT MIN(input_id) FROM member_input_operations
         WHERE run_id=?1 AND state='uncertain' AND kind IN ('prompt','exec')",
        [run_id],
        |row| row.get(0),
    )?)
}

pub(crate) enum InputReservation {
    Inserted(InputOperation),
    Existing(InputOperation),
}

pub(crate) fn reserve_input_with_provenance(
    conn: &mut Connection,
    owner: &RunOwner,
    new: &NewInput,
    reservation: NewReservation<'_>,
) -> Result<InputReservation, CafleetError> {
    nonblank(&new.operation_key, "operation_key")?;
    hex(&new.payload_digest, 64, "payload_digest")?;
    owned_transaction(conn, owner, |conn, run| {
        if let Some(input) = find_input_by_key(conn, run.run_id, &new.operation_key, Some(run))? {
            require(
                input.payload_digest == new.payload_digest && input.kind == new.kind,
                "operation_key",
                "conflicting operation key reuse",
            )?;
            return Ok(InputReservation::Existing(input));
        }
        require(
            run.status == RunStatus::Running && historical_ownership(conn, run)?.is_none(),
            "member_runs.status",
            "new input requires an active running member",
        )?;
        require_capacity(conn, run.run_id)?;
        let now = now_stamp();
        let selection = reservation.selection;
        let deferred = reservation
            .defer_reason
            .map(|reason| (now.as_str(), reason));
        require(
            selection.is_none() || deferred.is_none(),
            "delivery_method",
            "a queued input selects its method when its attempt starts",
        )?;
        conn.execute(
            "INSERT INTO member_input_operations(run_id,operation_key,kind,payload_digest,state,created_at,updated_at,delivery_method,delivery_reason,deferred_at,defer_reason)
             VALUES(?1,?2,?3,?4,?5,?6,?6,?7,?8,?9,?10)",
            params![run.run_id,new.operation_key,new.kind.as_str(),new.payload_digest,
                if deferred.is_some() { "ready" } else { "in_progress" },now,
                selection.map(|(method, _)| method.as_str()),selection.and_then(|(_, reason)| reason),
                deferred.map(|(at, _)| at),deferred.map(|(_, reason)| reason)],
        )?;
        get_input(conn, conn.last_insert_rowid()).map(InputReservation::Inserted)
    })
}

fn owned_input(
    conn: &Connection,
    run: &RunRecord,
    input_id: i64,
) -> Result<InputOperation, CafleetError> {
    let input = read_input(&mut conn.prepare(INPUT_BY_ID)?, input_id)?;
    let input = validate_input(conn, input, Some(run))?;
    require(
        input.run_id == run.run_id,
        "input_id",
        "input belongs to another run",
    )?;
    Ok(input)
}

pub(crate) fn record_input_state(
    conn: &mut Connection,
    owner: &RunOwner,
    input_id: i64,
    expected: InputState,
    next: InputState,
) -> Result<InputOperation, CafleetError> {
    require(
        matches!(
            (expected, next),
            (
                InputState::InProgress,
                InputState::Ready | InputState::Accepted
            )
        ),
        "member_input_operations.state",
        "invalid input transition",
    )?;
    owned_transaction(conn, owner, |conn, run| {
        let input = owned_input(conn, run, input_id)?;
        record_input_state_in_transaction(conn, &input, expected, next)
    })
}

fn record_input_state_in_transaction(
    conn: &Connection,
    input: &InputOperation,
    expected: InputState,
    next: InputState,
) -> Result<InputOperation, CafleetError> {
    require(
        input.state == expected,
        "member_input_operations.state",
        "input state changed",
    )?;
    let sql = if next == InputState::Ready {
        "UPDATE member_input_operations SET state=?1,updated_at=?2,delivery_method=NULL,delivery_reason=NULL WHERE input_id=?3 AND state=?4"
    } else {
        "UPDATE member_input_operations SET state=?1,updated_at=?2 WHERE input_id=?3 AND state=?4"
    };
    update_input(
        conn,
        input.input_id,
        sql,
        params![
            next.as_str(),
            now_stamp(),
            input.input_id,
            expected.as_str()
        ],
        CAS_FAILED,
    )
}

const CAS_FAILED: &str = "input CAS failed";

/// Applies one compare-and-set `UPDATE` to an input row and returns the updated input.
fn update_input(
    conn: &Connection,
    input_id: i64,
    sql: &str,
    params: impl rusqlite::Params,
    failure: &str,
) -> Result<InputOperation, CafleetError> {
    let changed = conn.execute(sql, params)?;
    require(changed == 1, "member_input_operations.state", failure)?;
    get_input(conn, input_id)
}

pub(crate) fn record_input_uncertain(
    conn: &mut Connection,
    owner: &RunOwner,
    input_id: i64,
    cause: StopCause,
) -> Result<InputOperation, CafleetError> {
    owned_transaction(conn, owner, |conn, run| {
        let input = owned_input(conn, run, input_id)?;
        require(
            input.state == InputState::InProgress,
            "member_input_operations.state",
            "input state changed",
        )?;
        update_input(
            conn,
            input_id,
            "UPDATE member_input_operations SET state='uncertain',updated_at=?1,stop_cause=?2 WHERE input_id=?3 AND state='in_progress'",
            params![now_stamp(), cause.as_str(), input_id],
            CAS_FAILED,
        )
    })
}

/// Settles `input_id` of `run`, whose ownership the caller's transaction has validated.
pub(super) fn settle_input_in_transaction(
    conn: &Connection,
    run: &RunRecord,
    input_id: i64,
    expected: InputState,
    disposition: InputDisposition,
    evidence_ref: &str,
) -> Result<InputOperation, CafleetError> {
    nonblank(evidence_ref, "evidence_ref")?;
    require(
        expected != InputState::Settled,
        "state",
        "settled operations retain their disposition",
    )?;
    let input = owned_input(conn, run, input_id)?;
    require(
        input.state == expected,
        "member_input_operations.state",
        "input state changed",
    )?;
    if needs_submitted_result(&input, disposition) {
        require(
            submitted_result_committed(conn, &input)?,
            "input_id",
            "the first submitted delivery result must be committed before reconciliation",
        )?;
    }
    settle(conn, input_id, expected, disposition, Some(evidence_ref))
}

pub(crate) fn needs_submitted_result(
    input: &InputOperation,
    disposition: InputDisposition,
) -> bool {
    input.deferred_at.is_some()
        && input.state == InputState::Accepted
        && disposition != InputDisposition::Submitted
}

fn settle(
    conn: &Connection,
    input_id: i64,
    expected: InputState,
    disposition: InputDisposition,
    evidence_ref: Option<&str>,
) -> Result<InputOperation, CafleetError> {
    update_input(
        conn,
        input_id,
        "UPDATE member_input_operations SET state='settled',disposition=?1,evidence_ref=?2,updated_at=?3
         WHERE input_id=?4 AND state=?5",
        params![disposition.as_str(),evidence_ref,now_stamp(),input_id,expected.as_str()],
        "settlement CAS failed",
    )
}

pub(crate) const UNRESOLVED_INPUT: &str = "(state IN ('in_progress','accepted','uncertain') OR (state='ready' AND deferred_at IS NOT NULL))";

pub(super) fn require_capacity(conn: &Connection, run_id: i64) -> Result<(), CafleetError> {
    let unresolved: i64 = conn.query_row(
        &format!(
            "SELECT COUNT(*) FROM member_input_operations WHERE run_id=?1 AND {UNRESOLVED_INPUT}"
        ),
        [run_id],
        |row| row.get(0),
    )?;
    require(
        unresolved < 4096,
        "member_input_operations",
        "unresolved input limit reached",
    )?;
    Ok(())
}

/// Settles `expected_input` at its current state inside the caller's ownership transaction.
pub(crate) fn settle_owned_input_in_transaction(
    conn: &Connection,
    owner: &RunOwner,
    expected_input: &InputOperation,
    disposition: InputDisposition,
    evidence_ref: &str,
) -> Result<InputOperation, CafleetError> {
    require(
        !conn.is_autocommit(),
        "transaction",
        "input settlement requires an active ownership transaction",
    )?;
    let run = validate_owner(conn, owner)?;
    require(
        owned_input(conn, &run, expected_input.input_id)? == *expected_input,
        "input_id",
        "the pinned input must remain unchanged before reconciliation",
    )?;
    settle_input_in_transaction(
        conn,
        &run,
        expected_input.input_id,
        expected_input.state,
        disposition,
        evidence_ref,
    )
}

#[cfg(test)]
mod tests {
    use crate::broker::runtime as storage;
    use crate::broker::runtime::test_support::*;
    use crate::broker::runtime::*;
    use rusqlite::params;

    #[test]
    fn input_payload_digest_hashes_the_key_sorted_payload() {
        use crate::runtime::SubmitInput;
        let literal = "say \"hi\" λ";
        let prompt = SubmitInput {
            operation_key: "prompt:7".into(),
            input_kind: InputKind::Prompt,
            literal: literal.into(),
        };
        let exec = SubmitInput {
            operation_key: "exec:7".into(),
            input_kind: InputKind::Exec,
            literal: literal.into(),
        };
        let quoted = serde_json::to_string(literal).unwrap();
        let expected = |kind: &str| {
            crate::digest::sha256_hex(
                format!("{{\"kind\":\"{kind}\",\"literal\":{quoted},\"run_id\":7}}").as_bytes(),
            )
        };
        assert_eq!(input_payload_digest(7, &prompt), expected("prompt"));
        assert_eq!(input_payload_digest(7, &exec), expected("exec"));
    }

    #[test]
    fn operation_key_rejects_a_changed_digest_or_kind() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        fixture.input(&owner, "same-key", InputKind::Prompt);
        for changed in ["digest", "kind"] {
            let mut request = NewInput {
                operation_key: "same-key".into(),
                kind: InputKind::Prompt,
                payload_digest: "d".repeat(64),
            };
            match changed {
                "digest" => request.payload_digest = "e".repeat(64),
                "kind" => request.kind = InputKind::Exec,
                _ => unreachable!(),
            }
            let before = durable_state(&fixture.conn);
            assert!(
                reserve_input(&mut fixture.conn, &owner, &request).is_err(),
                "{changed}"
            );
            assert_eq!(durable_state(&fixture.conn), before, "{changed}");
        }
    }

    #[test]
    fn deferred_reconciliation_preserves_the_original_stop_for_replay() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let prior = fixture.input(&owner, "fallback", InputKind::Exec);
        let id = prior.input_id;
        let conn = &mut fixture.conn;
        requeue_zero_byte_immediate(conn, &owner, &prior, "interaction_open").unwrap();
        let reason = Some("submission_plan_unavailable");
        let method = DeliveryMethod::Fallback;
        begin_deferred_attempt(conn, &owner, id, method, reason).unwrap();
        record_input_uncertain(conn, &owner, id, StopCause::ShortWrite).unwrap();
        let mut reconcile = |state, evidence: &str| {
            settle_input(
                conn,
                &owner,
                id,
                state,
                InputDisposition::NotSubmitted,
                evidence,
            )
        };
        assert!(reconcile(InputState::InProgress, "stale").is_err());
        let settled = reconcile(InputState::Uncertain, "audit:pane").unwrap();
        assert!(reconcile(InputState::Uncertain, "changed").is_err());

        let reader = fixture.reopen();
        let input = get_input(&reader, id).unwrap();
        assert_eq!(input, settled);
        assert_eq!(input.evidence_ref.as_deref(), Some("audit:pane"));
        assert_eq!(input.stop_cause, Some(StopCause::ShortWrite));
        assert_eq!(
            input.delivery(),
            projection(DeliveryStatus::NotSubmitted, Some(method), reason)
        );
        assert_eq!(
            unpublished_delivery_results(&reader, owner.run_id).unwrap(),
            [(id, "unknown", Some(StopCause::ShortWrite))]
        );
    }

    #[test]
    fn settled_receipt_history_can_exceed_the_unresolved_cache_bound() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        fixture.conn.execute("WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<4095) INSERT INTO member_input_operations(run_id,operation_key,kind,payload_digest,state,created_at,updated_at,disposition,evidence_ref) SELECT ?1,'settled:'||x,'prompt',?2,'settled',?3,?3,'not_submitted','audit:zero-byte' FROM n",params![owner.run_id,"d".repeat(64),NOW]).unwrap();
        let input = fixture.input(&owner, "settled:4096", InputKind::Prompt);
        settle_input(
            &mut fixture.conn,
            &owner,
            input.input_id,
            InputState::InProgress,
            InputDisposition::NotSubmitted,
            "audit:zero-byte",
        )
        .unwrap();
        assert_eq!(rows(&fixture.conn, "member_input_operations").len(), 4097);
        assert!(
            storage::find_input(&fixture.reopen(), owner.run_id, "settled:0")
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn uncertainty_requires_the_owning_run_and_preserves_the_first_cause() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let other = fixture.second_owner();
        let input = fixture.input(&owner, "one", InputKind::Prompt);
        let id = input.input_id;
        let conn = &mut fixture.conn;
        assert!(record_input_uncertain(conn, &other, id, StopCause::ShortWrite).is_err());
        assert_eq!(get_input(conn, id).unwrap(), input);
        let first = record_input_uncertain(conn, &owner, id, StopCause::WriteFailed).unwrap();
        assert!(record_input_uncertain(conn, &owner, id, StopCause::ShortWrite).is_err());
        assert_eq!(first.stop_cause, Some(StopCause::WriteFailed));
        assert_eq!(get_input(&fixture.reopen(), id).unwrap(), first);
    }

    #[test]
    fn ready_inputs_distinguish_held_from_queued_and_reject_a_selected_method() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let id = fixture.input(&owner, "held", InputKind::Prompt).input_id;
        let held = record_input_state(
            &mut fixture.conn,
            &owner,
            id,
            InputState::InProgress,
            InputState::Ready,
        )
        .unwrap();
        assert_eq!(
            held.delivery(),
            projection(DeliveryStatus::Held, None, Some("zero_bytes_ready"))
        );
        let prior = fixture.input(&owner, "queue", InputKind::Prompt);
        let id = prior.input_id;
        let reason = "interaction_open";
        let queued =
            requeue_zero_byte_immediate(&mut fixture.conn, &owner, &prior, reason).unwrap();
        assert_eq!(
            queued.delivery(),
            projection(DeliveryStatus::Queued, None, Some(reason))
        );
        fixture
            .conn
            .execute(
                "UPDATE member_input_operations SET delivery_method='profile' WHERE input_id=?1",
                [id],
            )
            .unwrap();
        assert!(get_input(&fixture.conn, id).is_err());
    }

    #[test]
    fn blockers_and_unpublished_results_are_scoped_to_the_run() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let other = fixture.second_owner();
        let foreign = fixture.stopped(&other, "shared", InputKind::Prompt);
        let accepted = fixture.input(&owner, "ordinary", InputKind::Prompt);
        record_input_state(
            &mut fixture.conn,
            &owner,
            accepted.input_id,
            InputState::InProgress,
            InputState::Accepted,
        )
        .unwrap();
        let first = fixture.stopped(&owner, "shared", InputKind::Exec);
        let second = fixture.stopped(&owner, "next", InputKind::Prompt);
        let blocker =
            |conn: &Connection| first_uncertain_ordinary_input(conn, owner.run_id).unwrap();
        assert_eq!(blocker(&fixture.conn), Some(first));
        fixture.reconcile_submitted(&owner, first);
        assert_eq!(blocker(&fixture.conn), Some(second));
        let cause = Some(StopCause::WriteFailed);
        persist_result(
            &mut fixture.conn,
            &fixture.run,
            1,
            input_delivery_result_cause(first, "unknown", cause),
        );
        let reader = fixture.reopen();
        for (run, id) in [(owner.run_id, second), (other.run_id, foreign)] {
            assert_eq!(
                unpublished_delivery_results(&reader, run).unwrap(),
                [(id, "unknown", cause)],
                "run {run}"
            );
        }
    }
}
