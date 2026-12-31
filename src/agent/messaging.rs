use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Actor, fail};
use crate::broker::messaging::{
    MESSAGE_COLUMNS, awaiting_managed_ready, get_message, insert_message_validated,
    map_message_row, oldest_queued_message,
};
use crate::broker::{MessageRecord, runtime::verified_message_event_id};
use crate::error::Result;

const INLINE_COUNT: usize = 8;
const INLINE_BYTES: usize = 16 * 1024;
const PAGE_SIZE: usize = 32;

pub(crate) const SCHEMA: &str = "
CREATE TABLE agent_assignments (
    message_id INTEGER PRIMARY KEY REFERENCES messages(message_id),
    member_id INTEGER NOT NULL REFERENCES members(member_id),
    run_id INTEGER NOT NULL UNIQUE REFERENCES member_runs(run_id),
    workflow_id INTEGER NOT NULL REFERENCES agent_workflows(workflow_id),
    workflow_revision INTEGER NOT NULL,
    task_id INTEGER REFERENCES agent_tasks(task_id),
    task_revision INTEGER,
    CHECK((task_id IS NULL) = (task_revision IS NULL))
);
CREATE TABLE agent_ready_messages (
    run_id INTEGER PRIMARY KEY REFERENCES member_runs(run_id),
    request_id TEXT NOT NULL,
    message_id INTEGER NOT NULL UNIQUE REFERENCES messages(message_id)
);
CREATE TABLE agent_message_controls (
    message_id INTEGER PRIMARY KEY REFERENCES messages(message_id) ON DELETE CASCADE,
    workflow_id INTEGER NOT NULL,
    expected_revision INTEGER NOT NULL,
    evidence_id TEXT REFERENCES agent_evidence(evidence_id) ON DELETE SET NULL,
    FOREIGN KEY(workflow_id,expected_revision) REFERENCES agent_outbox(workflow_id,sequence) ON DELETE CASCADE
) STRICT;
CREATE TABLE agent_delivery_claims (
    claim_id INTEGER PRIMARY KEY AUTOINCREMENT,
    fleet_id INTEGER NOT NULL REFERENCES fleets(fleet_id),
    member_id INTEGER NOT NULL REFERENCES members(member_id),
    run_id INTEGER NOT NULL REFERENCES member_runs(run_id),
    generation INTEGER NOT NULL,
    request_id TEXT NOT NULL,
    mode TEXT NOT NULL CHECK(mode IN ('direct','frontend')),
    native_submission_id TEXT,
    UNIQUE(run_id,generation,mode,request_id),
    UNIQUE(run_id,native_submission_id)
);
CREATE TABLE agent_delivery_items (
    claim_id INTEGER NOT NULL REFERENCES agent_delivery_claims(claim_id),
    message_id INTEGER NOT NULL REFERENCES messages(message_id),
    disposition TEXT NOT NULL CHECK(disposition IN ('claimed','delivered','released','uncertain')),
    PRIMARY KEY(claim_id,message_id)
);
CREATE UNIQUE INDEX agent_delivery_current_item ON agent_delivery_items(message_id)
    WHERE disposition != 'released';
CREATE TABLE agent_delivery_observations (
    claim_id INTEGER NOT NULL,
    message_id INTEGER NOT NULL,
    disposition TEXT NOT NULL CHECK(disposition IN ('delivered','released')),
    PRIMARY KEY(claim_id,message_id),
    FOREIGN KEY(claim_id,message_id) REFERENCES agent_delivery_items(claim_id,message_id)
);
CREATE TABLE agent_inbox_cursor_key (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    secret TEXT NOT NULL
);
INSERT INTO agent_inbox_cursor_key VALUES(1, lower(hex(randomblob(32))));
";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ready {
    workflow_id: i64,
    assignment_revision: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssignmentAck {
    ready_request_id: String,
    assignment_delivery_receipt_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inbox {
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    inbound_message_id: i64,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlSend {
    workflow_id: i64,
    expected_revision: i64,
    transition: String,
    text: String,
    evidence_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimId {
    claim_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reconcile {
    claim_id: i64,
    expected_owner_generation: i64,
    native_submission_id: String,
    items: Vec<ReconcileItem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReconcileItem {
    message_id: i64,
    disposition: String,
}

pub(crate) fn handle(
    conn: &Connection,
    actor: &Actor,
    operation: &str,
    params: &Value,
    request_id: &str,
) -> Result<Value> {
    match operation {
        "ready" => ready(conn, actor, parse(params)?, request_id),
        "assignment-ack" => assignment_ack(conn, actor, parse(params)?),
        "inbox" => inbox(conn, actor, parse(params)?),
        "reply" => reply(conn, actor, parse(params)?),
        "control-send" => control_send(conn, actor, parse(params)?),
        "claim-show" => claim_show(conn, actor, parse::<ClaimId>(params)?.claim_id),
        "claim-reconcile" => reconcile(conn, actor, parse(params)?),
        _ => Err(fail("invalid_request", "unknown messaging operation")),
    }
}

fn parse<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T> {
    T::deserialize(value).map_err(|err| fail("invalid_request", err))
}

fn active_run(conn: &Connection, actor: &Actor) -> Result<i64> {
    let valid: Option<i64> = conn
        .query_row(
            "SELECT run_id FROM member_runs
             WHERE run_id=?1 AND member_id=?2 AND fleet_id=?3
             AND director_member_id=?4 AND status IN ('running','degraded')",
            params![
                actor.run_id,
                actor.member_id,
                actor.fleet_id,
                actor.director_id
            ],
            |row| row.get(0),
        )
        .optional()?;
    valid.ok_or_else(|| fail("forbidden", "live recipient run required"))
}

pub(crate) fn preauthorize(
    conn: &Connection,
    member_id: i64,
    run_id: i64,
    workflow_id: i64,
    workflow_revision: i64,
    task: Option<(i64, i64)>,
    text: &str,
) -> Result<()> {
    let (director_id, fleet_id): (i64, i64) = conn
        .query_row(
            "SELECT r.director_member_id,r.fleet_id FROM member_runs r
             JOIN agent_workflows w ON w.fleet_id=r.fleet_id
             WHERE r.run_id=?1 AND r.member_id=?2 AND r.status IN ('starting','prepared','running','degraded')
             AND w.workflow_id=?3 AND w.revision=?4",
            params![run_id, member_id, workflow_id, workflow_revision],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| fail("conflict", "assignment run or workflow revision changed"))?;
    let (task_id, task_revision) = task.unzip();
    if let Some((task_id, task_revision)) = task {
        let valid: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_tasks WHERE task_id=?1 AND revision=?2
             AND workflow_id=?3 AND (member_id IS NULL OR member_id=?4))",
            params![task_id, task_revision, workflow_id, member_id],
            |row| row.get(0),
        )?;
        if !valid {
            return Err(fail(
                "conflict",
                "assignment task revision or assignee changed",
            ));
        }
    }
    let message = insert_message_validated(conn, director_id, member_id, text)?;
    if !super::enabled(conn, fleet_id, "messaging")? {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO agent_assignments VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            message.message_id,
            member_id,
            run_id,
            workflow_id,
            workflow_revision,
            task_id,
            task_revision
        ],
    )?;
    Ok(())
}

pub(crate) fn disable(conn: &Connection, fleet_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM agent_assignments WHERE run_id IN (
            SELECT run_id FROM member_runs WHERE fleet_id=?1
        )",
        [fleet_id],
    )?;
    conn.execute(
        "UPDATE agent_delivery_items SET disposition='released' WHERE disposition='claimed'
         AND claim_id IN (
            SELECT claim_id FROM agent_delivery_claims WHERE fleet_id=?1
            AND mode='frontend' AND native_submission_id IS NULL
         )",
        [fleet_id],
    )?;
    Ok(())
}

fn ready(conn: &Connection, actor: &Actor, args: Ready, request_id: &str) -> Result<Value> {
    let run_id = active_run(conn, actor)?;
    let prior: Option<String> = conn
        .query_row(
            "SELECT request_id FROM agent_ready_messages WHERE run_id=?1",
            [run_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(prior) = prior {
        return Err(fail(
            "conflict",
            format!("ready already committed; retry request ID {prior}"),
        ));
    }
    let valid: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_workflows WHERE workflow_id=?1 AND fleet_id=?2)",
        params![args.workflow_id, actor.fleet_id],
        |row| row.get(0),
    )?;
    if !valid {
        return Err(fail("not_found", "workflow not found in actor fleet"));
    }
    let assignment: Option<i64> = conn
        .query_row(
            "SELECT a.message_id FROM agent_assignments a
             JOIN agent_workflows w ON w.workflow_id=a.workflow_id AND w.revision=a.workflow_revision
             WHERE a.member_id=?1 AND a.run_id=?2 AND a.workflow_id=?3
             AND (?4 IS NULL OR COALESCE(a.task_revision,a.workflow_revision)=?4)
             AND (a.task_id IS NULL OR EXISTS (
                 SELECT 1 FROM agent_tasks t WHERE t.task_id=a.task_id AND t.workflow_id=a.workflow_id
                 AND (t.member_id IS NULL OR t.member_id=a.member_id) AND t.revision=a.task_revision
             ))",
            params![actor.member_id, run_id, args.workflow_id, args.assignment_revision],
            |row| row.get(0),
        )
        .optional()?;
    let message = insert_message_validated(conn, actor.member_id, actor.director_id, "ready")?;
    conn.execute(
        "INSERT INTO agent_ready_messages VALUES(?1,?2,?3)",
        params![run_id, request_id, message.message_id],
    )?;
    conn.execute("DELETE FROM agent_assignments WHERE run_id=?1", [run_id])?;
    if let Some(assignment) = assignment
        && !explicit_input_waiting(conn, run_id)?
        && let Some(head) = oldest_queued_message(conn, actor.member_id)?
        && head.message_id == assignment
        && !preview_reserved(conn, actor.member_id)?
    {
        let receipt = insert_claim(conn, actor, run_id, &[assignment], request_id, "direct")?;
        return Ok(json!({
            "message_id": message.message_id, "delivery_mode": "direct",
            "assignment_message_id": assignment, "assignment_text": head.text,
            "assignment_delivery_receipt_id": receipt
        }));
    }
    Ok(json!({"message_id": message.message_id, "delivery_mode": "generic"}))
}

fn assignment_ack(conn: &Connection, actor: &Actor, args: AssignmentAck) -> Result<Value> {
    let run_id = active_run(conn, actor)?;
    let claim_id = args.assignment_delivery_receipt_id;
    let message_id: i64 = conn
        .query_row(
            "SELECT i.message_id FROM agent_delivery_claims c JOIN agent_delivery_items i USING(claim_id)
             WHERE c.claim_id=?1 AND c.fleet_id=?2 AND c.member_id=?3 AND c.run_id=?4
             AND c.generation=?5 AND c.request_id=?6 AND c.mode='direct'",
            params![claim_id, actor.fleet_id, actor.member_id, run_id, actor.generation, args.ready_request_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| fail("not_found", "matching assignment delivery receipt not found"))?;
    apply_settlement(conn, claim_id, &[(message_id, "delivered")])?;
    Ok(
        json!({"assignment_delivery_receipt_id": claim_id, "message_id": message_id, "disposition": "delivered"}),
    )
}

fn control_send(conn: &Connection, actor: &Actor, args: ControlSend) -> Result<Value> {
    if !actor.is_director() {
        return Err(fail("forbidden", "sending controls requires the Director"));
    }
    if !super::enabled(conn, actor.fleet_id, "workflow")? {
        return Err(fail("unsupported", "workflow is disabled for this fleet"));
    }
    if args.transition != "assign-task" || args.text.trim().is_empty() {
        return Err(fail(
            "invalid_request",
            "control requires an assign-task transition and non-whitespace text",
        ));
    }
    let (recipient, task_id, task_revision): (i64, i64, i64) = conn
        .query_row(
            "SELECT o.member_id, t.task_id, t.revision FROM agent_workflows w
             JOIN agent_workflow_events e ON e.workflow_id=w.workflow_id AND e.sequence=w.revision
             JOIN agent_outbox o ON o.workflow_id=e.workflow_id AND o.sequence=e.sequence
             JOIN agent_tasks t ON t.workflow_id=w.workflow_id AND t.task_id=e.target_id
                AND t.member_id=o.member_id AND t.state='assigned'
             WHERE w.workflow_id=?1 AND w.revision=?2 AND w.fleet_id=?3 AND e.action=?4",
            params![
                args.workflow_id,
                args.expected_revision,
                actor.fleet_id,
                args.transition
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| fail("conflict", "no matching current assignment transition"))?;
    if let Some(evidence_id) = &args.evidence_id {
        let granted: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_evidence_grants g
             JOIN agent_evidence e USING(evidence_id)
             WHERE g.evidence_id=?1 AND g.task_id=?2 AND g.task_revision=?3 AND e.fleet_id=?4)",
            params![evidence_id, task_id, task_revision, actor.fleet_id],
            |row| row.get(0),
        )?;
        if !granted {
            return Err(fail(
                "forbidden",
                "evidence requires a current assignment grant",
            ));
        }
    }
    let message = insert_message_validated(conn, actor.member_id, recipient, &args.text)?;
    conn.execute(
        "INSERT INTO agent_message_controls(message_id,workflow_id,expected_revision,evidence_id)
         VALUES(?1,?2,?3,?4)",
        params![
            message.message_id,
            args.workflow_id,
            args.expected_revision,
            args.evidence_id
        ],
    )?;
    Ok(json!({"message_id": message.message_id}))
}

fn message_control(conn: &Connection, message_id: i64) -> Result<Option<Value>> {
    Ok(conn
        .prepare_cached(
            "SELECT c.workflow_id,c.expected_revision,e.action,c.evidence_id
             FROM agent_message_controls c JOIN agent_workflow_events e
               ON e.workflow_id=c.workflow_id AND e.sequence=c.expected_revision
             WHERE c.message_id=?1",
        )?
        .query_row([message_id], |row| {
            Ok(json!({
                "workflow_id": row.get::<_, i64>(0)?,
                "expected_revision": row.get::<_, i64>(1)?,
                "transition": row.get::<_, String>(2)?,
                "evidence_id": row.get::<_, Option<String>>(3)?,
            }))
        })
        .optional()?)
}

fn inbox(conn: &Connection, actor: &Actor, args: Inbox) -> Result<Value> {
    let (after, snapshot) = if let Some(cursor) = args.cursor {
        decode_cursor(conn, actor, &cursor)?
    } else {
        let snapshot = conn.query_row(
            "SELECT COALESCE(MAX(message_id),0) FROM messages WHERE to_member_id=?1",
            [actor.member_id],
            |row| row.get(0),
        )?;
        (0, snapshot)
    };
    let mut statement = conn.prepare(&format!(
        "SELECT {MESSAGE_COLUMNS} FROM messages
         WHERE to_member_id=?1 AND message_id>?2 AND message_id<=?3 ORDER BY message_id LIMIT ?4"
    ))?;
    let messages = statement
        .query_map(
            params![actor.member_id, after, snapshot, PAGE_SIZE as i64],
            map_message_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut items = Vec::with_capacity(messages.len());
    let mut bytes = 0;
    let mut inlined = 0;
    for message in &messages {
        let event_id = verified_message_event_id(conn, message)?;
        let control = message_control(conn, message.message_id)?;
        let kind = match (&control, event_id) {
            (Some(_), _) => "control",
            (_, Some(_)) => "runtime_event",
            _ => "message",
        };
        let mut item = json!({
            "version": 1, "message_id": message.message_id, "from_member_id": message.from_member_id,
            "to_member_id": message.to_member_id, "event_id": event_id,
            "kind": kind,
        });
        if let Some(control) = control {
            item["control"] = control;
        }
        if items.len() == inlined
            && inlined < INLINE_COUNT
            && bytes + message.text.len() <= INLINE_BYTES
            && kind == "message"
        {
            item["text"] = json!(message.text);
            bytes += message.text.len();
            inlined += 1;
        } else {
            item["lookup_message_id"] = json!(message.message_id);
            if message.text.len() > INLINE_BYTES {
                item["delivery_mode"] = json!("oversize");
            }
        }
        items.push(item);
    }
    let mut result = json!({"items": items});
    if let Some(last) = messages.last().filter(|last| last.message_id < snapshot) {
        result["cursor"] = json!(encode_cursor(conn, actor, last.message_id, snapshot)?);
    }
    Ok(result)
}

fn encode_cursor(conn: &Connection, actor: &Actor, after: i64, snapshot: i64) -> Result<String> {
    let generation: i64 = conn.query_row(
        "SELECT COALESCE((SELECT generation FROM agent_capabilities WHERE fleet_id=?1 AND name='messaging'),0)",
        [actor.fleet_id],
        |row| row.get(0),
    )?;
    let secret: String = conn.query_row(
        "SELECT secret FROM agent_inbox_cursor_key WHERE singleton=1",
        [],
        |row| row.get(0),
    )?;
    let position = format!("{after}.{snapshot}");
    let binding = json!([
        "inbox-v1",
        actor.fleet_id,
        actor.member_id,
        actor.run_id,
        actor.generation,
        generation,
        after,
        snapshot,
        secret
    ]);
    Ok(format!(
        "{position}.{}",
        crate::digest::sha256_hex(binding.to_string().as_bytes())
    ))
}

fn decode_cursor(conn: &Connection, actor: &Actor, cursor: &str) -> Result<(i64, i64)> {
    let stale = || {
        fail(
            "stale_cursor",
            "inbox cursor does not belong to this reader and snapshot",
        )
    };
    let mut fields = cursor.split('.');
    let after = fields
        .next()
        .and_then(|part| part.parse::<i64>().ok())
        .ok_or_else(stale)?;
    let snapshot = fields
        .next()
        .and_then(|part| part.parse::<i64>().ok())
        .ok_or_else(stale)?;
    if after <= 0 || snapshot <= after || encode_cursor(conn, actor, after, snapshot)? != cursor {
        return Err(stale());
    }
    Ok((after, snapshot))
}

fn reply(conn: &Connection, actor: &Actor, args: Reply) -> Result<Value> {
    if args.text.trim().is_empty() {
        return Err(fail(
            "invalid_request",
            "reply text must contain a non-whitespace character",
        ));
    }
    let inbound = conn.query_row(
        "SELECT m.from_member_id FROM messages m JOIN members sender ON sender.member_id=m.from_member_id
         JOIN members recipient ON recipient.member_id=m.to_member_id
         WHERE m.message_id=?1 AND m.to_member_id=?2 AND sender.fleet_id=?3 AND recipient.fleet_id=?3",
        params![args.inbound_message_id, actor.member_id, actor.fleet_id],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| fail("not_found", "inbound message not found for this actor"))?;
    let original = get_message(conn, args.inbound_message_id)?;
    verified_message_event_id(conn, &original)?;
    let message = insert_message_validated(conn, actor.member_id, inbound, &args.text)?;
    let mut receipt = crate::output::json::message_receipt(&message);
    receipt["message_id"] = json!(message.message_id);
    Ok(receipt)
}

fn explicit_input_waiting(conn: &Connection, run_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM member_input_operations WHERE run_id=?1
         AND state IN ('ready','in_progress','accepted','uncertain'))",
        [run_id],
        |row| row.get(0),
    )?)
}

fn preview_reserved(conn: &Connection, member_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE to_member_id=?1 AND preview_reserved_at IS NOT NULL)",
        [member_id], |row| row.get(0),
    )?)
}

fn insert_claim(
    conn: &Connection,
    actor: &Actor,
    run_id: i64,
    ids: &[i64],
    request_id: &str,
    mode: &str,
) -> Result<i64> {
    let claim_id: i64 = conn.query_row(
        "INSERT INTO agent_delivery_claims(fleet_id,member_id,run_id,generation,request_id,mode)
         VALUES(?1,?2,?3,?4,?5,?6) RETURNING claim_id",
        params![
            actor.fleet_id,
            actor.member_id,
            run_id,
            actor.generation,
            request_id,
            mode
        ],
        |row| row.get(0),
    )?;
    for id in ids {
        conn.execute(
            "INSERT INTO agent_delivery_items VALUES(?1,?2,'claimed')",
            params![claim_id, id],
        )?;
    }
    Ok(claim_id)
}

// The verified adapter holds recipient admission and checks the native editor before reserving.
#[allow(dead_code)]
pub(crate) fn reserve_claim(
    conn: &Connection,
    actor: &Actor,
    ids: &[i64],
    request_id: &str,
) -> Result<i64> {
    let run_id = active_run(conn, actor)?;
    let existing = conn
        .query_row(
            "SELECT claim_id FROM agent_delivery_claims WHERE run_id=?1 AND generation=?2
             AND request_id=?3 AND mode='frontend'",
            params![run_id, actor.generation, request_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(claim_id) = existing {
        if claim_items(conn, claim_id)?
            .iter()
            .map(|(id, _)| *id)
            .eq(ids.iter().copied())
        {
            return Ok(claim_id);
        }
        return Err(fail(
            "conflict",
            "claim request ID already binds a different batch",
        ));
    }
    if ids.is_empty() || ids.len() > INLINE_COUNT || request_id.trim().is_empty() {
        return Err(fail(
            "invalid_request",
            "claim requires a request ID and one to eight message IDs",
        ));
    }
    if explicit_input_waiting(conn, run_id)?
        || preview_reserved(conn, actor.member_id)?
        || oldest_queued_message(conn, actor.member_id)?.is_none()
    {
        return Err(fail(
            "busy",
            "recipient admission is held or has no eligible head",
        ));
    }
    let mut statement = conn.prepare(&format!(
        "SELECT {MESSAGE_COLUMNS} FROM messages m WHERE to_member_id=?1 AND status_state='queued'
         AND NOT EXISTS (SELECT 1 FROM agent_delivery_items i WHERE i.message_id=m.message_id AND i.disposition='delivered')
         ORDER BY message_id LIMIT ?2"
    ))?;
    let batch = statement
        .query_map(params![actor.member_id, ids.len() as i64], map_message_row)?
        .collect::<rusqlite::Result<Vec<MessageRecord>>>()?;
    if !batch
        .iter()
        .map(|message| message.message_id)
        .eq(ids.iter().copied())
    {
        return Err(fail(
            "conflict",
            "claim must match the contiguous queue head",
        ));
    }
    let mut bytes = 0;
    for message in batch {
        bytes += message.text.len();
        if awaiting_managed_ready(conn, message.message_id)? {
            return Err(fail("busy", "assignment is reserved for managed ready"));
        }
        if bytes > INLINE_BYTES
            || verified_message_event_id(conn, &message)?.is_some()
            || message_control(conn, message.message_id)?.is_some()
        {
            return Err(fail(
                "unsupported",
                "batch includes a message requiring exact lookup",
            ));
        }
    }
    insert_claim(conn, actor, run_id, ids, request_id, "frontend")
}

fn claim_items(conn: &Connection, claim_id: i64) -> Result<Vec<(i64, String)>> {
    let mut statement = conn.prepare(
        "SELECT message_id,disposition FROM agent_delivery_items WHERE claim_id=?1 ORDER BY message_id",
    )?;
    Ok(statement
        .query_map([claim_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

struct Claim {
    member_id: i64,
    run_id: i64,
    generation: i64,
    mode: String,
    native_submission_id: Option<String>,
}

fn claim_for_actor(conn: &Connection, actor: &Actor, claim_id: i64) -> Result<Claim> {
    conn.query_row(
        "SELECT member_id,run_id,generation,mode,native_submission_id FROM agent_delivery_claims
         WHERE claim_id=?1 AND fleet_id=?2 AND (member_id=?3 OR ?4)",
        params![
            claim_id,
            actor.fleet_id,
            actor.member_id,
            actor.is_director()
        ],
        |row| {
            Ok(Claim {
                member_id: row.get(0)?,
                run_id: row.get(1)?,
                generation: row.get(2)?,
                mode: row.get(3)?,
                native_submission_id: row.get(4)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| fail("not_found", "claim not found in actor scope"))
}

fn claim_show(conn: &Connection, actor: &Actor, claim_id: i64) -> Result<Value> {
    let claim = claim_for_actor(conn, actor, claim_id)?;
    let items: Vec<_> = claim_items(conn, claim_id)?
        .into_iter()
        .map(|(id, disposition)| json!({"message_id": id, "disposition": disposition}))
        .collect();
    let mut result = json!({"claim_id":claim_id,"member_id":claim.member_id,"run_id":claim.run_id,
        "generation":claim.generation,"mode":claim.mode,"items":items});
    if let Some(submission_id) = claim.native_submission_id {
        let mut statement = conn.prepare(
            "SELECT message_id,disposition FROM agent_delivery_observations
             WHERE claim_id=?1 ORDER BY message_id",
        )?;
        let observations = statement
            .query_map([claim_id], |row| {
                Ok(json!({"message_id": row.get::<_, i64>(0)?, "disposition": row.get::<_, String>(1)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        result["native_submission_id"] = json!(submission_id);
        result["observations"] = json!(observations);
    }
    Ok(result)
}

fn validate_outcomes(conn: &Connection, claim_id: i64, outcomes: &[(i64, &str)]) -> Result<()> {
    let prior = claim_items(conn, claim_id)?;
    if prior.is_empty()
        || !prior
            .iter()
            .map(|(id, _)| *id)
            .eq(outcomes.iter().map(|(id, _)| *id))
    {
        return Err(fail(
            "conflict",
            "settlement must cover the original batch in order",
        ));
    }
    let mut prefix = true;
    for ((_, current), &(_, next)) in prior.iter().zip(outcomes) {
        if !matches!(next, "delivered" | "released" | "uncertain")
            || (next == "delivered" && !prefix)
            || (matches!(current.as_str(), "delivered" | "released") && current != next)
        {
            return Err(fail(
                "conflict",
                "settlement must preserve final dispositions and the verified prefix",
            ));
        }
        prefix &= next == "delivered";
    }
    Ok(())
}

fn apply_settlement(conn: &Connection, claim_id: i64, outcomes: &[(i64, &str)]) -> Result<()> {
    validate_outcomes(conn, claim_id, outcomes)?;
    for &(id, disposition) in outcomes {
        conn.execute(
            "UPDATE agent_delivery_items SET disposition=?3 WHERE claim_id=?1 AND message_id=?2",
            params![claim_id, id, disposition],
        )?;
    }
    Ok(())
}

fn frontend_claim(conn: &Connection, actor: &Actor, claim_id: i64) -> Result<Claim> {
    let run_id = active_run(conn, actor)?;
    let claim = claim_for_actor(conn, actor, claim_id)?;
    if claim.member_id != actor.member_id
        || claim.run_id != run_id
        || claim.generation != actor.generation
        || claim.mode != "frontend"
    {
        return Err(fail(
            "forbidden",
            "claim belongs to a different admission owner",
        ));
    }
    Ok(claim)
}

#[allow(dead_code)]
pub(crate) fn settle_claim(
    conn: &Connection,
    actor: &Actor,
    claim_id: i64,
    outcomes: &[(i64, &str)],
) -> Result<()> {
    let claim = frontend_claim(conn, actor, claim_id)?;
    if claim.native_submission_id.is_some() {
        require_observations(conn, claim_id, outcomes)?;
    } else if outcomes
        .iter()
        .any(|(_, disposition)| *disposition != "released")
    {
        return Err(fail(
            "conflict",
            "an unbound claim permits only pre-attachment release",
        ));
    }
    apply_settlement(conn, claim_id, outcomes)
}

// A verified adapter binds the actual turn before attachment. A failed bind leaves the turn untouched.
#[allow(dead_code)]
pub(crate) fn bind_native_submission(
    conn: &Connection,
    actor: &Actor,
    claim_id: i64,
    submission_id: &str,
    ids: &[i64],
) -> Result<()> {
    let claim = frontend_claim(conn, actor, claim_id)?;
    if !super::enabled(conn, actor.fleet_id, "messaging")? {
        return Err(fail(
            "unsupported",
            "new native attachment requires enabled messaging",
        ));
    }
    let items = claim_items(conn, claim_id)?;
    if submission_id.trim().is_empty()
        || !items.iter().map(|(id, _)| *id).eq(ids.iter().copied())
        || items
            .iter()
            .any(|(_, disposition)| disposition != "claimed")
    {
        return Err(fail(
            "conflict",
            "native turn does not match the pending batch",
        ));
    }
    if let Some(bound) = claim.native_submission_id {
        return if bound == submission_id {
            Ok(())
        } else {
            Err(fail("conflict", "claim already binds a native turn"))
        };
    }
    let changed = conn.execute(
        "UPDATE agent_delivery_claims SET native_submission_id=?2 WHERE claim_id=?1
         AND NOT EXISTS (
            SELECT 1 FROM agent_delivery_claims WHERE run_id=?3 AND native_submission_id=?2
         )",
        params![claim_id, submission_id, claim.run_id],
    )?;
    if changed != 1 {
        return Err(fail("conflict", "native turn already belongs to a claim"));
    }
    Ok(())
}

// Record positive admission or zero-effect evidence. Unknown effects remain held for reconciliation.
#[allow(dead_code)]
pub(crate) fn observe_native_submission(
    conn: &Connection,
    actor: &Actor,
    claim_id: i64,
    submission_id: &str,
    outcomes: &[(i64, &str)],
) -> Result<()> {
    let claim = frontend_claim(conn, actor, claim_id)?;
    if claim.native_submission_id.as_deref() != Some(submission_id) {
        return Err(fail(
            "forbidden",
            "observation must come from the bound native turn",
        ));
    }
    validate_outcomes(conn, claim_id, outcomes)?;
    for &(id, disposition) in outcomes {
        if disposition != "uncertain" {
            let existing: Option<String> = conn.query_row(
                "SELECT disposition FROM agent_delivery_observations WHERE claim_id=?1 AND message_id=?2",
                params![claim_id,id],
                |row| row.get(0),
            ).optional()?;
            if let Some(existing) = existing {
                if existing != disposition {
                    return Err(fail(
                        "conflict",
                        "native observation conflicts with existing evidence",
                    ));
                }
                continue;
            }
            conn.execute(
                "INSERT INTO agent_delivery_observations VALUES(?1,?2,?3)",
                params![claim_id, id, disposition],
            )?;
        }
    }
    Ok(())
}

fn require_observations(conn: &Connection, claim_id: i64, outcomes: &[(i64, &str)]) -> Result<()> {
    for &(id, disposition) in outcomes {
        if disposition == "uncertain" {
            continue;
        }
        let observed: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_delivery_observations
             WHERE claim_id=?1 AND message_id=?2 AND disposition=?3)",
            params![claim_id, id, disposition],
            |row| row.get(0),
        )?;
        if !observed {
            return Err(fail(
                "uncertain",
                "authoritative disposition evidence is unavailable",
            ));
        }
    }
    Ok(())
}

fn reconcile(conn: &Connection, actor: &Actor, args: Reconcile) -> Result<Value> {
    if !actor.is_director() {
        return Err(fail(
            "forbidden",
            "reconciliation requires the current director",
        ));
    }
    if actor.generation != args.expected_owner_generation {
        return Err(fail("conflict", "director ownership changed"));
    }
    let claim = claim_for_actor(conn, actor, args.claim_id)?;
    if claim.native_submission_id.as_deref() != Some(args.native_submission_id.as_str()) {
        return Err(fail(
            "uncertain",
            "matching verified native submission is unavailable",
        ));
    }
    let outcomes = args
        .items
        .iter()
        .map(|item| (item.message_id, item.disposition.as_str()))
        .collect::<Vec<_>>();
    require_observations(conn, args.claim_id, &outcomes)?;
    apply_settlement(conn, args.claim_id, &outcomes)?;
    claim_show(conn, actor, args.claim_id)
}

#[cfg(test)]
mod tests {
    use rusqlite::{Connection, TransactionBehavior};
    use serde_json::{Value, json};

    use super::{
        bind_native_submission, handle, observe_native_submission, preauthorize, reserve_claim,
        settle_claim,
    };
    use crate::agent::{Actor, execute};
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::broker::members::test_support::register;
    use crate::broker::messaging::{
        awaiting_managed_ready, get_message, oldest_queued_message, send_message,
    };
    use crate::broker::runtime::test_support::Fixture;
    use crate::error::CafleetError;

    const EXACT_TEXT: &str = "  日本語\nline two\t\n";

    fn member(fixture: &Fixture) -> Actor {
        Actor {
            fleet_id: fixture.fleet,
            member_id: fixture.member,
            director_id: fixture.director,
            run_id: Some(fixture.run.run_id),
            generation: 1,
            operator: false,
        }
    }

    fn director(fixture: &Fixture) -> Actor {
        Actor {
            member_id: fixture.director,
            run_id: None,
            ..member(fixture)
        }
    }

    fn transaction<T>(
        conn: &mut Connection,
        action: impl FnOnce(&Connection) -> Result<T, CafleetError>,
    ) -> Result<T, CafleetError> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = action(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    fn invoke(
        conn: &mut Connection,
        actor: &Actor,
        operation: &str,
        request_id: &str,
        params: Value,
    ) -> Result<Value, CafleetError> {
        transaction(conn, |conn| {
            handle(conn, actor, operation, &params, request_id)
        })
    }

    fn request(actor: &Actor, request_id: &str, params: Value) -> Value {
        json!({"version": 1, "request_id": request_id, "fleet_id": actor.fleet_id, "params": params})
    }

    fn enable_messaging(fixture: &mut Fixture) {
        set_messaging(fixture, "enable-messaging", "enabled", 0);
    }

    fn set_messaging(fixture: &mut Fixture, request_id: &str, state: &str, generation: i64) {
        let actor = director(fixture);
        execute(
            &mut fixture.conn,
            &actor,
            "capability",
            &request(
                &actor,
                request_id,
                json!({
                    "name": "messaging", "state": state, "expected_generation": generation
                }),
            ),
        )
        .unwrap();
    }

    fn open_workflow(fixture: &mut Fixture) -> (i64, i64) {
        let actor = director(fixture);
        let path = fixture._dir.path().join("absent.md");
        let opened = transaction(&mut fixture.conn, |conn| {
            crate::agent::workflow::handle(
                conn,
                &actor,
                "workflow-open",
                &json!({
                    "kind": "create",
                    "entry_mode": "fresh",
                    "path": path,
                    "document_condition": "absent"
                }),
                "open-workflow",
            )
        })
        .unwrap();
        (id(&opened, "workflow_id"), id(&opened, "revision"))
    }

    fn id(result: &Value, field: &str) -> i64 {
        result[field]
            .as_i64()
            .unwrap_or_else(|| panic!("Expected integer {field} in {result}"))
    }

    fn control_fixture() -> (Fixture, Value, Value) {
        let mut fixture = Fixture::new();
        fixture.activate();
        enable_messaging(&mut fixture);
        let director = director(&fixture);
        execute(
            &mut fixture.conn,
            &director,
            "capability",
            &request(
                &director,
                "enable-workflow",
                json!({"name": "workflow", "state": "enabled", "expected_generation": 0}),
            ),
        )
        .unwrap();

        let document = b"# Assignment\n\n**Status**: Approved\n\n## Implementation\n\n### Step 1: Test\n\n- [ ] Test the assignment. <!-- completed: -->\n";
        let path = fixture._dir.path().join("approved.md");
        std::fs::write(&path, document).unwrap();
        let opened = execute(
            &mut fixture.conn,
            &director,
            "workflow-open",
            &request(
                &director,
                "open-control-workflow",
                json!({
                    "kind": "execute", "entry_mode": "execute", "path": path,
                    "document_condition": {"digest": crate::digest::sha256_hex(document)},
                    "review_base": "0123456789abcdef0123456789abcdef01234567"
                }),
            ),
        )
        .unwrap();
        let workflow_id = id(&opened, "workflow_id");
        let view = execute(
            &mut fixture.conn,
            &director,
            "workflow-view",
            &request(
                &director,
                "control-view",
                json!({"workflow_id": workflow_id}),
            ),
        )
        .unwrap();
        let evidence = execute(
            &mut fixture.conn,
            &director,
            "evidence-publish",
            &request(
                &director,
                "publish-assignment",
                json!({"kind": "assignment", "scope": "assignment", "text": EXACT_TEXT}),
            ),
        )
        .unwrap();
        let assignment = json!({
            "action": "assign-task", "workflow_id": workflow_id,
            "target_id": view["tasks"][0]["task_id"],
            "expected_workflow_revision": view["revision"],
            "expected_task_revision": view["tasks"][0]["revision"],
            "payload": {
                "member_id": fixture.member, "role": "tester",
                "assignment_evidence_id": evidence["evidence_id"]
            }
        });
        let assigned = execute(
            &mut fixture.conn,
            &director,
            "workflow-transition",
            &request(&director, "assign-control-task", assignment.clone()),
        )
        .unwrap();
        let control = json!({
            "workflow_id": workflow_id, "expected_revision": assigned["revision"],
            "transition": "assign-task", "text": EXACT_TEXT,
            "evidence_id": evidence["evidence_id"]
        });
        (fixture, assignment, control)
    }

    #[test]
    fn inbox_distinguishes_committed_control_from_identical_ordinary_text_after_reopen() {
        let (mut fixture, _, control) = control_fixture();
        let director = director(&fixture);
        let assignee = member(&fixture);
        let ordinary = send_message(
            &mut fixture.conn,
            director.member_id,
            assignee.member_id,
            EXACT_TEXT,
        )
        .unwrap();
        let send = request(&director, "send-control", control.clone());
        let sent = execute(&mut fixture.conn, &director, "control-send", &send).unwrap();
        let mut reopened = Connection::open(fixture.conn.path().unwrap()).unwrap();
        assert_eq!(
            execute(&mut reopened, &director, "control-send", &send).unwrap(),
            sent
        );
        let mut changed = send.clone();
        changed["params"]["text"] = json!("changed control text");
        let error = execute(&mut reopened, &director, "control-send", &changed).unwrap_err();
        assert!(error.message().starts_with("conflict:"), "{error}");

        let message_id = id(&sent, "message_id");
        let inbox = execute(
            &mut reopened,
            &assignee,
            "inbox",
            &request(&assignee, "control-inbox", json!({})),
        )
        .unwrap();
        let items = inbox["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "each successful send creates one item");
        assert_eq!(items[0]["message_id"], ordinary.message_id);
        assert_eq!(items[0]["kind"], "message");
        assert!(items[0]["control"].is_null());
        assert_eq!(items[0]["text"], EXACT_TEXT);
        assert_eq!(items[1]["message_id"], message_id);
        assert_eq!(items[1]["kind"], "control");
        assert_eq!(items[1]["control"]["workflow_id"], control["workflow_id"]);
        assert_eq!(
            items[1]["control"]["expected_revision"],
            control["expected_revision"]
        );
        assert_eq!(items[1]["control"]["transition"], "assign-task");
        assert_eq!(items[1]["control"]["evidence_id"], control["evidence_id"]);
        assert_eq!(items[1]["from_member_id"], director.member_id);
        assert_eq!(items[1]["to_member_id"], assignee.member_id);
        assert_eq!(get_message(&reopened, message_id).unwrap().text, EXACT_TEXT);
        let evidence = execute(
            &mut reopened,
            &assignee,
            "evidence-read",
            &request(
                &assignee,
                "read-assignment",
                json!({"evidence_id": items[1]["control"]["evidence_id"]}),
            ),
        )
        .unwrap();
        assert_eq!(evidence["text"], EXACT_TEXT);

        let peer = Actor {
            member_id: register(&mut reopened, assignee.fleet_id, "peer", Some("%3")),
            run_id: None,
            ..assignee
        };
        let inbox = execute(
            &mut reopened,
            &peer,
            "inbox",
            &request(&peer, "peer-inbox", json!({})),
        )
        .unwrap();
        assert_eq!(inbox["items"], json!([]));
    }

    #[test]
    fn control_send_requires_current_transition_and_current_task_evidence_grant() {
        let (mut fixture, mut assignment, control) = control_fixture();
        let director = director(&fixture);
        let assignee = member(&fixture);
        assignment["expected_workflow_revision"] = control["expected_revision"].clone();
        assignment["expected_task_revision"] = json!(id(&assignment, "expected_task_revision") + 1);
        assignment["payload"]
            .as_object_mut()
            .unwrap()
            .remove("assignment_evidence_id");
        let reassigned = execute(
            &mut fixture.conn,
            &director,
            "workflow-transition",
            &request(&director, "reassign-control-task", assignment),
        )
        .unwrap();
        let mut expired_grant = control.clone();
        expired_grant["expected_revision"] = reassigned["revision"].clone();
        let mut current = expired_grant.clone();
        current.as_object_mut().unwrap().remove("evidence_id");
        let mut wrong_transition = current.clone();
        wrong_transition["transition"] = json!("submit-task");
        for (case, params) in [
            ("stale workflow revision", control),
            ("grant for previous task revision", expired_grant),
            ("mismatched event action", wrong_transition),
        ] {
            assert!(
                execute(
                    &mut fixture.conn,
                    &director,
                    "control-send",
                    &request(&director, "send-current-control", params),
                )
                .is_err(),
                "{case}"
            );
            assert!(
                oldest_queued_message(&fixture.conn, assignee.member_id)
                    .unwrap()
                    .is_none(),
                "{case}"
            );
        }
        let sent = execute(
            &mut fixture.conn,
            &director,
            "control-send",
            &request(&director, "send-current-control", current),
        )
        .unwrap();
        assert_eq!(
            oldest_queued_message(&fixture.conn, assignee.member_id)
                .unwrap()
                .unwrap()
                .message_id,
            id(&sent, "message_id")
        );
    }

    #[test]
    fn control_send_fences_members_fleets_and_disabled_capabilities() {
        let (mut fixture, _, control) = control_fixture();
        let director = director(&fixture);
        let assignee = member(&fixture);
        let mut wrong_fleet = request(&director, "wrong-fleet", control.clone());
        let (foreign_fleet, _) = create_fleet_fixture(&mut fixture.conn, "foreign-control");
        wrong_fleet["fleet_id"] = json!(foreign_fleet);
        let member_request = request(&assignee, "member-control", control.clone());
        for (case, actor, envelope) in [
            ("wrong fleet", &director, wrong_fleet),
            ("member sender", &assignee, member_request),
        ] {
            let error = execute(&mut fixture.conn, actor, "control-send", &envelope).unwrap_err();
            assert!(error.message().starts_with("forbidden:"), "{case}: {error}");
        }

        let send = request(&director, "gated-control", control);
        for name in ["messaging", "workflow"] {
            execute(
                &mut fixture.conn,
                &director,
                "capability",
                &request(
                    &director,
                    &format!("disable-{name}"),
                    json!({"name": name, "state": "disabled", "expected_generation": 1}),
                ),
            )
            .unwrap();
            let error = execute(&mut fixture.conn, &director, "control-send", &send).unwrap_err();
            assert!(
                error.message().starts_with("unsupported:"),
                "{name}: {error}"
            );
            execute(
                &mut fixture.conn,
                &director,
                "capability",
                &request(
                    &director,
                    &format!("restore-{name}"),
                    json!({"name": name, "state": "enabled", "expected_generation": 2}),
                ),
            )
            .unwrap();
        }
        assert!(
            oldest_queued_message(&fixture.conn, assignee.member_id)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn ready_delivers_and_acknowledges_exact_authorized_head() {
        let mut fixture = Fixture::new();
        fixture.activate();
        enable_messaging(&mut fixture);
        let actor = member(&fixture);
        let (workflow_id, revision) = open_workflow(&mut fixture);
        transaction(&mut fixture.conn, |conn| {
            preauthorize(
                conn,
                actor.member_id,
                actor.run_id.unwrap(),
                workflow_id,
                revision,
                None,
                EXACT_TEXT,
            )
        })
        .unwrap();
        let assignment = oldest_queued_message(&fixture.conn, actor.member_id)
            .unwrap()
            .unwrap();

        let ready_request = request(&actor, "direct-ready", json!({"workflow_id": workflow_id}));
        let ready = execute(&mut fixture.conn, &actor, "ready", &ready_request).unwrap();
        assert_eq!(ready["delivery_mode"], "direct");
        assert_eq!(ready["assignment_message_id"], assignment.message_id);
        assert_eq!(ready["assignment_text"], EXACT_TEXT);
        let ready_message = get_message(&fixture.conn, id(&ready, "message_id")).unwrap();
        assert_eq!(ready_message.from_member_id, actor.member_id);
        assert_eq!(ready_message.to_member_id, actor.director_id);
        assert_eq!(ready_message.text, "ready");
        let mut reopened = Connection::open(fixture.conn.path().unwrap()).unwrap();
        assert_eq!(
            execute(&mut reopened, &actor, "ready", &ready_request).unwrap(),
            ready
        );
        let alternate = request(
            &actor,
            "alternate-ready",
            json!({"workflow_id": workflow_id}),
        );
        let error = execute(&mut reopened, &actor, "ready", &alternate).unwrap_err();
        assert!(error.message().starts_with("conflict"), "{error}");
        let ready_count: i64 = reopened
            .query_row(
                "SELECT count(*) FROM messages WHERE from_member_id=?1 AND to_member_id=?2",
                [actor.member_id, actor.director_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(ready_count, 1);

        invoke(
            &mut reopened,
            &actor,
            "assignment-ack",
            "assignment-ack",
            json!({
                "ready_request_id": "direct-ready",
                "assignment_delivery_receipt_id": id(&ready, "assignment_delivery_receipt_id")
            }),
        )
        .unwrap();
        assert!(
            oldest_queued_message(&reopened, actor.member_id)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            get_message(&reopened, assignment.message_id).unwrap(),
            assignment
        );
    }

    #[test]
    fn ready_keeps_an_assignment_behind_an_earlier_head() {
        let mut fixture = Fixture::new();
        fixture.activate();
        let actor = member(&fixture);
        let (workflow_id, revision) = open_workflow(&mut fixture);
        let head = send_message(
            &mut fixture.conn,
            actor.director_id,
            actor.member_id,
            "earlier",
        )
        .unwrap();
        transaction(&mut fixture.conn, |conn| {
            preauthorize(
                conn,
                actor.member_id,
                actor.run_id.unwrap(),
                workflow_id,
                revision,
                None,
                EXACT_TEXT,
            )
        })
        .unwrap();

        let ready = invoke(
            &mut fixture.conn,
            &actor,
            "ready",
            "generic-ready",
            json!({"workflow_id": workflow_id}),
        )
        .unwrap();
        assert_eq!(ready["delivery_mode"], "generic");
        assert!(ready.get("assignment_message_id").is_none());
        assert_eq!(
            oldest_queued_message(&fixture.conn, actor.member_id).unwrap(),
            Some(head)
        );
    }

    #[test]
    fn disabling_messaging_requeues_unbound_claim_and_expires_preauthorization() {
        let mut fixture = Fixture::new();
        fixture.activate();
        enable_messaging(&mut fixture);
        let actor = member(&fixture);
        let (workflow_id, revision) = open_workflow(&mut fixture);
        let head = send_message(
            &mut fixture.conn,
            actor.director_id,
            actor.member_id,
            "unbound claim head",
        )
        .unwrap();
        transaction(&mut fixture.conn, |conn| {
            preauthorize(
                conn,
                actor.member_id,
                actor.run_id.unwrap(),
                workflow_id,
                revision,
                None,
                EXACT_TEXT,
            )
        })
        .unwrap();
        let inbox = invoke(
            &mut fixture.conn,
            &actor,
            "inbox",
            "before-disable",
            json!({}),
        )
        .unwrap();
        let assignment_id = id(&inbox["items"][1], "message_id");
        assert!(awaiting_managed_ready(&fixture.conn, assignment_id).unwrap());
        let claim = transaction(&mut fixture.conn, |conn| {
            reserve_claim(conn, &actor, &[head.message_id], "before-disable")
        })
        .unwrap();
        assert!(
            oldest_queued_message(&fixture.conn, actor.member_id)
                .unwrap()
                .is_none()
        );

        set_messaging(&mut fixture, "disable-messaging", "disabled", 1);
        assert_eq!(
            oldest_queued_message(&fixture.conn, actor.member_id).unwrap(),
            Some(head.clone())
        );
        set_messaging(&mut fixture, "reenable-messaging", "enabled", 2);
        assert!(!awaiting_managed_ready(&fixture.conn, assignment_id).unwrap());
        let next_claim = transaction(&mut fixture.conn, |conn| {
            reserve_claim(
                conn,
                &actor,
                &[head.message_id, assignment_id],
                "after-reenable",
            )
        })
        .unwrap();
        assert_ne!(next_claim, claim);
        assert_eq!(
            get_message(&fixture.conn, assignment_id).unwrap().text,
            EXACT_TEXT
        );
    }

    #[test]
    fn inbox_pages_preserve_order_fidelity_and_reader_scope() {
        let mut fixture = Fixture::new();
        let actor = member(&fixture);
        let director = director(&fixture);
        let peer = register(&mut fixture.conn, actor.fleet_id, "peer", Some("%3"));
        let foreign = send_message(&mut fixture.conn, actor.director_id, peer, "for peer").unwrap();
        let messages: Vec<_> = (0..33)
            .map(|_| {
                send_message(
                    &mut fixture.conn,
                    actor.director_id,
                    actor.member_id,
                    EXACT_TEXT,
                )
                .unwrap()
            })
            .collect();

        let first = invoke(&mut fixture.conn, &actor, "inbox", "inbox-first", json!({})).unwrap();
        let cursor = first["cursor"].as_str().expect("first-page continuation");
        let items = first["items"].as_array().unwrap();
        assert!(!items.is_empty() && items.len() <= 32);
        for (item, expected) in items.iter().zip(&messages) {
            assert_eq!(item["message_id"], expected.message_id);
            if let Some(text) = item.get("text") {
                assert_eq!(text, EXACT_TEXT);
            }
            assert_eq!(item["from_member_id"], actor.director_id);
            assert_eq!(item["to_member_id"], actor.member_id);
        }
        let mut writer = Connection::open(fixture.conn.path().unwrap()).unwrap();
        send_message(
            &mut writer,
            actor.director_id,
            actor.member_id,
            "later arrival",
        )
        .unwrap();
        let next = invoke(
            &mut fixture.conn,
            &actor,
            "inbox",
            "inbox-next",
            json!({"cursor": cursor}),
        )
        .unwrap();
        let remaining = next["items"].as_array().unwrap();
        assert_eq!(remaining.len(), messages.len() - items.len());
        for (item, expected) in remaining.iter().zip(&messages[items.len()..]) {
            assert_eq!(item["message_id"], expected.message_id);
        }
        assert!(next["cursor"].is_null());
        assert_eq!(items[0]["text"], EXACT_TEXT);
        let error = invoke(
            &mut fixture.conn,
            &director,
            "inbox",
            "wrong-reader",
            json!({"cursor": cursor}),
        )
        .unwrap_err();
        assert!(error.message().starts_with("stale_cursor"), "{error}");
        assert_eq!(
            oldest_queued_message(&fixture.conn, actor.member_id).unwrap(),
            messages.first().cloned()
        );
        assert_eq!(
            oldest_queued_message(&fixture.conn, peer).unwrap(),
            Some(foreign)
        );
    }

    #[test]
    fn reply_replays_the_same_queued_message_after_reopen() {
        let mut fixture = Fixture::new();
        fixture.activate();
        enable_messaging(&mut fixture);
        let actor = member(&fixture);
        let original = send_message(
            &mut fixture.conn,
            actor.director_id,
            actor.member_id,
            "question",
        )
        .unwrap();
        let request = request(
            &actor,
            "reply-key",
            json!({
                "inbound_message_id": original.message_id, "text": EXACT_TEXT
            }),
        );
        let first = execute(&mut fixture.conn, &actor, "reply", &request).unwrap();
        let mut reopened = Connection::open(fixture.conn.path().unwrap()).unwrap();
        assert_eq!(
            execute(&mut reopened, &actor, "reply", &request).unwrap(),
            first
        );
        let reply = get_message(&reopened, id(&first, "message_id")).unwrap();
        assert_eq!(reply.from_member_id, actor.member_id);
        assert_eq!(reply.to_member_id, actor.director_id);
        assert_eq!(reply.text, EXACT_TEXT);
        assert_eq!(
            oldest_queued_message(&reopened, actor.director_id).unwrap(),
            Some(reply)
        );
        let count: i64 = reopened
            .query_row(
                "SELECT count(*) FROM messages WHERE from_member_id=?1 AND to_member_id=?2",
                [actor.member_id, actor.director_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn reply_rejects_a_message_for_another_recipient_or_fleet() {
        let mut fixture = Fixture::new();
        let actor = member(&fixture);
        let peer = register(&mut fixture.conn, actor.fleet_id, "peer", Some("%3"));
        let other_recipient =
            send_message(&mut fixture.conn, actor.director_id, peer, "for peer").unwrap();
        let (_, foreign_director) = create_fleet_fixture(&mut fixture.conn, "another-fleet");
        let other_fleet = send_message(
            &mut fixture.conn,
            foreign_director,
            foreign_director,
            "foreign",
        )
        .unwrap();
        for (case, message) in [
            ("wrong-recipient", other_recipient),
            ("wrong-fleet", other_fleet),
        ] {
            assert!(
                invoke(
                    &mut fixture.conn,
                    &actor,
                    "reply",
                    case,
                    json!({"inbound_message_id": message.message_id, "text": EXACT_TEXT}),
                )
                .is_err(),
                "{case}"
            );
        }
        let outgoing_count: i64 = fixture
            .conn
            .query_row(
                "SELECT count(*) FROM messages WHERE from_member_id=?1",
                [actor.member_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(outgoing_count, 0);
    }

    #[test]
    fn claim_replays_after_reopen_and_releases_only_the_untouched_suffix() {
        let mut fixture = Fixture::new();
        fixture.activate();
        enable_messaging(&mut fixture);
        let actor = member(&fixture);
        let first = send_message(
            &mut fixture.conn,
            actor.director_id,
            actor.member_id,
            "first",
        )
        .unwrap();
        let second = send_message(
            &mut fixture.conn,
            actor.director_id,
            actor.member_id,
            "second",
        )
        .unwrap();
        let ids = [first.message_id, second.message_id];
        let claim = transaction(&mut fixture.conn, |conn| {
            reserve_claim(conn, &actor, &ids, "batch")
        })
        .unwrap();
        let mut reopened = Connection::open(fixture.conn.path().unwrap()).unwrap();
        assert_eq!(
            transaction(&mut reopened, |conn| reserve_claim(
                conn, &actor, &ids, "batch"
            ))
            .unwrap(),
            claim,
        );
        assert!(
            transaction(&mut reopened, |conn| {
                reserve_claim(conn, &actor, &ids[..1], "overlap")
            })
            .is_err()
        );
        transaction(&mut reopened, |conn| {
            let submission = "native-batch";
            let outcomes = [(ids[0], "delivered"), (ids[1], "released")];
            bind_native_submission(conn, &actor, claim, submission, &ids)?;
            observe_native_submission(conn, &actor, claim, submission, &outcomes)?;
            settle_claim(conn, &actor, claim, &outcomes)
        })
        .unwrap();

        let shown = invoke(
            &mut reopened,
            &actor,
            "claim-show",
            "claim-state",
            json!({"claim_id": claim}),
        )
        .unwrap();
        let items = shown["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["message_id"], ids[0]);
        assert_eq!(items[0]["disposition"], "delivered");
        assert_eq!(items[1]["message_id"], ids[1]);
        assert_eq!(items[1]["disposition"], "released");
        assert_eq!(get_message(&reopened, ids[0]).unwrap(), first);
        assert_eq!(
            oldest_queued_message(&reopened, actor.member_id).unwrap(),
            Some(second)
        );
    }

    #[test]
    fn uncertain_claim_fences_later_messages_until_observed_reconciliation() {
        let mut fixture = Fixture::new();
        fixture.activate();
        enable_messaging(&mut fixture);
        let actor = member(&fixture);
        let director = director(&fixture);
        let submission = "native-turn";
        let ids = ["accepted", "unknown", "following"].map(|text| {
            send_message(&mut fixture.conn, actor.director_id, actor.member_id, text)
                .unwrap()
                .message_id
        });
        let claim = transaction(&mut fixture.conn, |conn| {
            reserve_claim(conn, &actor, &ids[..2], "partially-observed")
        })
        .unwrap();
        transaction(&mut fixture.conn, |conn| {
            bind_native_submission(conn, &actor, claim, submission, &ids[..2])?;
            let outcomes = [(ids[0], "delivered"), (ids[1], "uncertain")];
            observe_native_submission(conn, &actor, claim, submission, &outcomes)?;
            settle_claim(conn, &actor, claim, &outcomes)
        })
        .unwrap();

        let mut reopened = Connection::open(fixture.conn.path().unwrap()).unwrap();
        let shown = invoke(
            &mut reopened,
            &actor,
            "claim-show",
            "claim-recovery",
            json!({"claim_id": claim}),
        )
        .unwrap();
        assert_eq!(shown["items"][1]["message_id"], ids[1]);
        assert_eq!(shown["items"][1]["disposition"], "uncertain");
        assert!(
            transaction(&mut reopened, |conn| {
                reserve_claim(conn, &actor, &ids[1..], "fresh-batch")
            })
            .is_err()
        );

        let reconcile = |native_submission_id, released_id| {
            json!({
                "claim_id": claim,
                "expected_owner_generation": director.generation,
                "native_submission_id": native_submission_id,
                "items": [
                    {"message_id": ids[0], "disposition": "delivered"},
                    {"message_id": released_id, "disposition": "released"}
                ]
            })
        };
        let error = invoke(
            &mut reopened,
            &director,
            "claim-reconcile",
            "without-observation",
            reconcile(submission, ids[1]),
        )
        .unwrap_err();
        assert!(error.message().starts_with("uncertain"), "{error}");
        transaction(&mut reopened, |conn| {
            observe_native_submission(
                conn,
                &actor,
                claim,
                submission,
                &[(ids[0], "delivered"), (ids[1], "released")],
            )
        })
        .unwrap();
        for (case, submitted, released) in [
            ("forged-submission", "other-turn", ids[1]),
            ("forged-message", submission, ids[2]),
        ] {
            let error = invoke(
                &mut reopened,
                &director,
                "claim-reconcile",
                case,
                reconcile(submitted, released),
            )
            .unwrap_err();
            assert!(error.message().starts_with("uncertain"), "{case}: {error}");
            assert!(
                oldest_queued_message(&reopened, actor.member_id)
                    .unwrap()
                    .is_none(),
                "{case}"
            );
        }
        let settled = invoke(
            &mut reopened,
            &director,
            "claim-reconcile",
            "observed-reconciliation",
            reconcile(submission, ids[1]),
        )
        .unwrap();
        assert_eq!(settled["items"][1]["disposition"], "released");
        assert_eq!(
            oldest_queued_message(&reopened, actor.member_id)
                .unwrap()
                .unwrap()
                .message_id,
            ids[1]
        );
    }
}
