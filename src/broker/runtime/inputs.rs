use crate::broker::runtime::*;
use crate::time::now_stamp;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;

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
) -> Result<InputOperation, CafleetError> {
    get_run(conn, input.run_id)?;
    require(
        input.stop_cause.is_none()
            || matches!(input.state, InputState::Uncertain | InputState::Settled),
        "member_input_operations.stop_cause",
        "a stop cause requires an uncertain or settled input",
    )?;
    delivery_projection(&input)?;
    Ok(input)
}

pub(crate) fn input_payload_digest(run_id: i64, input: &crate::runtime::SubmitInput) -> String {
    let payload = json!({"run_id":run_id,"kind":input.input_kind.as_str(),"literal":input.literal});
    crate::digest::sha256_hex(crate::digest::canonical_json(&payload).as_bytes())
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
    input_id: i64,
    defer_reason: &str,
) -> Result<InputOperation, CafleetError> {
    owned_transaction(conn, owner, |conn, run| {
        let input = owned_input(conn, run, input_id)?;
        require(
            input.state == InputState::InProgress && input.deferred_at.is_none(),
            "member_input_operations.state",
            "only an immediate ordinary attempt returns to the queue",
        )?;
        let now = now_stamp();
        update_input(
            conn,
            input_id,
            "UPDATE member_input_operations SET state='ready',updated_at=?1,delivery_method=NULL,delivery_reason=NULL,deferred_at=?1,defer_reason=?2 WHERE input_id=?3 AND state='in_progress'",
            params![now, defer_reason, input_id],
            CAS_FAILED,
        )
    })
}

pub(crate) type UnpublishedDeliveryResult = (i64, &'static str, Option<StopCause>);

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
        if input.deferred_at.is_none() && input.stop_cause.is_some() {
            results.push((input_id, "unknown", input.stop_cause));
            continue;
        }
        let delivery = input.delivery();
        let stage = match delivery.status {
            DeliveryStatus::Submitted => "submitted",
            DeliveryStatus::NotSubmitted => "zero_bytes",
            DeliveryStatus::Uncertain => "unknown",
            DeliveryStatus::Queued | DeliveryStatus::Held | DeliveryStatus::NotApplicable => {
                continue;
            }
        };
        let stop_cause = input
            .stop_cause
            .filter(|_| delivery.status == DeliveryStatus::Uncertain);
        results.push((input_id, stage, stop_cause));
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

pub(crate) fn get_input(conn: &Connection, input_id: i64) -> Result<InputOperation, CafleetError> {
    let input = conn
        .query_row(
            "SELECT * FROM member_input_operations WHERE input_id=?1",
            [input_id],
            map_input,
        )
        .optional()?
        .ok_or_else(|| CafleetError::App(format!("Input {input_id} not found")))?;
    validate_input(conn, input)
}

pub(crate) fn find_input(
    conn: &Connection,
    run_id: i64,
    key: &str,
) -> Result<Option<InputOperation>, CafleetError> {
    let input = conn
        .query_row(
            "SELECT * FROM member_input_operations WHERE run_id=?1 AND operation_key=?2",
            params![run_id, key],
            map_input,
        )
        .optional()?;
    input.map(|input| validate_input(conn, input)).transpose()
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
        if let Some(input) = find_input(conn, run.run_id, &new.operation_key)? {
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
    let input = get_input(conn, input_id)?;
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
    settle(conn, input_id, expected, disposition, Some(evidence_ref))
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

/// `Consume`, reserved for a confirmed whole-body preview, also completes a pending message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewStamp {
    Notify,
    Consume,
}

impl PreviewStamp {
    fn statement(self) -> &'static str {
        match self {
            PreviewStamp::Notify => {
                "UPDATE messages SET notified_at=?1, preview_parked_until=NULL WHERE message_id=?2 AND notified_at IS NULL"
            }
            PreviewStamp::Consume => {
                "UPDATE messages SET notified_at=?1, preview_parked_until=NULL,
                        status_state=CASE WHEN status_state='input_required' THEN 'completed' ELSE status_state END,
                        status_timestamp=CASE WHEN status_state='input_required' THEN ?1 ELSE status_timestamp END
                  WHERE message_id=?2 AND notified_at IS NULL"
            }
        }
    }
}

/// Stamps the message of a preview the run's sweep delivered, under the run's ownership; an
/// already stamped message stays unchanged.
pub(crate) fn stamp_preview(
    conn: &mut Connection,
    owner: &RunOwner,
    message_id: i64,
    stamp: PreviewStamp,
) -> Result<(), CafleetError> {
    owned_transaction(conn, owner, |conn, run| {
        let message = crate::broker::messaging::get_message(conn, message_id)?;
        require(
            message.to_member_id == run.member_id,
            "message_id",
            "preview recipient changed",
        )?;
        conn.execute(stamp.statement(), params![now_stamp(), message_id])?;
        Ok(())
    })
}

/// Parks a typed preview for late submission until `until`; `false` when the message is
/// already notified or no longer `input_required`.
pub(crate) fn park_preview(
    conn: &Connection,
    message_id: i64,
    until: &str,
) -> Result<bool, CafleetError> {
    let parked = conn.execute(
        "UPDATE messages SET preview_parked_until=?2 WHERE message_id=?1 AND notified_at IS NULL AND status_state='input_required'",
        params![message_id, until],
    )?;
    Ok(parked == 1)
}

pub(crate) fn park_member_preview(
    conn: &Connection,
    reservation: &PreviewReservation,
) -> Result<bool, CafleetError> {
    let parked = conn.execute(
        "UPDATE messages SET preview_parked_until=?3
          WHERE message_id=?1 AND preview_typings=?2 AND preview_parked_until IS NULL
            AND notified_at IS NULL AND status_state='input_required'",
        params![
            reservation.message_id,
            reservation.typings,
            reservation.parked_until
        ],
    )?;
    Ok(parked == 1)
}

/// Counts one typing of a preview immediately before its first literal byte, returning the
/// count it reaches. Only pending, unnotified previews below the typing limit and without
/// an active park are eligible.
pub(crate) fn count_preview_typing(
    conn: &Connection,
    message_id: i64,
    now: &str,
) -> Result<Option<u8>, CafleetError> {
    let counted = conn
        .query_row(
            "UPDATE messages SET preview_typings=preview_typings+1 WHERE message_id=?1 AND status_state='input_required' AND preview_typings<2 AND notified_at IS NULL AND (preview_parked_until IS NULL OR preview_parked_until<=?2) RETURNING preview_typings",
            params![message_id, now],
            |row| row.get::<_, u8>(0),
        )
        .optional()?;
    Ok(counted)
}

/// Releases the reserved count after a proven zero-byte attempt, under the pane input lock.
pub(crate) fn release_preview_typing(
    conn: &Connection,
    message_id: i64,
    reserved: u8,
) -> Result<(), CafleetError> {
    let released = conn.execute(
        "UPDATE messages SET preview_typings=preview_typings-1 WHERE message_id=?1 AND preview_typings=?2 AND preview_typings>0",
        params![message_id, reserved],
    )?;
    require(
        released == 1,
        "preview_typings",
        "the reserved preview typing count changed under the pane input lock",
    )
}

/// How many times a preview has been typed.
pub(crate) fn preview_typings(conn: &Connection, message_id: i64) -> Result<u8, CafleetError> {
    Ok(conn.query_row(
        "SELECT preview_typings FROM messages WHERE message_id=?1",
        params![message_id],
        |row| row.get(0),
    )?)
}

/// Ends a preview's late-submission park.
#[cfg(test)]
pub(crate) fn clear_preview_park(conn: &Connection, message_id: i64) -> Result<(), CafleetError> {
    conn.execute(
        "UPDATE messages SET preview_parked_until=NULL WHERE message_id=?1",
        params![message_id],
    )?;
    Ok(())
}

/// The end of a preview's late-submission park, or `None` when it is not parked.
pub(crate) fn preview_parked_until(
    conn: &Connection,
    message_id: i64,
) -> Result<Option<String>, CafleetError> {
    Ok(conn.query_row(
        "SELECT preview_parked_until FROM messages WHERE message_id=?1",
        params![message_id],
        |row| row.get(0),
    )?)
}

/// Stamps a Director preview's `notified_at`; `false` when the column was already set.
pub(crate) fn stamp_director_preview(
    conn: &mut Connection,
    owner: &RunOwner,
    message_id: i64,
    stamp: PreviewStamp,
) -> Result<bool, CafleetError> {
    owned_transaction(conn, owner, |conn, run| {
        let message = crate::broker::messaging::get_message(conn, message_id)?;
        require(
            message.to_member_id == run.director_member_id,
            "message_id",
            "director preview recipient changed",
        )?;
        let stamped = conn.execute(stamp.statement(), params![now_stamp(), message_id])?;
        Ok(stamped == 1)
    })
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PreviewReservation {
    pub(crate) message_id: i64,
    pub(crate) typings: u8,
    pub(crate) parked_until: String,
}

pub(crate) enum PreviewSettlement {
    ClearPending,
    StampPending { stamp: PreviewStamp },
    CompletedOnly,
}

impl PreviewReservation {
    pub(crate) fn settle_member(
        &self,
        conn: &mut Connection,
        owner: &RunOwner,
        settlement: PreviewSettlement,
    ) -> Result<Option<crate::broker::MessageStatus>, CafleetError> {
        self.settle_for(conn, owner, settlement, &mut None, false)
    }

    pub(crate) fn status(
        &self,
        conn: &Connection,
    ) -> Result<Option<crate::broker::MessageStatus>, CafleetError> {
        Ok(conn
            .query_row(
                "SELECT status_state FROM messages
             WHERE message_id=?1 AND preview_typings=?2 AND preview_parked_until=?3
               AND (status_state='completed' OR notified_at IS NULL)",
                params![self.message_id, self.typings, self.parked_until],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub(crate) fn settle(
        &self,
        conn: &mut Connection,
        owner: &RunOwner,
        settlement: PreviewSettlement,
        observed_status: &mut Option<crate::broker::MessageStatus>,
    ) -> Result<Option<crate::broker::MessageStatus>, CafleetError> {
        self.settle_for(conn, owner, settlement, observed_status, true)
    }

    fn settle_for(
        &self,
        conn: &mut Connection,
        owner: &RunOwner,
        settlement: PreviewSettlement,
        observed_status: &mut Option<crate::broker::MessageStatus>,
        director: bool,
    ) -> Result<Option<crate::broker::MessageStatus>, CafleetError> {
        use crate::broker::MessageStatus;

        owned_transaction(conn, owner, |conn, run| {
            let (recipient, status): (i64, Option<MessageStatus>) = conn
                .query_row(
                    "SELECT to_member_id,
                            CASE WHEN preview_typings=?2 AND preview_parked_until=?3
                                      AND (status_state='completed' OR notified_at IS NULL)
                                 THEN status_state END
                     FROM messages WHERE message_id=?1",
                    params![self.message_id, self.typings, self.parked_until],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
                .ok_or_else(|| {
                    CafleetError::App(format!("Message {} not found", self.message_id))
                })?;
            require(
                recipient
                    == if director {
                        run.director_member_id
                    } else {
                        run.member_id
                    },
                "message_id",
                "preview recipient changed",
            )?;
            *observed_status = status;
            let Some(status) = status else {
                return Ok(None);
            };
            if matches!(settlement, PreviewSettlement::CompletedOnly)
                && status == MessageStatus::InputRequired
            {
                return Ok(None);
            }
            let changed = if let PreviewSettlement::StampPending { stamp } = settlement
                && status == MessageStatus::InputRequired
            {
                let consumed = match stamp {
                    PreviewStamp::Notify => "",
                    PreviewStamp::Consume => ", status_state='completed', status_timestamp=?4",
                };
                conn.execute(
                    &format!(
                        "UPDATE messages SET notified_at=?4, preview_parked_until=NULL{consumed}
                         WHERE message_id=?1 AND preview_typings=?2 AND preview_parked_until=?3
                           AND status_state='input_required' AND notified_at IS NULL"
                    ),
                    params![
                        self.message_id,
                        self.typings,
                        self.parked_until,
                        now_stamp()
                    ],
                )?
            } else {
                conn.execute(
                    "UPDATE messages SET preview_parked_until=NULL
                     WHERE message_id=?1 AND preview_typings=?2 AND preview_parked_until=?3
                       AND (status_state='completed' OR notified_at IS NULL)",
                    params![self.message_id, self.typings, self.parked_until],
                )?
            };
            require(
                changed == 1,
                "preview_parked_until",
                "matching preview reservation was not settled",
            )?;
            Ok(Some(status))
        })
    }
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
    fn receipt_key_digest_and_settled_disposition_survive_reconnection() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let input = fixture.input(&owner, "prompt:one", InputKind::Prompt);
        assert_eq!(input.state, InputState::InProgress);
        let request = NewInput {
            operation_key: "prompt:one".into(),
            kind: InputKind::Prompt,
            payload_digest: "d".repeat(64),
        };
        let mut other = fixture.reopen();
        assert_eq!(
            crate::broker::runtime::test_support::reserve_input(&mut other, &owner, &request)
                .unwrap()
                .input_id,
            input.input_id
        );
        let settled = crate::broker::runtime::test_support::settle_input(
            &mut other,
            &owner,
            input.input_id,
            InputState::InProgress,
            InputDisposition::NotSubmitted,
            "audit:zero-byte-confirmation",
        )
        .unwrap();
        assert_eq!(settled.state, InputState::Settled);
        let retry = crate::broker::runtime::test_support::reserve_input(
            &mut fixture.conn,
            &owner,
            &request,
        )
        .unwrap();
        assert_eq!(retry.input_id, input.input_id);
        assert_eq!(retry.disposition, Some(InputDisposition::NotSubmitted));
        assert_eq!(rows(&fixture.conn, "member_input_operations").len(), 1);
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
                crate::broker::runtime::test_support::reserve_input(
                    &mut fixture.conn,
                    &owner,
                    &request
                )
                .is_err(),
                "{changed}"
            );
            assert_eq!(durable_state(&fixture.conn), before);
        }
    }

    #[test]
    fn settlement_cas_rejects_stale_state_and_preserves_recorded_evidence() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let input = fixture.input(&owner, "exec:lost-stdout", InputKind::Exec);
        storage::record_input_uncertain(
            &mut fixture.conn,
            &owner,
            input.input_id,
            StopCause::WriteFailed,
        )
        .unwrap();
        assert!(
            crate::broker::runtime::test_support::settle_input(
                &mut fixture.conn,
                &owner,
                input.input_id,
                InputState::InProgress,
                InputDisposition::Submitted,
                "audit:stale"
            )
            .is_err()
        );
        assert!(
            crate::broker::runtime::test_support::settle_input(
                &mut fixture.conn,
                &owner,
                input.input_id,
                InputState::Uncertain,
                InputDisposition::Submitted,
                " "
            )
            .is_err()
        );
        let settled = crate::broker::runtime::test_support::settle_input(
            &mut fixture.conn,
            &owner,
            input.input_id,
            InputState::Uncertain,
            InputDisposition::AbandonedUncertain,
            "audit:inspected-output",
        )
        .unwrap();
        assert_eq!(
            settled.disposition,
            Some(InputDisposition::AbandonedUncertain)
        );
        assert_eq!(
            settled.evidence_ref.as_deref(),
            Some("audit:inspected-output")
        );
        let read = storage::get_input(&fixture.reopen(), input.input_id).unwrap();
        assert_eq!(read.state, InputState::Settled);
        assert!(
            crate::broker::runtime::test_support::settle_input(
                &mut fixture.conn,
                &owner,
                input.input_id,
                InputState::Uncertain,
                InputDisposition::NotSubmitted,
                "audit:changed"
            )
            .is_err()
        );
        assert!(rows(&fixture.conn, "member_runtime_events").is_empty());
    }

    #[test]
    fn reconciling_an_uncertain_receipt_with_a_recorded_method_not_submitted_reads_back() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let input = fixture.input(&owner, "prompt:uncertain", InputKind::Prompt);
        storage::requeue_zero_byte_immediate(
            &mut fixture.conn,
            &owner,
            input.input_id,
            "interaction_open",
        )
        .unwrap();
        storage::begin_deferred_attempt(
            &mut fixture.conn,
            &owner,
            input.input_id,
            DeliveryMethod::Fallback,
            Some("submission_plan_unavailable"),
        )
        .unwrap();
        storage::record_input_uncertain(
            &mut fixture.conn,
            &owner,
            input.input_id,
            StopCause::ShortWrite,
        )
        .unwrap();
        let settled = crate::broker::runtime::test_support::settle_input(
            &mut fixture.conn,
            &owner,
            input.input_id,
            InputState::Uncertain,
            InputDisposition::NotSubmitted,
            "audit:no-bytes-observed",
        )
        .unwrap();
        let read = storage::get_input(&fixture.reopen(), input.input_id).unwrap();
        assert_eq!(read, settled);
        assert_eq!(read.state, InputState::Settled);
        assert_eq!(read.disposition, Some(InputDisposition::NotSubmitted));
        assert_eq!(read.delivery_method, Some(DeliveryMethod::Fallback));
        assert_eq!(
            read.delivery_reason.as_deref(),
            Some("submission_plan_unavailable")
        );
        let delivery = read.delivery();
        assert_eq!(delivery.status, DeliveryStatus::NotSubmitted);
    }

    #[test]
    fn settled_receipt_history_can_exceed_the_unresolved_cache_bound() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        fixture.conn.execute("WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<4095) INSERT INTO member_input_operations(run_id,operation_key,kind,payload_digest,state,created_at,updated_at,disposition,evidence_ref) SELECT ?1,'settled:'||x,'prompt',?2,'settled',?3,?3,'not_submitted','audit:zero-byte' FROM n",params![owner.run_id,"d".repeat(64),NOW]).unwrap();
        let input = fixture.input(&owner, "settled:4096", InputKind::Prompt);
        crate::broker::runtime::test_support::settle_input(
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
    fn failed_input_reservation_and_corrupt_receipt_reads_surface_the_original_state() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let fault = crate::db::test_support::FaultPlan::Abort {
            trigger: "fail_input",
            on: "BEFORE INSERT ON member_input_operations",
            message: "injected input failure",
        };
        fault.arm(&mut fixture.conn);
        assert!(
            crate::broker::runtime::test_support::reserve_input(
                &mut fixture.conn,
                &owner,
                &NewInput {
                    operation_key: "reserved".into(),
                    kind: InputKind::Exec,
                    payload_digest: "d".repeat(64),
                }
            )
            .is_err()
        );
        assert!(rows(&fixture.reopen(), "member_input_operations").is_empty());
        fault.clear(&mut fixture.conn);
        let input = fixture.input(&owner, "reserved", InputKind::Exec);
        fixture
            .conn
            .execute_batch("PRAGMA ignore_check_constraints=ON")
            .unwrap();
        fixture
            .conn
            .execute(
                "UPDATE member_input_operations SET state='corrupt' WHERE input_id=?1",
                [input.input_id],
            )
            .unwrap();
        let error = storage::get_input(&fixture.conn, input.input_id).unwrap_err();
        assert!(error.message().contains("state"));
        assert!(error.message().contains("corrupt"));
    }

    mod stop_cause {
        use crate::broker::runtime::inputs::tests::*;

        fn deferred_attempt(fixture: &mut Fixture, owner: &RunOwner, key: &str) -> InputOperation {
            let input = fixture.input(owner, key, InputKind::Prompt);
            storage::requeue_zero_byte_immediate(
                &mut fixture.conn,
                owner,
                input.input_id,
                "interaction_open",
            )
            .unwrap();
            storage::begin_deferred_attempt(
                &mut fixture.conn,
                owner,
                input.input_id,
                DeliveryMethod::Profile,
                None,
            )
            .unwrap()
        }

        #[test]
        fn record_input_uncertain_persists_each_cause_across_reconnection() {
            const CAUSES: &[StopCause] = &[
                StopCause::InteractionCandidate,
                StopCause::InteractionOpen,
                StopCause::DeadlineExpired,
                StopCause::ShortWrite,
                StopCause::WriteFailed,
                StopCause::RunnerStopped,
            ];
            let mut fixture = Fixture::new();
            let owner = fixture.activate();
            for (index, &cause) in CAUSES.iter().enumerate() {
                let key = format!("exec:cause:{index}");
                let input = fixture.input(&owner, &key, InputKind::Exec);
                assert_eq!(input.stop_cause, None, "{cause:?}");
                let uncertain = storage::record_input_uncertain(
                    &mut fixture.conn,
                    &owner,
                    input.input_id,
                    cause,
                )
                .unwrap_or_else(|error| panic!("{cause:?}: {error}"));
                assert_eq!(uncertain.state, InputState::Uncertain, "{cause:?}");
                assert_eq!(uncertain.stop_cause, Some(cause), "{cause:?}");
                assert_eq!(
                    uncertain.delivery().status,
                    DeliveryStatus::Uncertain,
                    "{cause:?}"
                );
                assert_eq!(
                    storage::get_input(&fixture.reopen(), input.input_id).unwrap(),
                    uncertain,
                    "{cause:?}"
                );
                let found = storage::find_input(&fixture.reopen(), owner.run_id, &key)
                    .unwrap()
                    .unwrap();
                assert_eq!(found.stop_cause, Some(cause), "{cause:?}");
            }
        }

        #[test]
        fn an_uncertain_transition_requires_an_owned_in_progress_receipt_and_changes_nothing() {
            #[derive(Clone, Copy, Debug)]
            enum Refused {
                PlainStateTransition,
                Ready,
                Accepted,
                AlreadyUncertain,
                SupersededOwner,
            }
            const CASES: &[(Refused, &str)] = &[
                (Refused::PlainStateTransition, "invalid input transition"),
                (Refused::Ready, "input state changed"),
                (Refused::Accepted, "input state changed"),
                (Refused::AlreadyUncertain, "input state changed"),
                (Refused::SupersededOwner, ""),
            ];
            for &(case, message) in CASES {
                let mut fixture = Fixture::new();
                let owner = fixture.activate();
                let input = fixture.input(&owner, "prompt:refused", InputKind::Prompt);
                match case {
                    Refused::PlainStateTransition | Refused::SupersededOwner => {}
                    Refused::Ready => {
                        storage::requeue_zero_byte_immediate(
                            &mut fixture.conn,
                            &owner,
                            input.input_id,
                            "interaction_open",
                        )
                        .unwrap();
                    }
                    Refused::Accepted => {
                        storage::record_input_state(
                            &mut fixture.conn,
                            &owner,
                            input.input_id,
                            InputState::InProgress,
                            InputState::Accepted,
                        )
                        .unwrap();
                    }
                    Refused::AlreadyUncertain => {
                        storage::record_input_uncertain(
                            &mut fixture.conn,
                            &owner,
                            input.input_id,
                            StopCause::WriteFailed,
                        )
                        .unwrap();
                    }
                }
                if matches!(case, Refused::SupersededOwner) {
                    fixture.activate_next_epoch();
                }
                let before = durable_state(&fixture.conn);
                let result = if matches!(case, Refused::PlainStateTransition) {
                    storage::record_input_state(
                        &mut fixture.conn,
                        &owner,
                        input.input_id,
                        InputState::InProgress,
                        InputState::Uncertain,
                    )
                } else {
                    storage::record_input_uncertain(
                        &mut fixture.conn,
                        &owner,
                        input.input_id,
                        StopCause::ShortWrite,
                    )
                };
                let error = result.expect_err(&format!("{case:?}"));
                assert!(
                    error.message().contains(message),
                    "{case:?}: {}",
                    error.message()
                );
                assert_eq!(durable_state(&fixture.conn), before, "{case:?}");
                let stored = storage::get_input(&fixture.conn, input.input_id).unwrap();
                match case {
                    Refused::PlainStateTransition => {
                        assert_eq!(stored.state, InputState::InProgress, "{case:?}")
                    }
                    Refused::AlreadyUncertain => assert_eq!(
                        stored.stop_cause,
                        Some(StopCause::WriteFailed),
                        "a repeated transition keeps the first recorded cause"
                    ),
                    _ => {}
                }
            }
        }

        #[test]
        fn preview_result_replay_selects_only_the_unpublished_receipt_in_each_run() {
            use crate::broker::members::test_support::register;

            let mut fixture = Fixture::new();
            let owner = fixture.activate();
            let member = register(&mut fixture.conn, fixture.fleet, "other", Some("%3"));
            let mut spec = Fixture::spec(&fixture.conn, fixture.fleet, fixture.director, member);
            spec.launch_nonce = "b".repeat(64);
            spec.runtime_path = spec.runtime_path.replace("/fixture/", "/other/");
            let other = create_run(&mut fixture.conn, &spec).unwrap();
            fixture.conn.execute(
                "UPDATE member_runs SET status='running',owner_kind='runner',owner_epoch=2 WHERE run_id=?1",
                [other.run_id],
            ).unwrap();
            let other = storage::get_run(&fixture.conn, other.run_id)
                .unwrap()
                .owner();
            let mut stopped = |owner: &RunOwner, key: &str| {
                let input = fixture.input(owner, key, InputKind::Prompt);
                storage::record_input_uncertain(
                    &mut fixture.conn,
                    owner,
                    input.input_id,
                    StopCause::WriteFailed,
                )
                .unwrap();
                input.input_id
            };
            let published = stopped(&owner, "prompt:published");
            let missing = stopped(&owner, "prompt:missing");
            let foreign = stopped(&other, "prompt:foreign");
            persist_preview_result(&mut fixture.conn, &fixture.run, 1);
            persist_result(
                &mut fixture.conn,
                &fixture.run,
                2,
                storage::input_delivery_result_cause(
                    published,
                    "unknown",
                    Some(StopCause::WriteFailed),
                ),
            );
            for (run_id, input_id) in [(other.run_id, foreign), (owner.run_id, missing)] {
                assert_eq!(
                    storage::unpublished_delivery_results(&fixture.conn, run_id).unwrap(),
                    [(input_id, "unknown", Some(StopCause::WriteFailed))],
                    "run {run_id}"
                );
            }
        }

        #[test]
        fn immediate_stopped_results_remain_unpublished_until_their_first_durable_event() {
            for kind in [InputKind::Prompt, InputKind::Exec] {
                let mut fixture = Fixture::new();
                let owner = fixture.activate();
                let uncertain = fixture.input(&owner, "ordinary:immediate-uncertain", kind);
                storage::record_input_uncertain(
                    &mut fixture.conn,
                    &owner,
                    uncertain.input_id,
                    StopCause::WriteFailed,
                )
                .unwrap();
                let submitted = fixture.input(&owner, "ordinary:immediate-submitted", kind);
                storage::record_input_state(
                    &mut fixture.conn,
                    &owner,
                    submitted.input_id,
                    InputState::InProgress,
                    InputState::Accepted,
                )
                .unwrap();
                let mut expected =
                    vec![(uncertain.input_id, "unknown", Some(StopCause::WriteFailed))];
                assert_eq!(
                    storage::unpublished_delivery_results(&fixture.conn, owner.run_id).unwrap(),
                    expected
                );
                for (index, (input_id, stage, cause)) in expected.clone().into_iter().enumerate() {
                    let transition = ObservedTransition {
                        run_id: owner.run_id,
                        event_seq: i64::try_from(index).unwrap() + 1,
                        episode_seq: None,
                        kind: RuntimeEventKind::InputDeliveryResult,
                        classification: None,
                        observed_at: NOW.into(),
                        evidence_json: storage::test_support::metadata(),
                        close_reason: None,
                        cause_json: Some(storage::input_delivery_result_cause(
                            input_id, stage, cause,
                        )),
                    };
                    let (event, inserted) = storage::persist_transition(
                        &mut fixture.conn,
                        &owner,
                        &transition,
                        PersistenceMode::Live,
                    )
                    .unwrap();
                    assert!(inserted);
                    assert_eq!(
                        storage::get_event(&fixture.conn, event.event_id)
                            .unwrap()
                            .event
                            .payload_json["input_id"],
                        input_id
                    );
                    expected.remove(0);
                    assert_eq!(
                        storage::unpublished_delivery_results(&fixture.conn, owner.run_id).unwrap(),
                        expected
                    );
                }
            }
        }

        #[test]
        fn unpublished_delivery_results_return_the_receipt_cause() {
            let mut fixture = Fixture::new();
            let owner = fixture.activate();
            let uncertain = deferred_attempt(&mut fixture, &owner, "prompt:deferred-uncertain");
            storage::record_input_uncertain(
                &mut fixture.conn,
                &owner,
                uncertain.input_id,
                StopCause::WriteFailed,
            )
            .unwrap();
            let submitted = deferred_attempt(&mut fixture, &owner, "prompt:deferred-submitted");
            storage::record_input_state(
                &mut fixture.conn,
                &owner,
                submitted.input_id,
                InputState::InProgress,
                InputState::Accepted,
            )
            .unwrap();
            let abandoned = deferred_attempt(&mut fixture, &owner, "prompt:deferred-abandoned");
            storage::record_input_uncertain(
                &mut fixture.conn,
                &owner,
                abandoned.input_id,
                StopCause::RunnerStopped,
            )
            .unwrap();
            crate::broker::runtime::test_support::settle_input(
                &mut fixture.conn,
                &owner,
                abandoned.input_id,
                InputState::Uncertain,
                InputDisposition::AbandonedUncertain,
                "audit:abandoned",
            )
            .unwrap();
            let mut expected = vec![
                (uncertain.input_id, "unknown", Some(StopCause::WriteFailed)),
                (submitted.input_id, "submitted", None),
                (
                    abandoned.input_id,
                    "unknown",
                    Some(StopCause::RunnerStopped),
                ),
            ];
            for (key, disposition, stage) in [
                (
                    "prompt:reconciled-submitted",
                    InputDisposition::Submitted,
                    "submitted",
                ),
                (
                    "prompt:reconciled-not-submitted",
                    InputDisposition::NotSubmitted,
                    "zero_bytes",
                ),
            ] {
                let input = deferred_attempt(&mut fixture, &owner, key);
                storage::record_input_uncertain(
                    &mut fixture.conn,
                    &owner,
                    input.input_id,
                    StopCause::WriteFailed,
                )
                .unwrap();
                let settled = crate::broker::runtime::test_support::settle_input(
                    &mut fixture.conn,
                    &owner,
                    input.input_id,
                    InputState::Uncertain,
                    disposition,
                    "audit:inspected",
                )
                .unwrap();
                assert_eq!(settled.stop_cause, Some(StopCause::WriteFailed));
                expected.push((input.input_id, stage, None));
            }
            let lost = deferred_attempt(&mut fixture, &owner, "prompt:deferred-lost");
            expected.push((lost.input_id, "unknown", None));
            assert_eq!(
                storage::unpublished_delivery_results(&fixture.conn, owner.run_id).unwrap(),
                expected,
                "only an uncertain result carries the receipt's cause"
            );
        }
    }

    use rusqlite::params;

    #[test]
    fn input_presentation_projects_delivery_from_the_stored_receipt_state() {
        const NOW: &str = "2026-10-30T10:00:00.000000+00:00";
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        for (index, (assignment, delivery, deferred)) in [
            (
                format!("state='ready',delivery_method=NULL,deferred_at='{NOW}',defer_reason='interaction_open'"),
                serde_json::json!({"status":"queued","method":null,"reason":"interaction_open"}),
                true,
            ),
            (
                "state='ready',delivery_method=NULL".to_owned(),
                serde_json::json!({"status":"held","method":null,"reason":"zero_bytes_ready"}),
                false,
            ),
            (
                "delivery_method='fallback',delivery_reason='submission_plan_unavailable'".to_owned(),
                serde_json::json!({"status":"uncertain","method":"fallback","reason":"submission_plan_unavailable"}),
                false,
            ),
            (
                "state='accepted',delivery_method='profile'".to_owned(),
                serde_json::json!({"status":"submitted","method":"profile","reason":null}),
                false,
            ),
            (
                "state='settled',disposition='submitted',delivery_method='fallback',delivery_reason='submission_plan_unavailable'".to_owned(),
                serde_json::json!({"status":"submitted","method":"fallback","reason":"submission_plan_unavailable"}),
                false,
            ),
            (
                "state='settled',disposition='not_submitted',delivery_method=NULL,delivery_reason='runner_stopped'".to_owned(),
                serde_json::json!({"status":"not_submitted","method":null,"reason":"runner_stopped"}),
                false,
            ),
            (
                "state='settled',disposition='not_submitted',delivery_method='profile'".to_owned(),
                serde_json::json!({"status":"not_submitted","method":"profile","reason":null}),
                false,
            ),
            (
                "state='settled',disposition='abandoned_uncertain',delivery_method='profile'".to_owned(),
                serde_json::json!({"status":"uncertain","method":"profile","reason":null}),
                false,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let input = fixture.input(&owner, &format!("prompt:{index}"), InputKind::Prompt);
            fixture
                .conn
                .execute(
                    &format!("UPDATE member_input_operations SET {assignment} WHERE input_id=?1"),
                    [input.input_id],
                )
                .unwrap_or_else(|error| panic!("{assignment}: {error}"));
            let stored = storage::get_input(&fixture.conn, input.input_id)
                .unwrap_or_else(|error| panic!("{assignment}: {}", error.message()));
            let projected = stored.delivery();
            assert_eq!(projected.to_json(), delivery, "{assignment}");
            assert_eq!(stored.deferred_at.is_none(), !deferred, "{assignment}");
            assert_eq!(stored.defer_reason.is_none(), !deferred, "{assignment}");
        }
        let queued_with_method = fixture.input(&owner, "exec:invalid", InputKind::Exec);
        fixture
            .conn
            .execute(
                &format!(
                    "UPDATE member_input_operations SET state='ready',deferred_at='{NOW}',defer_reason='interaction_open',delivery_method='profile' WHERE input_id=?1"
                ),
                [queued_with_method.input_id],
            )
            .unwrap();
        assert!(
            storage::get_input(&fixture.conn, queued_with_method.input_id).is_err(),
            "a queued receipt with a selected method fails validation"
        );
    }

    #[test]
    fn first_uncertain_ordinary_input_returns_the_runs_lowest_uncertain_prompt_or_exec() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        assert_eq!(
            storage::first_uncertain_ordinary_input(&fixture.conn, owner.run_id).unwrap(),
            None,
            "a run without input has no blocker"
        );
        let ready = fixture.input(&owner, "prompt:ready", InputKind::Prompt);
        storage::record_input_state(
            &mut fixture.conn,
            &owner,
            ready.input_id,
            InputState::InProgress,
            InputState::Ready,
        )
        .unwrap();
        let settled = fixture.input(&owner, "exec:settled", InputKind::Exec);
        storage::record_input_uncertain(
            &mut fixture.conn,
            &owner,
            settled.input_id,
            StopCause::WriteFailed,
        )
        .unwrap();
        storage::test_support::settle_input(
            &mut fixture.conn,
            &owner,
            settled.input_id,
            InputState::Uncertain,
            InputDisposition::NotSubmitted,
            "audit:pane-shows-no-input",
        )
        .unwrap();
        assert_eq!(
            storage::first_uncertain_ordinary_input(&fixture.conn, owner.run_id).unwrap(),
            None,
            "ready and settled inputs are no blocker"
        );
        let mut uncertain = Vec::new();
        for (key, kind) in [
            ("exec:first-uncertain", InputKind::Exec),
            ("prompt:second-uncertain", InputKind::Prompt),
        ] {
            let input = fixture.input(&owner, key, kind);
            storage::record_input_uncertain(
                &mut fixture.conn,
                &owner,
                input.input_id,
                StopCause::WriteFailed,
            )
            .unwrap();
            uncertain.push(input.input_id);
        }
        assert_eq!(
            storage::first_uncertain_ordinary_input(&fixture.conn, owner.run_id).unwrap(),
            Some(uncertain[0])
        );
        storage::test_support::settle_input(
            &mut fixture.conn,
            &owner,
            uncertain[0],
            InputState::Uncertain,
            InputDisposition::Submitted,
            "audit:pane-shows-the-input",
        )
        .unwrap();
        assert_eq!(
            storage::first_uncertain_ordinary_input(&fixture.conn, owner.run_id).unwrap(),
            Some(uncertain[1]),
            "settling the first blocker exposes the next"
        );
        assert_eq!(
            storage::first_uncertain_ordinary_input(&fixture.conn, owner.run_id + 1000).unwrap(),
            None,
            "another run's inputs are never its blocker"
        );
    }

    mod director_preview_stamp {
        use crate::broker::runtime::test_support::*;
        use crate::broker::runtime::*;

        fn notified_at(fixture: &Fixture, message_id: i64) -> Option<String> {
            fixture
                .conn
                .query_row(
                    "SELECT notified_at FROM messages WHERE message_id=?1",
                    [message_id],
                    |row| row.get(0),
                )
                .unwrap()
        }

        fn to_director(fixture: &mut Fixture, body: &str) -> i64 {
            crate::broker::send_message(&mut fixture.conn, fixture.member, fixture.director, body)
                .unwrap()
                .message_id
        }

        #[test]
        fn a_director_preview_stamp_succeeds_only_while_notified_at_is_null() {
            let mut fixture = Fixture::new();
            let owner = fixture.activate();
            let message = to_director(&mut fixture, "report for the Director");
            assert_eq!(notified_at(&fixture, message), None);
            assert!(
                stamp_director_preview(&mut fixture.conn, &owner, message, PreviewStamp::Notify)
                    .unwrap()
            );
            let stamped =
                notified_at(&fixture, message).expect("the first stamp records notified_at");
            assert!(
                !stamp_director_preview(&mut fixture.conn, &owner, message, PreviewStamp::Notify)
                    .unwrap(),
                "a second stamp finds the column set"
            );
            assert_eq!(notified_at(&fixture, message), Some(stamped));
        }

        #[test]
        fn a_director_preview_stamp_refuses_a_message_to_another_recipient() {
            let mut fixture = Fixture::new();
            let owner = fixture.activate();
            let message = crate::broker::send_message(
                &mut fixture.conn,
                fixture.director,
                fixture.member,
                "assignment for the member",
            )
            .unwrap()
            .message_id;
            assert!(
                stamp_director_preview(&mut fixture.conn, &owner, message, PreviewStamp::Notify)
                    .is_err()
            );
            assert_eq!(notified_at(&fixture, message), None);
        }

        #[test]
        fn a_director_preview_stamp_requires_the_current_run_owner() {
            let mut fixture = Fixture::new();
            let stale = fixture.activate();
            fixture.activate_next_epoch();
            let message = to_director(&mut fixture, "report after an ownership change");
            assert!(
                stamp_director_preview(&mut fixture.conn, &stale, message, PreviewStamp::Notify)
                    .is_err()
            );
            assert_eq!(notified_at(&fixture, message), None);
        }
    }

    mod preview_consumption {
        use crate::broker::runtime::test_support::*;
        use crate::broker::runtime::*;

        #[derive(Debug, Clone, PartialEq, Eq)]
        struct Row {
            notified_at: Option<String>,
            status_state: String,
            status_timestamp: String,
        }

        fn row(fixture: &Fixture, message_id: i64) -> Row {
            fixture
                .conn
                .query_row(
                    "SELECT notified_at, status_state, status_timestamp FROM messages WHERE message_id=?1",
                    [message_id],
                    |row| {
                        Ok(Row {
                            notified_at: row.get(0)?,
                            status_state: row.get(1)?,
                            status_timestamp: row.get(2)?,
                        })
                    },
                )
                .unwrap()
        }

        #[derive(Clone, Copy)]
        enum Prior {
            Pending,
            PolledByRecipient,
            AlreadyNotified,
        }

        #[derive(Clone, Copy)]
        enum Recipient {
            Member,
            Director,
        }

        const CASES: [(&str, Prior, PreviewStamp); 6] = [
            ("pending, notify", Prior::Pending, PreviewStamp::Notify),
            ("pending, consume", Prior::Pending, PreviewStamp::Consume),
            (
                "polled, notify",
                Prior::PolledByRecipient,
                PreviewStamp::Notify,
            ),
            (
                "polled, consume",
                Prior::PolledByRecipient,
                PreviewStamp::Consume,
            ),
            (
                "notified, notify",
                Prior::AlreadyNotified,
                PreviewStamp::Notify,
            ),
            (
                "notified, consume",
                Prior::AlreadyNotified,
                PreviewStamp::Consume,
            ),
        ];

        fn prepare(fixture: &mut Fixture, recipient: Recipient, prior: Prior) -> (i64, i64) {
            let (from, to) = match recipient {
                Recipient::Member => (fixture.director, fixture.member),
                Recipient::Director => (fixture.member, fixture.director),
            };
            let message = crate::broker::send_message(&mut fixture.conn, from, to, "body")
                .unwrap()
                .message_id;
            match prior {
                Prior::Pending => {}
                Prior::PolledByRecipient => {
                    crate::broker::messaging::poll_messages(&fixture.conn, to).unwrap();
                }
                Prior::AlreadyNotified => {
                    fixture
                        .conn
                        .execute(
                            "UPDATE messages SET notified_at='2026-01-01T00:00:00.000000+00:00' WHERE message_id=?1",
                            [message],
                        )
                        .unwrap();
                }
            }
            (message, to)
        }

        fn stamp(
            fixture: &mut Fixture,
            owner: &RunOwner,
            recipient: Recipient,
            message: i64,
            stamp: PreviewStamp,
        ) {
            match recipient {
                Recipient::Member => {
                    stamp_preview(&mut fixture.conn, owner, message, stamp).unwrap();
                }
                Recipient::Director => {
                    stamp_director_preview(&mut fixture.conn, owner, message, stamp).unwrap();
                }
            }
        }

        fn expected(before: &Row, after: &Row, prior: Prior, stamp: PreviewStamp) -> Row {
            let stamped = after.notified_at.clone();
            match (prior, stamp) {
                (Prior::AlreadyNotified, _) => before.clone(),
                (Prior::PolledByRecipient, _) | (Prior::Pending, PreviewStamp::Notify) => Row {
                    notified_at: stamped,
                    ..before.clone()
                },
                (Prior::Pending, PreviewStamp::Consume) => Row {
                    status_state: "completed".into(),
                    status_timestamp: stamped.clone().expect("the stamp records notified_at"),
                    notified_at: stamped,
                },
            }
        }

        #[test]
        fn a_preview_stamp_consumes_only_a_pending_message_under_consume() {
            for recipient in [Recipient::Member, Recipient::Director] {
                for (name, prior, preview_stamp) in CASES {
                    let mut fixture = Fixture::new();
                    let owner = fixture.activate();
                    let (message, _) = prepare(&mut fixture, recipient, prior);
                    let before = row(&fixture, message);
                    stamp(&mut fixture, &owner, recipient, message, preview_stamp);
                    let after = row(&fixture, message);
                    assert_eq!(
                        after,
                        expected(&before, &after, prior, preview_stamp),
                        "{name}"
                    );
                    assert!(after.notified_at.is_some(), "{name}: notified_at is set");
                }
            }
        }

        #[test]
        fn a_consumed_preview_is_absent_from_the_recipients_next_poll() {
            let mut fixture = Fixture::new();
            let owner = fixture.activate();
            let (message, to) = prepare(&mut fixture, Recipient::Member, Prior::Pending);
            stamp(
                &mut fixture,
                &owner,
                Recipient::Member,
                message,
                PreviewStamp::Consume,
            );
            assert!(
                crate::broker::messaging::poll_messages(&fixture.conn, to)
                    .unwrap()
                    .is_empty()
            );
        }

        #[test]
        fn a_member_can_park_only_its_current_unnotified_pending_typing() {
            use crate::broker::MessageStatus;

            for (name, prior, typings, expected) in [
                ("current typing", Prior::Pending, 1, true),
                ("stale typing", Prior::Pending, 2, false),
                ("poll won", Prior::PolledByRecipient, 1, false),
                ("already notified", Prior::AlreadyNotified, 1, false),
            ] {
                let mut fixture = Fixture::new();
                let owner = fixture.activate();
                let (id, _) = prepare(&mut fixture, Recipient::Member, Prior::Pending);
                let now = "2026-12-16T00:00:00.000000+00:00";
                assert_eq!(
                    count_preview_typing(&fixture.conn, id, now).unwrap(),
                    Some(1),
                    "{name}"
                );
                match prior {
                    Prior::Pending => {}
                    Prior::PolledByRecipient => {
                        let polled =
                            crate::broker::messaging::poll_messages(&fixture.conn, fixture.member)
                                .unwrap();
                        assert_eq!(polled[0].message_id, id, "{name}");
                    }
                    Prior::AlreadyNotified => {
                        stamp_preview(&mut fixture.conn, &owner, id, PreviewStamp::Notify).unwrap();
                    }
                }
                let reservation = PreviewReservation {
                    message_id: id,
                    typings,
                    parked_until: "2026-12-16T00:02:00.000000+00:00".into(),
                };
                assert_eq!(
                    park_member_preview(&fixture.conn, &reservation).unwrap(),
                    expected,
                    "{name}"
                );
                assert_eq!(
                    reservation.status(&fixture.conn).unwrap(),
                    expected.then_some(MessageStatus::InputRequired),
                    "{name}"
                );
                if expected {
                    let replacement = PreviewReservation {
                        parked_until: "2026-12-16T00:04:00.000000+00:00".into(),
                        ..reservation.clone()
                    };
                    assert!(
                        !park_member_preview(&fixture.conn, &replacement).unwrap(),
                        "{name}: an active reservation keeps its expiry"
                    );
                    replacement
                        .settle_member(&mut fixture.conn, &owner, PreviewSettlement::ClearPending)
                        .unwrap();
                    assert_eq!(
                        reservation.status(&fixture.conn).unwrap(),
                        Some(MessageStatus::InputRequired),
                        "{name}: settlement also compares the expiry"
                    );
                }
                assert_eq!(preview_typings(&fixture.conn, id).unwrap(), 1, "{name}");
                assert_eq!(
                    preview_parked_until(&fixture.conn, id).unwrap(),
                    expected.then_some(reservation.parked_until),
                    "{name}"
                );
            }
        }

        #[test]
        fn an_expired_member_reservation_cannot_settle_a_new_typing() {
            use crate::broker::MessageStatus;

            for (name, settlement) in [
                ("clear", PreviewSettlement::ClearPending),
                (
                    "notify",
                    PreviewSettlement::StampPending {
                        stamp: PreviewStamp::Notify,
                    },
                ),
                (
                    "consume",
                    PreviewSettlement::StampPending {
                        stamp: PreviewStamp::Consume,
                    },
                ),
            ] {
                let mut fixture = Fixture::new();
                let owner = fixture.activate();
                let (id, _) = prepare(&mut fixture, Recipient::Member, Prior::Pending);
                let before = "2026-12-16T00:00:00.000000+00:00";
                let expiry = "2026-12-16T00:02:00.000000+00:00";
                let replacement_expiry = "2026-12-16T00:04:00.000000+00:00";
                assert_eq!(
                    count_preview_typing(&fixture.conn, id, before).unwrap(),
                    Some(1),
                    "{name}"
                );
                let first = PreviewReservation {
                    message_id: id,
                    typings: 1,
                    parked_until: expiry.into(),
                };
                assert!(
                    park_member_preview(&fixture.conn, &first).unwrap(),
                    "{name}"
                );
                assert_eq!(
                    count_preview_typing(&fixture.conn, id, before).unwrap(),
                    None,
                    "{name}"
                );
                let rival = fixture.reopen();
                assert_eq!(
                    count_preview_typing(&rival, id, expiry).unwrap(),
                    Some(2),
                    "{name}"
                );
                clear_preview_park(&rival, id).unwrap();
                let replacement = PreviewReservation {
                    message_id: id,
                    typings: 2,
                    parked_until: replacement_expiry.into(),
                };
                assert!(park_member_preview(&rival, &replacement).unwrap(), "{name}");
                first
                    .settle_member(&mut fixture.conn, &owner, settlement)
                    .unwrap();
                assert_eq!(first.status(&rival).unwrap(), None, "{name}");
                assert_eq!(
                    replacement.status(&rival).unwrap(),
                    Some(MessageStatus::InputRequired),
                    "{name}"
                );
                assert_eq!(
                    preview_parked_until(&rival, id).unwrap().as_deref(),
                    Some(replacement_expiry),
                    "{name}"
                );
                assert_eq!(preview_typings(&rival, id).unwrap(), 2, "{name}");
                assert_eq!(row(&fixture, id).notified_at, None, "{name}");
            }
        }

        #[test]
        fn a_member_reservation_clears_after_a_winning_poll_without_stamping_it() {
            use crate::broker::MessageStatus;

            let mut fixture = Fixture::new();
            let owner = fixture.activate();
            let (id, to) = prepare(&mut fixture, Recipient::Member, Prior::Pending);
            let now = "2026-12-16T00:00:00.000000+00:00";
            assert_eq!(
                count_preview_typing(&fixture.conn, id, now).unwrap(),
                Some(1)
            );
            let reservation = PreviewReservation {
                message_id: id,
                typings: 1,
                parked_until: "2026-12-16T00:02:00.000000+00:00".into(),
            };
            assert!(park_member_preview(&fixture.conn, &reservation).unwrap());
            assert_eq!(
                reservation.status(&fixture.conn).unwrap(),
                Some(MessageStatus::InputRequired)
            );
            let rival = fixture.reopen();
            let polled = crate::broker::messaging::poll_messages(&rival, to).unwrap();
            assert_eq!(polled.len(), 1);
            assert_eq!(polled[0].message_id, id);
            assert_eq!(polled[0].text, "body");
            assert_eq!(
                reservation.status(&fixture.conn).unwrap(),
                Some(MessageStatus::Completed)
            );
            reservation
                .settle_member(
                    &mut fixture.conn,
                    &owner,
                    PreviewSettlement::StampPending {
                        stamp: PreviewStamp::Consume,
                    },
                )
                .unwrap();
            assert_eq!(
                crate::broker::messaging::get_message(&rival, id).unwrap(),
                polled[0]
            );
            assert_eq!(row(&fixture, id).notified_at, None);
            assert_eq!(preview_typings(&rival, id).unwrap(), 1);
            assert_eq!(preview_parked_until(&rival, id).unwrap(), None);
            assert!(
                crate::broker::messaging::poll_messages(&rival, to)
                    .unwrap()
                    .is_empty()
            );
        }

        #[test]
        fn a_stamp_pending_settlement_consumes_only_under_consume() {
            for (name, preview_stamp, state) in [
                ("notify", PreviewStamp::Notify, "input_required"),
                ("consume", PreviewStamp::Consume, "completed"),
            ] {
                let mut fixture = Fixture::new();
                let owner = fixture.activate();
                let (message, _) = prepare(&mut fixture, Recipient::Director, Prior::Pending);
                let reservation = PreviewReservation {
                    message_id: message,
                    typings: 1,
                    parked_until: "2099-01-01T00:00:00.000000+00:00".into(),
                };
                fixture
                    .conn
                    .execute(
                        "UPDATE messages SET preview_typings=?2, preview_parked_until=?3 WHERE message_id=?1",
                        rusqlite::params![message, reservation.typings, reservation.parked_until],
                    )
                    .unwrap();
                let mut observed = None;
                reservation
                    .settle(
                        &mut fixture.conn,
                        &owner,
                        PreviewSettlement::StampPending {
                            stamp: preview_stamp,
                        },
                        &mut observed,
                    )
                    .unwrap();
                let after = row(&fixture, message);
                let stamped = after
                    .notified_at
                    .clone()
                    .expect("{name}: notified_at is set");
                assert_eq!(after.status_state, state, "{name}");
                if preview_stamp == PreviewStamp::Consume {
                    assert_eq!(after.status_timestamp, stamped, "{name}");
                }
            }
        }
    }
}
