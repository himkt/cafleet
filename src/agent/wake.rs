use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};

use super::{Actor, fail};
use crate::error::Result;
use crate::runtime::{ProcessIdentity, io_error};

const STALL_MS: i64 = 120_000;
const PROBE_WRAPPER: &str = "
IFS= read -r gate
if [ \"$gate\" = release ]; then
    exec /usr/bin/true
fi
exit 125
";

pub(crate) const SCHEMA: &str = "
CREATE TABLE agent_wake_events (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    fleet_id INTEGER NOT NULL REFERENCES fleets(fleet_id),
    member_id INTEGER NOT NULL REFERENCES members(member_id),
    event_id TEXT NOT NULL,
    acknowledged INTEGER NOT NULL DEFAULT 0 CHECK(acknowledged IN (0, 1)),
    UNIQUE(fleet_id, member_id, event_id)
);
CREATE INDEX agent_wake_pending ON agent_wake_events(fleet_id, member_id, sequence)
    WHERE acknowledged = 0;
CREATE TABLE agent_wake_goals (
    fleet_id INTEGER NOT NULL REFERENCES fleets(fleet_id),
    member_id INTEGER NOT NULL REFERENCES members(member_id),
    run_key INTEGER NOT NULL,
    owner_generation INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    active INTEGER NOT NULL CHECK(active IN (0, 1)),
    PRIMARY KEY(fleet_id, member_id, run_key, owner_generation)
);
CREATE TABLE agent_wake_deliveries (
    wake_id INTEGER PRIMARY KEY AUTOINCREMENT,
    fleet_id INTEGER NOT NULL REFERENCES fleets(fleet_id),
    member_id INTEGER NOT NULL REFERENCES members(member_id),
    run_key INTEGER NOT NULL,
    owner_generation INTEGER NOT NULL,
    goal_generation INTEGER NOT NULL,
    through_sequence INTEGER NOT NULL REFERENCES agent_wake_events(sequence),
    state TEXT NOT NULL CHECK(state IN ('reserved', 'submitted', 'acknowledged'))
);
CREATE UNIQUE INDEX agent_wake_single_delivery ON agent_wake_deliveries(fleet_id, member_id)
    WHERE state IN ('reserved', 'submitted');
CREATE TABLE agent_wake_stalls (
    episode INTEGER PRIMARY KEY AUTOINCREMENT,
    fleet_id INTEGER NOT NULL REFERENCES fleets(fleet_id),
    member_id INTEGER NOT NULL REFERENCES members(member_id),
    run_key INTEGER NOT NULL,
    owner_generation INTEGER NOT NULL,
    receipt TEXT NOT NULL,
    deadline_ms INTEGER NOT NULL,
    emitted INTEGER NOT NULL DEFAULT 0 CHECK(emitted IN (0, 1)),
    UNIQUE(fleet_id, member_id)
);
CREATE TABLE agent_wake_commands (
    fleet_id INTEGER NOT NULL REFERENCES fleets(fleet_id),
    member_id INTEGER NOT NULL REFERENCES members(member_id),
    run_key INTEGER NOT NULL,
    owner_generation INTEGER NOT NULL,
    execution_id TEXT NOT NULL,
    receipt TEXT NOT NULL,
    child_pid INTEGER NOT NULL,
    child_start TEXT NOT NULL,
    result TEXT,
    PRIMARY KEY(fleet_id, member_id, run_key, owner_generation, execution_id)
);
";

#[derive(serde::Serialize)]
pub(crate) struct Wake {
    pub(crate) wake_id: i64,
    pub(crate) sequences: Vec<i64>,
}

fn atomic<T>(conn: &Connection, operation: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    if !conn.is_autocommit() {
        return operation(conn);
    }
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let result = operation(&tx)?;
    tx.commit()?;
    Ok(result)
}

fn run_key(actor: &Actor) -> i64 {
    actor.run_id.unwrap_or(0)
}

pub(crate) fn publish_wake(
    conn: &Connection,
    fleet_id: i64,
    member_id: i64,
    event_id: &str,
) -> Result<i64> {
    if event_id.is_empty() {
        return Err(fail("invalid_request", "a wake event requires an identity"));
    }
    conn.query_row(
        "INSERT INTO agent_wake_events(fleet_id, member_id, event_id)
         SELECT fleet_id, member_id, ?3 FROM members WHERE fleet_id = ?1 AND member_id = ?2
         ON CONFLICT(fleet_id, member_id, event_id) DO UPDATE SET event_id = excluded.event_id
         RETURNING sequence",
        params![fleet_id, member_id, event_id],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| fail("forbidden", "wake recipient is outside the fleet"))
}

pub(crate) fn observe_assignment(
    conn: &Connection,
    fleet_id: i64,
    member_id: i64,
    receipt: &str,
    now_ms: i64,
    observation: &str,
) -> Result<()> {
    let Some((run_id, director_id)) = conn
        .query_row(
            "SELECT run_id, director_member_id FROM member_runs
         WHERE fleet_id = ?1 AND member_id = ?2 AND status IN ('running', 'degraded')",
            params![fleet_id, member_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
    else {
        return Ok(());
    };
    let actor = Actor {
        fleet_id,
        member_id,
        director_id,
        run_id: Some(run_id),
        generation: super::handover::generation(conn, fleet_id)?,
        operator: false,
    };
    observe_stall(conn, &actor, receipt, now_ms, observation)?;
    Ok(())
}

pub(crate) fn tick_stall(conn: &Connection, actor: &Actor, now_ms: i64) -> Result<()> {
    let receipt: Option<String> = conn
        .query_row(
            "SELECT receipt FROM agent_wake_stalls WHERE fleet_id = ?1 AND member_id = ?2
           AND run_key = ?3 AND owner_generation = ?4 AND deadline_ms <= ?5 AND emitted = 0",
            params![
                actor.fleet_id,
                actor.member_id,
                run_key(actor),
                actor.generation,
                now_ms
            ],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(receipt) = receipt {
        observe_stall(conn, actor, &receipt, now_ms, "timer")?;
    }
    Ok(())
}

pub(crate) fn latest_pending(
    conn: &Connection,
    fleet_id: i64,
    member_id: i64,
) -> Result<Option<i64>> {
    Ok(conn.query_row(
        "SELECT max(sequence) FROM agent_wake_events
         WHERE fleet_id = ?1 AND member_id = ?2 AND acknowledged = 0",
        params![fleet_id, member_id],
        |row| row.get(0),
    )?)
}

fn goal(conn: &Connection, actor: &Actor) -> Result<(i64, bool)> {
    Ok(conn
        .query_row(
            "SELECT generation, active FROM agent_wake_goals
         WHERE fleet_id = ?1 AND member_id = ?2 AND run_key = ?3 AND owner_generation = ?4",
            params![
                actor.fleet_id,
                actor.member_id,
                run_key(actor),
                actor.generation
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .unwrap_or((0, false)))
}

pub(super) fn disable(conn: &Connection, fleet_id: i64) -> Result<()> {
    let exhausted: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_wake_goals
         WHERE fleet_id = ?1 AND active = 1 AND generation = ?2)",
        params![fleet_id, i64::MAX],
        |row| row.get(0),
    )?;
    if exhausted {
        return Err(fail("conflict", "wake goal generation exhausted"));
    }
    conn.execute(
        "UPDATE agent_wake_goals SET generation = generation + 1, active = 0
         WHERE fleet_id = ?1 AND active = 1",
        [fleet_id],
    )?;
    conn.execute(
        "DELETE FROM agent_wake_deliveries WHERE fleet_id = ?1 AND state = 'reserved'",
        [fleet_id],
    )?;
    Ok(())
}

pub(crate) fn set_goal(
    conn: &Connection,
    actor: &Actor,
    expected_generation: i64,
    active: bool,
) -> Result<i64> {
    atomic(conn, |conn| {
        let (generation, was_active) = goal(conn, actor)?;
        if generation != expected_generation {
            return Err(fail("conflict", "wake goal generation changed"));
        }
        if was_active == active {
            return Ok(generation);
        }
        let next = generation
            .checked_add(1)
            .ok_or_else(|| fail("conflict", "wake goal generation exhausted"))?;
        conn.execute(
            "INSERT INTO agent_wake_goals VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(fleet_id, member_id, run_key, owner_generation)
             DO UPDATE SET generation = excluded.generation, active = excluded.active",
            params![
                actor.fleet_id,
                actor.member_id,
                run_key(actor),
                actor.generation,
                next,
                active
            ],
        )?;
        Ok(next)
    })
}

pub(crate) fn reconcile_wake(
    conn: &Connection,
    actor: &Actor,
    goal_generation: i64,
    frontend_ready: bool,
) -> Result<Option<Wake>> {
    if !frontend_ready {
        return Ok(None);
    }
    atomic(conn, |conn| {
        if goal(conn, actor)? != (goal_generation, true) {
            return Ok(None);
        }
        conn.execute(
            "DELETE FROM agent_wake_deliveries
             WHERE fleet_id = ?1 AND member_id = ?2 AND state = 'reserved'
               AND (run_key <> ?3 OR owner_generation <> ?4 OR goal_generation <> ?5)",
            params![
                actor.fleet_id,
                actor.member_id,
                run_key(actor),
                actor.generation,
                goal_generation
            ],
        )?;
        let pending: Option<(i64, String, i64)> = conn
            .query_row(
                "SELECT wake_id, state, through_sequence FROM agent_wake_deliveries
             WHERE fleet_id = ?1 AND member_id = ?2 AND state IN ('reserved', 'submitted')",
                params![actor.fleet_id, actor.member_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let (reservation, through) = match pending {
            Some((_, state, _)) if state == "submitted" => return Ok(None),
            Some((wake_id, _, through)) => (Some(wake_id), Some(through)),
            None => (None, None),
        };

        let mut statement = conn.prepare(
            "SELECT sequence FROM agent_wake_events
             WHERE fleet_id = ?1 AND member_id = ?2 AND acknowledged = 0
               AND (?3 IS NULL OR sequence <= ?3)
             ORDER BY sequence",
        )?;
        let sequences = statement
            .query_map(params![actor.fleet_id, actor.member_id, through], |row| {
                row.get(0)
            })?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        if let Some(wake_id) = reservation {
            return Ok(Some(Wake { wake_id, sequences }));
        }
        let Some(last) = sequences.last() else {
            return Ok(None);
        };
        let wake_id = conn.query_row(
            "INSERT INTO agent_wake_deliveries
             (fleet_id, member_id, run_key, owner_generation, goal_generation, through_sequence, state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'reserved') RETURNING wake_id",
            params![actor.fleet_id, actor.member_id, run_key(actor), actor.generation, goal_generation, last],
            |row| row.get(0),
        )?;
        Ok(Some(Wake { wake_id, sequences }))
    })
}

pub(crate) fn submit_wake(
    conn: &Connection,
    actor: &Actor,
    wake_id: i64,
    goal_generation: i64,
) -> Result<bool> {
    atomic(conn, |conn| {
        let binding = params![
            actor.fleet_id,
            actor.member_id,
            run_key(actor),
            actor.generation,
            goal_generation,
            wake_id
        ];
        if goal(conn, actor)? != (goal_generation, true) {
            conn.execute(
                "DELETE FROM agent_wake_deliveries
                 WHERE fleet_id = ?1 AND member_id = ?2 AND run_key = ?3
                   AND owner_generation = ?4 AND goal_generation = ?5 AND wake_id = ?6
                   AND state = 'reserved'",
                binding,
            )?;
            return Ok(false);
        }
        Ok(conn.execute(
            "UPDATE agent_wake_deliveries SET state = 'submitted'
             WHERE fleet_id = ?1 AND member_id = ?2 AND run_key = ?3
               AND owner_generation = ?4 AND goal_generation = ?5 AND wake_id = ?6
               AND state = 'reserved'",
            binding,
        )? == 1)
    })
}

#[cfg(test)]
fn ack_wake(
    conn: &Connection,
    actor: &Actor,
    wake_id: i64,
    goal_generation: i64,
) -> Result<()> {
    settle_wake(conn, actor, wake_id, goal_generation, false)
}

fn settle_wake(
    conn: &Connection,
    actor: &Actor,
    wake_id: i64,
    goal_generation: i64,
    native_confirmation: bool,
) -> Result<()> {
    atomic(conn, |conn| {
        if native_confirmation
            && super::enabled(conn, actor.fleet_id, "wake")?
            && goal(conn, actor)? != (goal_generation, true)
        {
            return Err(fail("conflict", "native wake goal is no longer current"));
        }
        let through: i64 = conn
            .query_row(
                "UPDATE agent_wake_deliveries SET state = 'acknowledged'
             WHERE fleet_id = ?1 AND member_id = ?2 AND run_key = ?3
               AND owner_generation = ?4 AND goal_generation = ?5 AND wake_id = ?6
               AND (state = 'submitted' OR (NOT ?7 AND state = 'acknowledged'))
             RETURNING through_sequence",
                params![
                    actor.fleet_id,
                    actor.member_id,
                    run_key(actor),
                    actor.generation,
                    goal_generation,
                    wake_id,
                    native_confirmation,
                ],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| {
                fail(
                    "conflict",
                    "wake has no submitted continuation for this owner",
                )
            })?;
        conn.execute(
            "UPDATE agent_wake_events SET acknowledged = 1
             WHERE fleet_id = ?1 AND member_id = ?2 AND sequence <= ?3 AND acknowledged = 0",
            params![actor.fleet_id, actor.member_id, through],
        )?;
        Ok(())
    })
}

pub(crate) fn observe_stall(
    conn: &Connection,
    actor: &Actor,
    receipt: &str,
    now_ms: i64,
    observation: &str,
) -> Result<Option<i64>> {
    if receipt.is_empty() || now_ms < 0 {
        return Err(fail(
            "invalid_request",
            "stall observation requires a receipt and timestamp",
        ));
    }
    atomic(conn, |conn| {
        let scope = params![
            actor.fleet_id,
            actor.member_id,
            run_key(actor),
            actor.generation,
            receipt
        ];
        let delete_episode = "DELETE FROM agent_wake_stalls WHERE fleet_id = ?1 AND member_id = ?2
               AND run_key = ?3 AND owner_generation = ?4 AND receipt = ?5";
        match observation {
            "assigned" | "verified_progress" => {
                if observation == "verified_progress" && conn.execute(delete_episode, scope)? == 0 {
                    return Ok(None);
                }
                let deadline = now_ms
                    .checked_add(STALL_MS)
                    .ok_or_else(|| fail("invalid_request", "stall deadline overflow"))?;
                conn.execute(
                    "INSERT INTO agent_wake_stalls
                     (fleet_id, member_id, run_key, owner_generation, receipt, deadline_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(fleet_id, member_id) DO UPDATE SET
                       run_key = excluded.run_key, owner_generation = excluded.owner_generation,
                       receipt = excluded.receipt, deadline_ms = excluded.deadline_ms, emitted = 0
                     WHERE run_key <> excluded.run_key OR owner_generation <> excluded.owner_generation
                        OR receipt <> excluded.receipt",
                    params![actor.fleet_id, actor.member_id, run_key(actor), actor.generation, receipt, deadline],
                )?;
                Ok(None)
            }
            "completed" => {
                conn.execute(delete_episode, scope)?;
                Ok(None)
            }
            "redraw" => Ok(None),
            "timer" => {
                let pending: Option<(i64, i64)> = conn
                    .query_row(
                        "UPDATE agent_wake_stalls SET emitted = 1
                     WHERE fleet_id = ?1 AND member_id = ?2 AND run_key = ?3
                       AND owner_generation = ?4 AND receipt = ?5 AND deadline_ms <= ?6
                       AND emitted = 0 RETURNING episode, deadline_ms",
                        params![
                            actor.fleet_id,
                            actor.member_id,
                            run_key(actor),
                            actor.generation,
                            receipt,
                            now_ms
                        ],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                pending
                    .map(|(episode, deadline)| {
                        let event = json!({
                            "kind": "stall", "episode": episode, "receipt": receipt,
                            "last_progress_ms": deadline - STALL_MS, "deadline_ms": deadline
                        });
                        publish_wake(conn, actor.fleet_id, actor.member_id, &event.to_string())
                    })
                    .transpose()
            }
            _ => Err(fail("invalid_request", "unknown stall observation")),
        }
    })
}

pub(crate) fn bind_command(
    conn: &Connection,
    actor: &Actor,
    execution_id: &str,
    receipt: &str,
    child_pid: i64,
    child_start: &str,
) -> Result<()> {
    if execution_id.is_empty() || receipt.is_empty() || child_pid <= 0 || child_start.is_empty() {
        return Err(fail(
            "invalid_request",
            "incomplete command execution binding",
        ));
    }
    if conn.execute(
        "INSERT INTO agent_wake_commands
         (fleet_id, member_id, run_key, owner_generation, execution_id, receipt, child_pid, child_start)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT DO NOTHING",
        params![actor.fleet_id, actor.member_id, run_key(actor), actor.generation, execution_id, receipt, child_pid, child_start],
    )? != 1 {
        return Err(fail("conflict", "execution identity already bound"));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Outcome {
    exit_code: Option<i32>,
    signal: Option<i32>,
    stdout: String,
    stderr: String,
}

pub(crate) fn record_command(
    conn: &Connection,
    actor: &Actor,
    execution_id: &str,
    child_pid: i64,
    child_start: &str,
    outcome: &Value,
) -> Result<Value> {
    atomic(conn, |conn| {
        let binding = params![
            actor.fleet_id,
            actor.member_id,
            run_key(actor),
            actor.generation,
            execution_id,
            child_pid,
            child_start
        ];
        let (receipt, previous): (String, Option<String>) = conn
            .query_row(
                "SELECT receipt, result FROM agent_wake_commands
             WHERE fleet_id = ?1 AND member_id = ?2 AND run_key = ?3 AND owner_generation = ?4
               AND execution_id = ?5 AND child_pid = ?6 AND child_start = ?7",
                binding,
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| {
                fail(
                    "forbidden",
                    "command outcome does not match the bound child",
                )
            })?;
        if let Some(previous) = previous {
            return serde_json::from_str(&previous).map_err(|err| fail("integrity_error", err));
        }
        let parsed: Outcome = decode(outcome)?;
        let valid_status = match (parsed.exit_code, parsed.signal) {
            (Some(code), None) => (0..=255).contains(&code),
            (None, Some(signal)) => signal > 0,
            _ => false,
        };
        if !valid_status || parsed.stdout.len() + parsed.stderr.len() > 1024 * 1024 {
            return Err(fail(
                "invalid_request",
                "invalid command status or output length",
            ));
        }
        let event = json!({
            "kind": "command_outcome", "execution_id": execution_id, "run_key": run_key(actor),
            "owner_generation": actor.generation
        });
        let sequence = publish_wake(conn, actor.fleet_id, actor.member_id, &event.to_string())?;
        let result = json!({ "receipt": receipt, "sequence": sequence, "outcome": outcome });
        conn.execute(
            "UPDATE agent_wake_commands SET result = ?8
             WHERE fleet_id = ?1 AND member_id = ?2 AND run_key = ?3 AND owner_generation = ?4
               AND execution_id = ?5 AND child_pid = ?6 AND child_start = ?7",
            params![
                actor.fleet_id,
                actor.member_id,
                run_key(actor),
                actor.generation,
                execution_id,
                child_pid,
                child_start,
                result.to_string()
            ],
        )?;
        Ok(result)
    })
}

fn decode<T: serde::de::DeserializeOwned>(params: &Value) -> Result<T> {
    serde_json::from_value(params.clone()).map_err(|err| fail("invalid_request", err))
}

fn run_probe(conn: &Connection, actor: &Actor, input_id: i64) -> Result<Value> {
    if input_id <= 0 {
        return Err(fail(
            "invalid_request",
            "wake probe requires a positive input ID",
        ));
    }
    let run_id = actor.run_id.ok_or_else(|| {
        fail(
            "forbidden",
            "wake probe requires an authenticated member run",
        )
    })?;
    atomic(conn, |conn| {
        let has_receipt: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM member_input_operations
             WHERE input_id = ?1 AND run_id = ?2 AND kind = 'exec'
               AND (state IN ('in_progress', 'accepted') OR disposition = 'submitted'))",
            params![input_id, run_id],
            |row| row.get(0),
        )?;
        if !has_receipt {
            return Err(fail(
                "forbidden",
                "wake probe requires a current exec receipt for this run",
            ));
        }
        let execution_id = format!("probe/{input_id}");
        let previous: Option<Option<String>> = conn
            .query_row(
                "SELECT result FROM agent_wake_commands
             WHERE fleet_id = ?1 AND member_id = ?2 AND run_key = ?3 AND execution_id = ?4",
                params![actor.fleet_id, actor.member_id, run_id, execution_id],
                |row| row.get(0),
            )
            .optional()?;
        match previous {
            Some(Some(result)) => {
                return serde_json::from_str(&result).map_err(|err| fail("integrity_error", err));
            }
            Some(None) => {
                return Err(fail(
                    "uncertain",
                    "the bound wake probe has no recorded outcome",
                ));
            }
            None => {}
        }

        let mut child = Command::new("/bin/sh")
            .args(["-c", PROBE_WRAPPER])
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(io_error)?;
        let binding = (|| {
            let pid = i64::from(child.id());
            let identity = ProcessIdentity::read(pid)?
                .ok_or_else(|| fail("uncertain", "wake probe child identity is unavailable"))?;
            bind_command(
                conn,
                actor,
                &execution_id,
                &input_id.to_string(),
                pid,
                &identity.start_identity,
            )?;
            if !identity.matches()? {
                return Err(fail(
                    "uncertain",
                    "wake probe child identity changed before release",
                ));
            }
            child
                .stdin
                .take()
                .expect("wake probe has a private release pipe")
                .write_all(b"release\n")
                .map_err(io_error)?;
            Ok(identity)
        })();
        let identity = match binding {
            Ok(identity) => identity,
            Err(error) => {
                drop(child.stdin.take());
                child.wait().map_err(io_error)?;
                return Err(error);
            }
        };
        let report = child.wait_with_output().map_err(io_error)?;
        let stdout =
            String::from_utf8(report.stdout).map_err(|err| fail("integrity_error", err))?;
        let stderr =
            String::from_utf8(report.stderr).map_err(|err| fail("integrity_error", err))?;
        record_command(
            conn,
            actor,
            &execution_id,
            identity.pid,
            &identity.start_identity,
            &json!({
                "exit_code": report.status.code(),
                "signal": report.status.signal(),
                "stdout": stdout,
                "stderr": stderr
            }),
        )
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusParams {
    delivery: Option<DeliveryParams>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GoalParams {
    expected_generation: i64,
    active: bool,
    #[serde(default)]
    replace: bool,
    #[serde(default)]
    start: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PollParams {
    goal_generation: i64,
    frontend_ready: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeliveryParams {
    wake_id: i64,
    goal_generation: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AckParams {
    wake_id: i64,
    goal_generation: i64,
    #[serde(default)]
    native_confirmation: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProbeParams {
    input_id: i64,
}

pub(crate) fn handle(
    conn: &Connection,
    actor: &Actor,
    operation: &str,
    params: &Value,
    _request_id: &str,
) -> Result<Value> {
    let enabled = super::enabled(conn, actor.fleet_id, "wake")?;
    if !enabled && !matches!(operation, "wake-status" | "wake-ack") {
        return Err(fail("unsupported", "managed wake is disabled"));
    }
    match operation {
        "wake-status" => {
            let input: StatusParams = decode(params)?;
            let (generation, active) = goal(conn, actor)?;
            let pending = latest_pending(conn, actor.fleet_id, actor.member_id)?.is_some();
            let held: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_wake_deliveries
                 WHERE fleet_id = ?1 AND member_id = ?2 AND state = 'submitted')",
                params![actor.fleet_id, actor.member_id],
                |row| row.get(0),
            )?;
            let mut status = json!({ "enabled": enabled, "generation": generation, "active": active, "pending": pending, "held": held });
            if let Some(delivery) = input.delivery {
                let acknowledged: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM agent_wake_deliveries
                     WHERE fleet_id = ?1 AND member_id = ?2 AND run_key = ?3
                       AND owner_generation = ?4 AND goal_generation = ?5 AND wake_id = ?6
                       AND state = 'acknowledged')",
                    params![
                        actor.fleet_id,
                        actor.member_id,
                        run_key(actor),
                        actor.generation,
                        delivery.goal_generation,
                        delivery.wake_id,
                    ],
                    |row| row.get(0),
                )?;
                status["acknowledged"] = json!(acknowledged);
            }
            Ok(status)
        }
        "wake-goal" => {
            let input: GoalParams = decode(params)?;
            if input.start && !input.active {
                return Err(fail(
                    "invalid_request",
                    "a requested goal start requires an active goal",
                ));
            }
            atomic(conn, |conn| {
                let expected = if input.replace && input.active && goal(conn, actor)?.1 {
                    set_goal(conn, actor, input.expected_generation, false)?
                } else {
                    input.expected_generation
                };
                let generation = set_goal(conn, actor, expected, input.active)?;
                if input.start {
                    let event =
                        format!("goal/{}/{}/{generation}", run_key(actor), actor.generation);
                    publish_wake(conn, actor.fleet_id, actor.member_id, &event)?;
                }
                Ok(json!({ "generation": generation }))
            })
        }
        "wake-poll" => {
            let input: PollParams = decode(params)?;
            let wake = reconcile_wake(conn, actor, input.goal_generation, input.frontend_ready)?;
            Ok(json!({ "wake": wake }))
        }
        "wake-submit" => {
            let input: DeliveryParams = decode(params)?;
            let submitted = submit_wake(conn, actor, input.wake_id, input.goal_generation)?;
            Ok(json!({ "submitted": submitted }))
        }
        "wake-ack" => {
            let input: AckParams = decode(params)?;
            settle_wake(
                conn,
                actor,
                input.wake_id,
                input.goal_generation,
                input.native_confirmation,
            )?;
            Ok(json!({ "acknowledged": true }))
        }
        "wake-probe" => run_probe(conn, actor, decode::<ProbeParams>(params)?.input_id),
        _ => Err(fail("unsupported", "unknown wake operation")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Actor;
    use crate::broker::runtime::test_support::Fixture;
    use serde_json::json;

    fn fixture() -> (Fixture, Actor) {
        let mut fixture = Fixture::new();
        fixture.activate();
        let actor = Actor {
            fleet_id: fixture.fleet,
            member_id: fixture.member,
            director_id: fixture.director,
            run_id: Some(fixture.run.run_id),
            generation: 1,
            operator: false,
        };
        (fixture, actor)
    }

    #[test]
    fn reconciliation_coalesces_committed_broker_notifications_when_frontend_is_ready() {
        use crate::broker::messaging::{insert_message_validated, send_message};

        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let actor = Actor {
            fleet_id: fixture.fleet,
            member_id: fixture.director,
            director_id: fixture.director,
            run_id: None,
            generation: 1,
            operator: false,
        };
        let sender = fixture.member;
        let recipient = fixture.director;
        let active = set_goal(&fixture.conn, &actor, 0, true).unwrap();
        send_message(&mut fixture.conn, sender, recipient, "Default capability").unwrap();
        assert!(
            reconcile_wake(&fixture.conn, &actor, active, true)
                .unwrap()
                .is_none()
        );

        super::super::capability(
            &fixture.conn,
            &actor,
            &json!({"name": "wake", "state": "enabled", "expected_generation": 0}),
        )
        .unwrap();
        let tx = fixture.conn.transaction().unwrap();
        let rolled_back = insert_message_validated(&tx, sender, recipient, "Rolled back").unwrap();
        assert!(
            latest_pending(&tx, actor.fleet_id, recipient)
                .unwrap()
                .is_some()
        );
        tx.rollback().unwrap();
        let reopened = fixture.reopen();
        assert!(crate::broker::get_message(&reopened, rolled_back.message_id).is_err());
        assert_eq!(
            latest_pending(&reopened, actor.fleet_id, recipient).unwrap(),
            None
        );

        let tx = fixture.conn.transaction().unwrap();
        let message =
            insert_message_validated(&tx, sender, recipient, "Committed message").unwrap();
        tx.commit().unwrap();
        let notification = fixture.open(&owner);
        let notification_id = notification.message_id.unwrap();
        let reopened = fixture.reopen();
        let events = |conn: &Connection| {
            conn.prepare("SELECT sequence, fleet_id, member_id, event_id FROM agent_wake_events ORDER BY sequence")
                .unwrap()
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        let committed = events(&reopened);
        assert_eq!(
            committed
                .iter()
                .map(|(_, fleet, member, event)| (*fleet, *member, event.clone()))
                .collect::<Vec<_>>(),
            [
                (
                    actor.fleet_id,
                    recipient,
                    format!("message:{}", message.message_id)
                ),
                (
                    actor.fleet_id,
                    recipient,
                    format!("message:{notification_id}")
                ),
            ]
        );

        assert!(
            reconcile_wake(&reopened, &actor, active, false)
                .unwrap()
                .is_none()
        );
        let wake = reconcile_wake(&reopened, &actor, active, true)
            .unwrap()
            .unwrap();
        assert_eq!(wake.sequences, [committed[0].0, committed[1].0]);
        assert!(submit_wake(&reopened, &actor, wake.wake_id, active).unwrap());
        assert!(
            reconcile_wake(&reopened, &actor, active, true)
                .unwrap()
                .is_none()
        );
        ack_wake(&reopened, &actor, wake.wake_id, active).unwrap();
        assert!(
            reconcile_wake(&fixture.reopen(), &actor, active, true)
                .unwrap()
                .is_none()
        );

        let mut reopened = fixture.reopen();
        super::super::capability(
            &reopened,
            &actor,
            &json!({"name": "wake", "state": "disabled", "expected_generation": 1}),
        )
        .unwrap();
        send_message(&mut reopened, sender, recipient, "Disabled capability").unwrap();
        assert_eq!(events(&reopened), committed);
    }

    #[test]
    fn paused_goal_refuses_queued_submission_and_resume_rechecks_pending_events() {
        let (fixture, actor) = fixture();
        let active = set_goal(&fixture.conn, &actor, 0, true).unwrap();
        let sequence =
            publish_wake(&fixture.conn, actor.fleet_id, actor.member_id, "assigned").unwrap();
        let original = reconcile_wake(&fixture.conn, &actor, active, true)
            .unwrap()
            .unwrap();
        let paused = set_goal(&fixture.conn, &actor, active, false).unwrap();
        assert!(paused > active);

        let reopened = fixture.reopen();
        assert!(!submit_wake(&reopened, &actor, original.wake_id, active).unwrap());
        assert!(
            reconcile_wake(&reopened, &actor, paused, true)
                .unwrap()
                .is_none()
        );
        let resumed = set_goal(&reopened, &actor, paused, true).unwrap();
        assert!(resumed > paused);
        let wake = reconcile_wake(&reopened, &actor, resumed, true)
            .unwrap()
            .unwrap();
        assert_eq!(wake.sequences, [sequence]);
        assert!(submit_wake(&reopened, &actor, wake.wake_id, resumed).unwrap());
    }

    #[test]
    fn wake_capability_cycle_fences_reservations_and_preserves_submissions() {
        let (mut fixture, actor) = fixture();
        let director = Actor {
            member_id: actor.director_id,
            run_id: None,
            ..actor.clone()
        };
        let dispatch =
            |conn: &mut Connection, actor: &Actor, operation: &str, key: &str, params| {
                crate::agent::execute(
                conn,
                actor,
                operation,
                &json!({
                    "version": 1, "request_id": key, "fleet_id": actor.fleet_id, "params": params,
                }),
            )
            .unwrap()
            };
        let capability = |conn: &mut Connection, state, generation: i64| {
            dispatch(
                conn,
                &director,
                "capability",
                &format!("wake-capability-{generation}"),
                json!({"name": "wake", "state": state, "expected_generation": generation}),
            )
        };
        let activate = |conn: &mut Connection, key: &str, expected_generation| {
            dispatch(
                conn,
                &actor,
                "wake-goal",
                key,
                json!({"expected_generation": expected_generation, "active": true}),
            )["generation"]
                .as_i64()
                .unwrap()
        };
        let poll = |conn: &mut Connection, generation| {
            dispatch(
                conn,
                &actor,
                "wake-poll",
                &format!("poll-{generation}"),
                json!({"goal_generation": generation, "frontend_ready": true}),
            )
        };
        let status =
            |conn: &mut Connection| dispatch(conn, &actor, "wake-status", "status", json!({}));

        capability(&mut fixture.conn, "enabled", 0);
        let active = activate(&mut fixture.conn, "activate", 0);
        let sequence =
            publish_wake(&fixture.conn, actor.fleet_id, actor.member_id, "assigned").unwrap();
        let reserved = poll(&mut fixture.conn, active);
        let old_delivery = json!({
            "wake_id": reserved["wake"]["wake_id"].as_i64().unwrap(), "goal_generation": active,
        });

        capability(&mut fixture.conn, "disabled", 1);
        capability(&mut fixture.conn, "enabled", 2);
        let mut conn = fixture.reopen();
        let restored = status(&mut conn);
        assert_eq!(restored["enabled"], true);
        assert_eq!(restored["active"], false);
        assert_eq!(restored["pending"], true);
        let paused = restored["generation"].as_i64().unwrap();
        let stale = dispatch(
            &mut conn,
            &actor,
            "wake-submit",
            "submit-stale",
            old_delivery,
        );
        assert_eq!(stale["submitted"], false);

        let resumed = activate(&mut conn, "resume", paused);
        assert!(resumed > active);
        let wake = poll(&mut conn, resumed);
        assert_ne!(wake["wake"]["wake_id"], reserved["wake"]["wake_id"]);
        assert_eq!(wake["wake"]["sequences"], json!([sequence]));
        let delivery = json!({
            "wake_id": wake["wake"]["wake_id"].as_i64().unwrap(), "goal_generation": resumed,
        });
        let submission = dispatch(
            &mut conn,
            &actor,
            "wake-submit",
            "submit-resumed",
            delivery.clone(),
        );
        assert_eq!(submission["submitted"], true);

        capability(&mut conn, "disabled", 3);
        let disabled = status(&mut conn);
        assert_eq!(disabled["enabled"], false);
        assert_eq!(disabled["pending"], true);
        assert_eq!(disabled["held"], true);
        let delivery_status = |conn: &mut Connection, observer: &Actor, binding: &Value| {
            dispatch(
                conn,
                observer,
                "wake-status",
                "delivery-status",
                json!({"delivery": binding}),
            )["acknowledged"]
                .as_bool()
                .expect("wake-status reports acknowledgment for a requested delivery")
        };
        assert!(!delivery_status(&mut conn, &actor, &delivery));
        let ack = dispatch(
            &mut conn,
            &actor,
            "wake-ack",
            "ack-native-disabled",
            json!({
                "wake_id": delivery["wake_id"], "goal_generation": delivery["goal_generation"],
                "native_confirmation": true,
            }),
        );
        assert_eq!(ack["acknowledged"], true);
        let acknowledged = dispatch(
            &mut conn,
            &actor,
            "wake-status",
            "delivery-status",
            json!({"delivery": delivery}),
        );
        assert_eq!(acknowledged["pending"], false);
        assert_eq!(acknowledged["held"], false);
        assert_eq!(acknowledged["acknowledged"], true);
        assert!(!delivery_status(&mut conn, &director, &delivery));
        assert!(!delivery_status(
            &mut conn,
            &actor,
            &json!({"wake_id": delivery["wake_id"], "goal_generation": active}),
        ));
        assert!(!delivery_status(
            &mut conn,
            &actor,
            &json!({"wake_id": reserved["wake"]["wake_id"], "goal_generation": resumed}),
        ));
    }

    #[test]
    fn native_acknowledgment_conflicts_after_goal_changes_or_manual_settlement() {
        for case in ["pause", "replacement", "manual settlement"] {
            let (mut fixture, actor) = fixture();
            let director = Actor {
                member_id: actor.director_id,
                run_id: None,
                ..actor.clone()
            };
            let dispatch = |conn: &mut Connection, actor: &Actor, operation, key, params| {
                crate::agent::execute(
                    conn,
                    actor,
                    operation,
                    &json!({
                        "version": 1, "request_id": key, "fleet_id": actor.fleet_id, "params": params,
                    }),
                )
            };
            let conn = &mut fixture.conn;
            dispatch(
                conn,
                &director,
                "capability",
                "enable-wake",
                json!({"name": "wake", "state": "enabled", "expected_generation": 0}),
            )
            .unwrap();
            let generation = set_goal(conn, &actor, 0, true).unwrap();
            publish_wake(conn, actor.fleet_id, actor.member_id, "assigned").unwrap();
            let wake = reconcile_wake(conn, &actor, generation, true)
                .unwrap()
                .unwrap();
            assert!(
                submit_wake(conn, &actor, wake.wake_id, generation).unwrap(),
                "{case}"
            );
            let delivery = json!({"wake_id": wake.wake_id, "goal_generation": generation});
            let status = |conn: &mut Connection| {
                dispatch(
                    conn,
                    &actor,
                    "wake-status",
                    "inspect-delivery",
                    json!({"delivery": delivery}),
                )
                .unwrap()
            };
            let ready = status(conn);
            assert_eq!(ready["held"], true, "{case}");
            assert_eq!(ready["generation"], generation, "{case}");

            let settled = case == "manual settlement";
            if settled {
                let ack =
                    dispatch(conn, &actor, "wake-ack", "manual-first", delivery.clone()).unwrap();
                assert_eq!(ack["acknowledged"], true, "{case}");
            } else {
                let replace = case == "replacement";
                dispatch(
                    conn,
                    &actor,
                    "wake-goal",
                    "change-goal",
                    json!({"expected_generation": generation, "active": replace, "replace": replace}),
                )
                .unwrap();
            }
            let before_confirmation = status(conn);
            let error = dispatch(
                conn,
                &actor,
                "wake-ack",
                "confirm-native",
                json!({
                    "wake_id": wake.wake_id, "goal_generation": generation, "native_confirmation": true,
                }),
            )
            .unwrap_err();
            assert!(error.message().starts_with("conflict"), "{case}: {error}");
            let after_confirmation = status(conn);
            assert_eq!(after_confirmation, before_confirmation, "{case}");
            assert_eq!(after_confirmation["acknowledged"], settled, "{case}");
            assert_eq!(after_confirmation["held"], !settled, "{case}");
            assert_eq!(after_confirmation["pending"], !settled, "{case}");

            let manual =
                dispatch(conn, &actor, "wake-ack", "manual-after", delivery.clone()).unwrap();
            assert_eq!(manual["acknowledged"], true, "{case}");
            let drained = status(conn);
            assert_eq!(drained["held"], false, "{case}");
            assert_eq!(drained["pending"], false, "{case}");
        }
    }

    #[test]
    fn stall_deadline_moves_only_on_verified_progress_and_fires_once_per_episode() {
        let (fixture, actor) = fixture();
        let stages = [
            ("assigned", 0, false),
            ("timer", 119_999, false),
            ("redraw", 119_999, false),
            ("timer", 120_000, true),
            ("timer", 180_000, false),
            ("verified_progress", 180_000, false),
            ("timer", 299_999, false),
            ("timer", 300_000, true),
            ("completed", 300_001, false),
            ("timer", 450_001, false),
        ];
        for (observation, now_ms, emits) in stages {
            let wake = observe_stall(
                &fixture.reopen(),
                &actor,
                "assignment-1",
                now_ms,
                observation,
            )
            .unwrap();
            assert_eq!(wake.is_some(), emits, "{observation} at {now_ms} ms");
        }
    }

    #[test]
    fn bound_command_outcome_survives_retry_with_one_notification() {
        let (fixture, actor) = fixture();
        let conn = &fixture.conn;
        let active = set_goal(conn, &actor, 0, true).unwrap();
        bind_command(conn, &actor, "execution-1", "receipt-1", 42, "child-start").unwrap();
        let outcome = json!({"exit_code": 7, "stdout": "結果\n", "stderr": "failure\n"});
        assert!(record_command(conn, &actor, "execution-1", 42, "reused-pid", &outcome).is_err());
        assert!(
            reconcile_wake(conn, &actor, active, true)
                .unwrap()
                .is_none()
        );

        let result =
            record_command(conn, &actor, "execution-1", 42, "child-start", &outcome).unwrap();
        let reopened = fixture.reopen();
        assert_eq!(
            record_command(
                &reopened,
                &actor,
                "execution-1",
                42,
                "child-start",
                &outcome
            )
            .unwrap(),
            result
        );
        assert_eq!(result["receipt"], "receipt-1");
        assert_eq!(result["outcome"], outcome);
        let wake = reconcile_wake(&reopened, &actor, active, true)
            .unwrap()
            .unwrap();
        assert_eq!(wake.sequences, [result["sequence"].as_i64().unwrap()]);
    }
}
