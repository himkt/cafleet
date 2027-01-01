pub(crate) mod context;
pub(crate) mod evidence;
pub(crate) mod handover;
pub(crate) mod identity;
pub(crate) mod inspect;
pub(crate) mod lookup;
pub(crate) mod messaging;
pub(crate) mod plan;
pub(crate) mod wake;
pub(crate) mod workflow;

use crate::digest::{canonical_json, sha256_hex};
use crate::error::{CafleetError, Result};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};

const SCHEMA: &str = "
CREATE TABLE agent_capabilities (
    fleet_id INTEGER NOT NULL REFERENCES fleets,
    name TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK(generation>0),
    state TEXT NOT NULL CHECK(state IN ('enabled','disabled')),
    PRIMARY KEY(fleet_id,name)
);
CREATE TABLE agent_receipts (
    fleet_id INTEGER NOT NULL REFERENCES fleets,
    member_id INTEGER NOT NULL REFERENCES members,
    generation INTEGER NOT NULL,
    operator INTEGER NOT NULL CHECK(operator IN (0,1)),
    operation TEXT NOT NULL,
    request_id TEXT NOT NULL,
    digest TEXT NOT NULL CHECK(length(digest)=64),
    result TEXT NOT NULL CHECK(json_valid(result)),
    PRIMARY KEY(fleet_id,member_id,generation,operator,operation,request_id)
);
CREATE TRIGGER retire_agent_state AFTER UPDATE OF deleted_at ON fleets
WHEN NEW.deleted_at IS NOT NULL BEGIN
    DELETE FROM agent_receipts WHERE fleet_id=NEW.fleet_id;
    DELETE FROM agent_capabilities WHERE fleet_id=NEW.fleet_id;
    DELETE FROM agent_assignments WHERE workflow_id IN (
        SELECT workflow_id FROM agent_workflows WHERE fleet_id=NEW.fleet_id
    );
    DELETE FROM agent_evidence_grants WHERE task_id IN (
        SELECT task_id FROM agent_tasks JOIN agent_workflows USING(workflow_id)
        WHERE fleet_id=NEW.fleet_id
    );
    DELETE FROM agent_spawn_plans WHERE fleet_id=NEW.fleet_id;
    DELETE FROM agent_workflows WHERE fleet_id=NEW.fleet_id;
    DELETE FROM agent_wake_stalls WHERE fleet_id=NEW.fleet_id;
    DELETE FROM agent_wake_commands WHERE fleet_id=NEW.fleet_id;
    DELETE FROM agent_wake_goals WHERE fleet_id=NEW.fleet_id;
    DELETE FROM agent_wake_deliveries WHERE fleet_id=NEW.fleet_id;
    DELETE FROM agent_wake_events WHERE fleet_id=NEW.fleet_id;
END;";

const SCHEMAS: &[&str] = &[
    SCHEMA,
    identity::SCHEMA,
    evidence::SCHEMA,
    workflow::SCHEMA,
    plan::SCHEMA,
    messaging::SCHEMA,
    wake::SCHEMA,
    context::SCHEMA,
    handover::SCHEMA,
    inspect::SCHEMA,
];

pub(crate) fn initialize(conn: &Connection) -> rusqlite::Result<()> {
    for sql in SCHEMAS {
        conn.execute_batch(sql)?;
    }
    Ok(())
}

pub(crate) fn schema_fingerprint(conn: &Connection) -> rusqlite::Result<Option<String>> {
    let installed: Option<String> = conn.query_row(
        "SELECT group_concat(sql,char(0) ORDER BY name) FROM sqlite_schema
         WHERE name GLOB 'agent_*' OR name GLOB 'retire_agent_*'",
        [],
        |row| row.get(0),
    )?;
    Ok(installed.map(|catalog| {
        let mut specification = SCHEMAS.join("\0");
        specification.push('\0');
        specification.push_str(&catalog);
        sha256_hex(specification.as_bytes())
    }))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Actor {
    pub(crate) fleet_id: i64,
    pub(crate) member_id: i64,
    pub(crate) director_id: i64,
    pub(crate) run_id: Option<i64>,
    pub(crate) generation: i64,
    pub(crate) operator: bool,
}

impl Actor {
    pub(crate) fn is_director(&self) -> bool {
        self.member_id == self.director_id && self.run_id.is_none()
    }
}

pub(crate) fn fail(code: &str, message: impl std::fmt::Display) -> CafleetError {
    CafleetError::App(format!("{code}: {message}"))
}

pub(crate) fn enabled(conn: &Connection, fleet_id: i64, name: &str) -> Result<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM agent_capabilities WHERE fleet_id=?1 AND name=?2 AND state='enabled')",params![fleet_id,name],|r|r.get(0))?)
}

pub(crate) fn capability_generation(conn: &Connection, fleet_id: i64, name: &str) -> Result<i64> {
    Ok(conn
        .query_row(
            "SELECT generation FROM agent_capabilities WHERE fleet_id=?1 AND name=?2",
            params![fleet_id, name],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    name: String,
    state: String,
    expected_generation: i64,
}

fn capability(conn: &Connection, actor: &Actor, params: &Value) -> Result<Value> {
    if !actor.is_director() {
        return Err(fail(
            "forbidden",
            "only the Director can configure the fleet",
        ));
    }
    let Change {
        name,
        state,
        expected_generation,
    } = serde_json::from_value(params.clone()).map_err(|e| fail("invalid_request", e))?;
    if !matches!(
        name.as_str(),
        "workflow"
            | "messaging"
            | "lookup"
            | "repo-query"
            | "spawn-plan"
            | "wake"
            | "handover"
            | "capture"
            | "event-inspect"
    ) || !matches!(state.as_str(), "enabled" | "disabled")
    {
        return Err(fail("invalid_request", "unknown capability or state"));
    }
    let fleet = actor.fleet_id;
    let current = capability_generation(conn, fleet, &name)?;
    if current != expected_generation {
        return Err(fail("conflict", format!("current generation is {current}")));
    }
    let previous = if (name == "lookup" && current == 0) || enabled(conn, fleet, &name)? {
        "enabled"
    } else {
        "disabled"
    };
    let generation = current
        .checked_add(1)
        .ok_or_else(|| fail("conflict", "generation exhausted"))?;
    match (name.as_str(), state.as_str()) {
        ("messaging", "disabled") => messaging::disable(conn, fleet)?,
        ("wake", "disabled") => wake::disable(conn, fleet)?,
        _ => {}
    }
    conn.execute("INSERT INTO agent_capabilities(fleet_id,name,state,generation) VALUES(?1,?2,?3,?4)
                  ON CONFLICT(fleet_id,name) DO UPDATE SET state=excluded.state,generation=excluded.generation",
                  params![fleet,name,state,generation])?;
    Ok(json!({"name":name,"previous_state":previous,"state":state,"generation":generation}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u32,
    request_id: String,
    fleet_id: i64,
    params: Value,
}

type Handler = fn(&Connection, &Actor, &str, &Value, &str) -> Result<Value>;

fn route(op: &str) -> Result<(Option<&'static str>, Handler)> {
    let (feature, handle): (&str, Handler) = match op {
        "capability" => ("", |c, a, _, p, _| capability(c, a, p)),
        "evidence-publish" | "evidence-read" | "evidence-export" => ("", evidence::handle),
        "workflow-open" | "workflow-view" | "workflow-transition" => ("workflow", workflow::handle),
        "spawn-plan" | "reuse-plan" => ("spawn-plan", plan::handle),
        "repo-query" => ("repo-query", context::handle),
        "inbox" | "reply" | "ready" | "control-send" => ("messaging", messaging::handle),
        "assignment-ack" | "claim-show" | "claim-reconcile" => ("", messaging::handle),
        "wake-status" | "wake-ack" => ("", wake::handle),
        "wake-goal" | "wake-poll" | "wake-submit" | "wake-probe" => ("wake", wake::handle),
        "handover" => ("handover", handover::handle),
        "event-inspect" => ("event-inspect", inspect::handle),
        "capture" => ("capture", inspect::handle),
        _ => return Err(fail("unsupported", "unknown operation")),
    };
    Ok(((!feature.is_empty()).then_some(feature), handle))
}

fn check_repository(params: &Value) -> Result<()> {
    let path = params["repository"]
        .as_str()
        .ok_or_else(|| fail("invalid_request", "repository path required"))?;
    let cwd = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .map_err(|e| fail("invalid_request", e))?;
    if std::path::Path::new(path)
        .canonicalize()
        .map_err(|e| fail("invalid_request", e))?
        != cwd
    {
        return Err(fail(
            "forbidden",
            "repository must match the launch directory",
        ));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn execute(
    conn: &mut Connection,
    actor: &Actor,
    operation: &str,
    request: &Value,
) -> Result<Value> {
    execute_authenticated(conn, operation, request, |_| Ok(actor.clone()))
}

pub(crate) fn execute_authenticated(
    conn: &mut Connection,
    operation: &str,
    request: &Value,
    authorize: impl Fn(&Connection) -> Result<Actor>,
) -> Result<Value> {
    let Request {
        version,
        request_id,
        fleet_id,
        params,
    } = serde_json::from_value(request.clone()).map_err(|e| fail("invalid_request", e))?;
    if version != 1
        || fleet_id <= 0
        || request_id.trim().is_empty()
        || request_id.len() > 256
        || !params.is_object()
    {
        return Err(fail(
            "invalid_request",
            "expected version 1, positive fleet, 1–256 byte key and object params",
        ));
    }
    let (gate, handler) = route(operation)?;
    let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let actor = authorize(&tx)?;
    if actor.fleet_id != fleet_id {
        return Err(fail("forbidden", "different fleet"));
    }
    let write = !matches!(
        operation,
        "inbox"
            | "claim-show"
            | "event-inspect"
            | "capture"
            | "workflow-view"
            | "reuse-plan"
            | "evidence-read"
            | "repo-query"
            | "wake-status"
    );
    let receipt_generation = if operation == "handover" && actor.operator {
        params["expected_owner_generation"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or_else(|| {
                fail(
                    "invalid_request",
                    "expected_owner_generation must be positive",
                )
            })?
    } else {
        actor.generation
    };
    let digest = sha256_hex(canonical_json(request).as_bytes());
    let replay = |conn: &Connection| -> Result<Option<Value>> {
        let Some((original, result)) = conn
            .query_row(
                "SELECT digest,result FROM agent_receipts
             WHERE fleet_id=?1 AND member_id=?2 AND generation=?3
               AND operator=?4 AND operation=?5 AND request_id=?6",
                params![
                    fleet_id,
                    actor.member_id,
                    receipt_generation,
                    actor.operator,
                    operation,
                    request_id
                ],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        else {
            return Ok(None);
        };
        if original != digest {
            return Err(fail(
                "conflict",
                "request key already committed with different arguments",
            ));
        }
        serde_json::from_str(&result)
            .map(Some)
            .map_err(|e| fail("integrity_error", e))
    };
    if write && let Some(data) = replay(&tx)? {
        tx.commit()?;
        project(conn, operation, &params)?;
        return Ok(data);
    }
    if write && operation != "handover" {
        if matches!(operation, "claim-reconcile" | "assignment-ack" | "wake-ack") {
            if actor.generation != handover::generation(&tx, fleet_id)? {
                return Err(fail("conflict", "owner generation changed"));
            }
        } else {
            handover::check_active(&tx, &actor)?;
        }
    }
    if let Some(name) = gate
        && !enabled(&tx, fleet_id, name)?
    {
        return Err(fail(
            "unsupported",
            format!("{name} is disabled for this fleet"),
        ));
    }
    if operation == "repo-query" {
        check_repository(&params)?;
    }
    if operation == "handover" {
        handover::prepare(&tx, &actor, &params, &request_id)?;
        tx.commit()?;
        tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if authorize(&tx)? != actor || !enabled(&tx, fleet_id, "handover")? {
            return Err(fail(
                "conflict",
                "handover authorization changed while draining",
            ));
        }
        if let Some(data) = replay(&tx)? {
            tx.commit()?;
            return Ok(data);
        }
    }
    let data = handler(&tx, &actor, operation, &params, &request_id)?;
    if write {
        tx.execute("INSERT INTO agent_receipts(fleet_id,member_id,generation,operator,operation,request_id,digest,result) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![fleet_id,actor.member_id,receipt_generation,actor.operator,operation,request_id,digest,data.to_string()])?;
    }
    tx.commit()?;
    project(conn, operation, &params)?;
    Ok(data)
}

fn project(conn: &Connection, operation: &str, params: &Value) -> Result<()> {
    if operation == "workflow-transition" {
        let workflow = params["workflow_id"]
            .as_i64()
            .ok_or_else(|| fail("integrity_error", "missing committed workflow identity"))?;
        workflow::recover_projection(conn, workflow)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::db::test_support::initialized_file_conn;
    use serde_json::{Value, json};
    use tempfile::tempdir;

    fn director(conn: &mut rusqlite::Connection, name: &str) -> Actor {
        let (fleet_id, director_id) = create_fleet_fixture(conn, name);
        Actor {
            fleet_id,
            member_id: director_id,
            director_id,
            run_id: None,
            generation: 1,
            operator: false,
        }
    }

    fn request(actor: &Actor, request_id: &str, params: Value) -> Value {
        json!({
            "version": 1,
            "request_id": request_id,
            "fleet_id": actor.fleet_id,
            "params": params
        })
    }

    fn report(actor: &Actor) -> Value {
        request(
            actor,
            "publish-report",
            json!({"kind": "report", "scope": "director", "text": "Original report"}),
        )
    }

    #[test]
    fn evidence_write_replays_its_original_result_and_rejects_a_changed_request() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let actor = director(&mut conn, "author");
        let report = report(&actor);
        let first = execute(&mut conn, &actor, "evidence-publish", &report).unwrap();
        let mut conn = initialized_file_conn(&dir);
        let reordered = request(
            &actor,
            "publish-report",
            json!({"text": "Original report", "scope": "director", "kind": "report"}),
        );
        assert_eq!(
            execute(&mut conn, &actor, "evidence-publish", &reordered).unwrap(),
            first
        );

        let mut changed = report.clone();
        changed["params"]["text"] = json!("Different report");
        let error = execute(&mut conn, &actor, "evidence-publish", &changed).unwrap_err();
        assert!(error.message().starts_with("conflict"), "{error}");

        let evidence_id = first["evidence_id"].as_str().unwrap();
        let read = request(&actor, "read-report", json!({"evidence_id": evidence_id}));
        let original = execute(&mut conn, &actor, "evidence-read", &read).unwrap();
        assert_eq!(original["text"], "Original report");
    }

    #[test]
    fn invalid_envelopes_leave_the_request_key_available_for_a_valid_write() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let actor = director(&mut conn, "author");
        let other = director(&mut conn, "other");
        let valid = report(&actor);
        let cases = [
            ("unknown version", "version", json!(2), "invalid_request"),
            ("unknown field", "extra", json!(true), "invalid_request"),
            ("non-object params", "params", json!([]), "invalid_request"),
            ("nonpositive fleet", "fleet_id", json!(0), "invalid_request"),
            (
                "foreign fleet",
                "fleet_id",
                json!(other.fleet_id),
                "forbidden",
            ),
        ];
        for (name, field, value, code) in cases {
            let mut invalid = valid.clone();
            invalid[field] = value;
            let error = execute(&mut conn, &actor, "evidence-publish", &invalid).unwrap_err();
            assert!(error.message().starts_with(code), "{name}: {error}");
        }
        execute(&mut conn, &actor, "evidence-publish", &valid).unwrap();
    }

    #[test]
    fn capability_generation_fences_changes_and_allows_replay_of_the_winning_write() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let actor = director(&mut conn, "director");
        let enable = request(
            &actor,
            "enable-repo-query",
            json!({"name": "repo-query", "state": "enabled", "expected_generation": 0}),
        );
        let enabled = execute(&mut conn, &actor, "capability", &enable).unwrap();
        assert_eq!(enabled["generation"], 1);

        let stale = request(
            &actor,
            "disable-repo-query",
            json!({"name": "repo-query", "state": "disabled", "expected_generation": 0}),
        );
        let error = execute(&mut conn, &actor, "capability", &stale).unwrap_err();
        assert!(error.message().starts_with("conflict"), "{error}");

        let mut disable = stale;
        disable["params"]["expected_generation"] = json!(1);
        let disabled = execute(&mut conn, &actor, "capability", &disable).unwrap();
        assert_eq!(disabled["generation"], 2);
        assert_eq!(
            execute(&mut conn, &actor, "capability", &enable).unwrap(),
            enabled
        );
    }
}
