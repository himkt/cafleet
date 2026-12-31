use super::{Actor, fail};
use crate::broker::runtime::UNRESOLVED_INPUT;
use crate::error::Result;
use crate::pane_lock::{LayoutLock, OwnerLock, PaneLock};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

pub(crate) const SCHEMA: &str = "
CREATE TABLE agent_director_owners (
    fleet_id INTEGER PRIMARY KEY REFERENCES fleets(fleet_id),
    generation INTEGER NOT NULL CHECK(generation > 0),
    drain_request TEXT,
    successor_session TEXT,
    CHECK((drain_request IS NULL) = (successor_session IS NULL))
);
CREATE TABLE agent_permission_attempts (
    interaction_id INTEGER PRIMARY KEY REFERENCES member_interactions(interaction_id)
);";

fn owner(conn: &Connection, fleet_id: i64) -> Result<(i64, Option<String>, Option<String>)> {
    Ok(conn
        .query_row(
            "SELECT generation, drain_request, successor_session
             FROM agent_director_owners WHERE fleet_id=?1",
            [fleet_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .unwrap_or((1, None, None)))
}

pub(crate) fn generation(conn: &Connection, fleet_id: i64) -> Result<i64> {
    Ok(owner(conn, fleet_id)?.0)
}

pub(crate) fn draining(conn: &Connection, fleet_id: i64) -> Result<bool> {
    Ok(owner(conn, fleet_id)?.1.is_some())
}

pub(crate) fn managed(conn: &Connection, fleet_id: i64) -> Result<bool> {
    Ok(generation(conn, fleet_id)? > 1
        || draining(conn, fleet_id)?
        || super::enabled(conn, fleet_id, "handover")?)
}

pub(crate) fn check_active(conn: &Connection, actor: &Actor) -> Result<()> {
    let (generation, drain, _) = owner(conn, actor.fleet_id)?;
    if actor.generation != generation {
        return Err(fail("conflict", "owner generation changed"));
    }
    if drain.is_some() {
        return Err(fail("busy", "Director ownership is draining"));
    }
    Ok(())
}

pub(crate) fn begin_permission_attempt(conn: &Connection, interaction_id: i64) -> Result<()> {
    let inserted = conn.execute(
        "INSERT INTO agent_permission_attempts(interaction_id) VALUES(?1)
         ON CONFLICT(interaction_id) DO NOTHING",
        [interaction_id],
    )?;
    if inserted != 1 {
        return Err(fail(
            "uncertain",
            "an earlier response attempt needs a fresh native observation",
        ));
    }
    Ok(())
}

pub(crate) fn settle_permission_attempt(conn: &Connection, interaction_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM agent_permission_attempts WHERE interaction_id=?1",
        [interaction_id],
    )?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transfer {
    successor_session_id: String,
    expected_owner_generation: i64,
    operator_authorization: bool,
    #[serde(default)]
    abort: bool,
}

fn request(conn: &Connection, actor: &Actor, params: &Value) -> Result<Transfer> {
    let request: Transfer =
        serde_json::from_value(params.clone()).map_err(|cause| fail("invalid_request", cause))?;
    if !actor.operator || !actor.is_director() || !request.operator_authorization {
        return Err(fail("forbidden", "handover requires the verified operator"));
    }
    let current = generation(conn, actor.fleet_id)?;
    if actor.generation != current || request.expected_owner_generation != current {
        return Err(fail("conflict", "owner generation changed"));
    }
    if crate::broker::require_live_fleet(conn, actor.fleet_id)?.director_member_id
        != actor.director_id
    {
        return Err(fail("forbidden", "Director binding changed"));
    }
    Ok(request)
}

pub(crate) fn prepare(
    conn: &Connection,
    actor: &Actor,
    params: &Value,
    request_id: &str,
) -> Result<()> {
    use crate::runtime::director_session::HandoverSessions;

    let request = request(conn, actor, params)?;
    let (_, drain, successor) = owner(conn, actor.fleet_id)?;
    if request.abort {
        if drain.as_deref() == Some(request_id) {
            return Err(fail("conflict", "abort requires its own request key"));
        }
        return Ok(());
    }
    if let Some(drain) = drain {
        if drain == request_id && successor.as_deref() == Some(&request.successor_session_id) {
            return Ok(());
        }
        return Err(fail("conflict", "another handover is draining"));
    }
    HandoverSessions::verify(conn, actor.fleet_id, &request.successor_session_id)?;
    conn.execute(
        "INSERT INTO agent_director_owners(fleet_id,generation,drain_request,successor_session)
         VALUES (?1,?2,?3,?4)
         ON CONFLICT(fleet_id) DO UPDATE SET drain_request=excluded.drain_request,
           successor_session=excluded.successor_session",
        params![
            actor.fleet_id,
            actor.generation,
            request_id,
            request.successor_session_id
        ],
    )?;
    Ok(())
}

pub(crate) fn handle(
    conn: &Connection,
    actor: &Actor,
    operation: &str,
    params: &Value,
    request_id: &str,
) -> Result<Value> {
    use crate::runtime::director_session::HandoverSessions;

    assert_eq!(operation, "handover");
    let request = request(conn, actor, params)?;
    let sessions = if request.abort {
        None
    } else {
        Some(HandoverSessions::verify(
            conn,
            actor.fleet_id,
            &request.successor_session_id,
        )?)
    };
    let (_, drain, successor) = owner(conn, actor.fleet_id)?;
    if successor.as_deref() != Some(&request.successor_session_id)
        || if request.abort {
            drain.is_none()
        } else {
            drain.as_deref() != Some(request_id)
        }
    {
        return Err(fail(
            "conflict",
            "handover does not match the durable drain",
        ));
    }
    let path = conn
        .path()
        .filter(|path| !path.is_empty())
        .ok_or_else(|| fail("unsupported", "handover requires a file database"))?;
    let database_url = format!("sqlite:///{path}");
    let _permit = OwnerLock::try_acquire(&database_url, actor.fleet_id)?
        .ok_or_else(|| fail("busy", "Director operation is settling"))?;
    let _layout = LayoutLock::try_acquire(&database_url, actor.fleet_id)?
        .ok_or_else(|| fail("busy", "fleet layout is busy"))?;
    let current = crate::broker::director_placement(conn, actor.fleet_id)?;
    let _old_pane = PaneLock::try_acquire(&database_url, &current)?
        .ok_or_else(|| fail("busy", "original Director pane is settling"))?;
    let _new_pane = sessions
        .as_ref()
        .map(|sessions| {
            PaneLock::try_acquire(&database_url, &sessions.placement)?
                .ok_or_else(|| fail("busy", "successor Director pane is busy"))
        })
        .transpose()?;
    require_settled(conn, actor)?;
    let last_uncertain_message_id: Option<i64> = conn.query_row(
        "SELECT MAX(message_id) FROM messages WHERE to_member_id=?1 AND status_state='uncertain'",
        [actor.director_id],
        |row| row.get(0),
    )?;
    let next = if let Some(sessions) = sessions {
        let generation = actor
            .generation
            .checked_add(1)
            .ok_or_else(|| fail("conflict", "owner generation exhausted"))?;
        sessions.transfer(conn, actor.fleet_id, actor.director_id)?;
        generation
    } else {
        HandoverSessions::verify_original(conn, actor.fleet_id)?;
        actor.generation
    };
    finish_drain(conn, actor, next)?;
    Ok(json!({
        "director_member_id": actor.director_id,
        "generation": next,
        "receipt_id": request_id,
        "last_uncertain_message_id": last_uncertain_message_id,
        "disposition": if request.abort { "aborted" } else { "transferred" }
    }))
}

fn finish_drain(conn: &Connection, actor: &Actor, next: i64) -> Result<()> {
    let changed = conn.execute(
        "UPDATE agent_director_owners SET generation=?2, drain_request=NULL, successor_session=NULL
         WHERE fleet_id=?1 AND generation=?3 AND drain_request IS NOT NULL",
        params![actor.fleet_id, next, actor.generation],
    )?;
    if changed != 1 {
        return Err(fail(
            "conflict",
            "Director ownership changed during handover",
        ));
    }
    if next != actor.generation {
        conn.execute(
            "UPDATE agent_wake_stalls AS stall SET owner_generation=?2
             WHERE stall.fleet_id=?1 AND stall.owner_generation=?3
               AND EXISTS (
                 SELECT 1 FROM member_runs AS run
                 WHERE run.run_id=stall.run_key AND run.fleet_id=stall.fleet_id
                   AND run.member_id=stall.member_id AND run.status IN ('running','degraded')
               )",
            params![actor.fleet_id, next, actor.generation],
        )?;
    }
    Ok(())
}

fn require_settled(conn: &Connection, actor: &Actor) -> Result<()> {
    let unresolved: Option<(String, i64)> = conn.query_row(
        &format!("SELECT 'message', message_id FROM messages
            WHERE to_member_id=?1 AND preview_reserved_at IS NOT NULL
         UNION ALL
         SELECT 'input receipt', input_id FROM member_input_operations i JOIN member_runs r USING(run_id)
            WHERE r.fleet_id=?2 AND {UNRESOLVED_INPUT}
         UNION ALL
         SELECT 'permission interaction', interaction_id FROM agent_permission_attempts a
            JOIN member_interactions i USING(interaction_id) JOIN member_runs r USING(run_id)
            WHERE r.fleet_id=?2 AND i.closed_at IS NULL
         UNION ALL
         SELECT 'message claim', claim_id FROM agent_delivery_claims c JOIN agent_delivery_items i USING(claim_id)
            WHERE c.fleet_id=?2 AND i.disposition IN ('claimed','uncertain')
         UNION ALL
         SELECT 'wake', wake_id FROM agent_wake_deliveries
            WHERE fleet_id=?2 AND state='submitted'
         LIMIT 1"),
        params![actor.director_id, actor.fleet_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    if let Some((kind, id)) = unresolved {
        return Err(fail(
            "uncertain",
            format!("{kind} {id} requires reconciliation before handover"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{Actor, execute};
    use crate::broker::PreviewReservation;
    use crate::broker::members::test_support::{placement, register_member};
    use crate::broker::runtime::test_support::{Fixture, settle_input};
    use crate::broker::runtime::{
        DeliveryStatus, InputDisposition, InputKind, InputState, record_input_state,
    };
    use crate::broker::{get_message, send_message};
    use crate::db::test_support::initialized_file_conn;
    use crate::digest::{canonical_json, sha256_hex};
    use crate::runtime::director_session::test_support::Launch;
    use serde_json::json;
    use tempfile::tempdir;

    fn envelope(actor: &Actor, request_id: &str, params: Value) -> Value {
        json!({
            "version": 1,
            "fleet_id": actor.fleet_id,
            "request_id": request_id,
            "params": params,
        })
    }

    fn actors(fixture: &Fixture) -> (Actor, Actor) {
        let director = Actor {
            fleet_id: fixture.fleet,
            member_id: fixture.director,
            director_id: fixture.director,
            run_id: None,
            generation: 1,
            operator: true,
        };
        let member = Actor {
            member_id: fixture.member,
            run_id: Some(fixture.run.run_id),
            operator: false,
            ..director.clone()
        };
        (director, member)
    }

    fn begin_drain(conn: &Connection, director: &Actor) {
        conn.execute(
            "INSERT INTO agent_director_owners
             (fleet_id, generation, drain_request, successor_session)
             VALUES (?1, 1, 'transfer', 'pending-successor')",
            [director.fleet_id],
        )
        .unwrap();
    }

    fn commit_transfer(conn: &mut Connection, director: &Actor) {
        let tx = conn.transaction().unwrap();
        super::finish_drain(&tx, director, 2).unwrap();
        tx.commit().unwrap();
    }

    #[test]
    fn accepted_exec_is_submitted_but_fences_handover_until_reconciled() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let (director, _) = actors(&fixture);
        let input_id = fixture
            .input(&owner, "operator-exec", InputKind::Exec)
            .input_id;
        let accepted = record_input_state(
            &mut fixture.conn,
            &owner,
            input_id,
            InputState::InProgress,
            InputState::Accepted,
        )
        .unwrap();
        assert_eq!(accepted.delivery().status, DeliveryStatus::Submitted);

        let mut reopened = fixture.reopen();
        let error = require_settled(&reopened, &director).unwrap_err();
        assert_eq!(
            error.message(),
            format!("uncertain: input receipt {input_id} requires reconciliation before handover")
        );
        let settled = settle_input(
            &mut reopened,
            &owner,
            input_id,
            InputState::Accepted,
            InputDisposition::Submitted,
            "audit:pane",
        )
        .unwrap();
        assert_eq!(settled.delivery().status, DeliveryStatus::Submitted);
        require_settled(&reopened, &director).unwrap();
    }

    #[test]
    fn direct_member_assignment_fences_handover_until_acknowledged() {
        let mut fixture = Fixture::new();
        fixture.activate();
        let (director, member) = actors(&fixture);
        let enable = envelope(
            &director,
            "enable-messaging",
            json!({"name": "messaging", "state": "enabled", "expected_generation": 0}),
        );
        execute(&mut fixture.conn, &director, "capability", &enable).unwrap();
        let tx = fixture.conn.transaction().unwrap();
        let workflow = crate::agent::workflow::handle(
            &tx,
            &director,
            "workflow-open",
            &json!({
                "kind": "create",
                "entry_mode": "fresh",
                "path": fixture._dir.path().join("absent.md"),
                "document_condition": "absent",
            }),
            "open-workflow",
        )
        .unwrap();
        let workflow_id = workflow["workflow_id"].as_i64().unwrap();
        crate::agent::messaging::preauthorize(
            &tx,
            member.member_id,
            member.run_id.unwrap(),
            workflow_id,
            workflow["revision"].as_i64().unwrap(),
            None,
            "Review the synthetic fixture",
        )
        .unwrap();
        tx.commit().unwrap();
        let ready = envelope(&member, "ready", json!({"workflow_id": workflow_id}));
        let result = execute(&mut fixture.conn, &member, "ready", &ready).unwrap();
        assert_eq!(result["delivery_mode"], "direct");
        let claim_id = result["assignment_delivery_receipt_id"].as_i64().unwrap();
        begin_drain(&fixture.conn, &director);

        let mut reopened = fixture.reopen();
        let error = require_settled(&reopened, &director).unwrap_err();
        assert_eq!(
            error.message(),
            format!("uncertain: message claim {claim_id} requires reconciliation before handover")
        );
        let ack = json!({"ready_request_id": "ready", "assignment_delivery_receipt_id": claim_id});
        let result = execute(
            &mut reopened,
            &member,
            "assignment-ack",
            &envelope(&member, "ack", ack.clone()),
        )
        .unwrap();
        assert_eq!(result["disposition"], "delivered");
        require_settled(&reopened, &director).unwrap();

        commit_transfer(&mut reopened, &director);
        let current_member = Actor {
            generation: 2,
            ..member
        };
        let stale = execute(
            &mut reopened,
            &current_member,
            "assignment-ack",
            &envelope(&current_member, "late-ack", ack),
        )
        .unwrap_err();
        assert_eq!(
            stale.message(),
            "not_found: matching assignment delivery receipt not found"
        );
    }

    #[test]
    fn submitted_wake_fences_handover_until_acknowledged_by_its_owner() {
        use crate::agent::wake::{
            latest_pending, observe_assignment, publish_wake, reconcile_wake, set_goal,
            submit_wake, tick_stall,
        };

        let mut fixture = Fixture::new();
        fixture.activate();
        let (director, member) = actors(&fixture);
        let assigned_at = 10_000;
        let deadline = assigned_at + 120_000;
        observe_assignment(
            &fixture.conn,
            member.fleet_id,
            member.member_id,
            "assignment-1",
            assigned_at,
            "assigned",
        )
        .unwrap();
        let goal = set_goal(&fixture.conn, &member, 0, true).unwrap();
        let sequence =
            publish_wake(&fixture.conn, member.fleet_id, member.member_id, "assigned").unwrap();
        let wake = reconcile_wake(&fixture.conn, &member, goal, true)
            .unwrap()
            .unwrap();
        assert!(submit_wake(&fixture.conn, &member, wake.wake_id, goal).unwrap());
        begin_drain(&fixture.conn, &director);

        let mut reopened = fixture.reopen();
        let error = require_settled(&reopened, &director).unwrap_err();
        assert!(error.message().starts_with("uncertain:"), "{error}");
        assert_eq!(
            latest_pending(&reopened, member.fleet_id, member.member_id).unwrap(),
            Some(sequence)
        );
        let ack = json!({"wake_id": wake.wake_id, "goal_generation": goal});
        let result = execute(
            &mut reopened,
            &member,
            "wake-ack",
            &envelope(&member, "ack", ack.clone()),
        )
        .unwrap();
        assert_eq!(result["acknowledged"], true);
        assert_eq!(
            latest_pending(&reopened, member.fleet_id, member.member_id).unwrap(),
            None
        );
        require_settled(&reopened, &director).unwrap();

        commit_transfer(&mut reopened, &director);
        drop(reopened);
        let mut reopened = fixture.reopen();
        let current_member = Actor {
            generation: generation(&reopened, member.fleet_id).unwrap(),
            ..member.clone()
        };
        assert_eq!(current_member.generation, 2);
        for actor in [&member, &current_member] {
            let stale = execute(
                &mut reopened,
                actor,
                "wake-ack",
                &envelope(actor, "late-ack", ack.clone()),
            )
            .unwrap_err();
            assert!(stale.message().starts_with("conflict:"), "{stale}");
        }

        let pending = |conn: &Connection| {
            latest_pending(conn, current_member.fleet_id, current_member.member_id).unwrap()
        };
        tick_stall(&reopened, &current_member, deadline - 1).unwrap();
        assert_eq!(pending(&reopened), None);
        tick_stall(&reopened, &current_member, deadline).unwrap();
        let stall_sequence = pending(&reopened).unwrap();
        let event_id: String = reopened
            .query_row(
                "SELECT event_id FROM agent_wake_events WHERE sequence=?1",
                [stall_sequence],
                |row| row.get(0),
            )
            .unwrap();
        let stall: Value = serde_json::from_str(&event_id).unwrap();
        assert_eq!(stall["kind"], "stall");
        assert_eq!(stall["receipt"], "assignment-1");
        assert_eq!(stall["last_progress_ms"], assigned_at);
        assert_eq!(stall["deadline_ms"], deadline);

        tick_stall(&reopened, &current_member, deadline + 1).unwrap();
        assert_eq!(pending(&reopened), Some(stall_sequence));
    }

    #[test]
    fn refused_handover_preserves_the_current_director_and_queued_delivery() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let binding = launch.bind(&mut conn);
        let session_id: String = conn
            .query_row(
                "SELECT session_id FROM director_sessions WHERE fleet_id=?1",
                [binding.fleet_id],
                |row| row.get(0),
            )
            .unwrap();
        let sender = register_member(
            &mut conn,
            binding.fleet_id,
            "worker",
            &placement(Some("%2")),
        )
        .unwrap();
        let queued = send_message(
            &mut conn,
            sender.member_id,
            binding.director_id,
            "still queued",
        )
        .unwrap();

        for (case, operator, expected_generation, successor, code) in [
            (
                "unverified operator",
                false,
                1,
                "unknown-successor",
                "forbidden",
            ),
            ("stale generation", true, 2, "unknown-successor", "conflict"),
            (
                "attached successor",
                true,
                1,
                session_id.as_str(),
                "conflict",
            ),
        ] {
            let actor = Actor {
                fleet_id: binding.fleet_id,
                member_id: binding.director_id,
                director_id: binding.director_id,
                run_id: None,
                generation: 1,
                operator,
            };
            let params = json!({
                "successor_session_id": successor,
                "expected_owner_generation": expected_generation,
                "operator_authorization": true
            });
            let error = handle(&conn, &actor, "handover", &params, case).unwrap_err();
            assert!(error.message().starts_with(code), "{case}: {error}");
            assert_eq!(
                launch.session.binding(&conn).unwrap(),
                Some(binding.clone()),
                "{case}"
            );
            assert_eq!(
                get_message(&conn, queued.message_id).unwrap(),
                queued,
                "{case}"
            );
        }
    }

    #[test]
    fn reopened_drain_holds_writes_and_abort_waits_for_a_reserved_preview() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let binding = launch.bind(&mut conn);
        let actor = Actor {
            fleet_id: binding.fleet_id,
            member_id: binding.director_id,
            director_id: binding.director_id,
            run_id: None,
            generation: 1,
            operator: true,
        };
        let enable = envelope(
            &actor,
            "enable-handover",
            json!({"name": "handover", "state": "enabled", "expected_generation": 0}),
        );
        execute(&mut conn, &actor, "capability", &enable).unwrap();
        let sender =
            register_member(&mut conn, actor.fleet_id, "worker", &placement(Some("%2"))).unwrap();
        let queued =
            send_message(&mut conn, sender.member_id, actor.director_id, "queued").unwrap();
        let reservation = PreviewReservation {
            recipient: actor.director_id,
            message_id: queued.message_id,
        };
        let stamp = "2026-12-31T00:00:00Z";
        let tx = conn.transaction().unwrap();
        reservation.reserve(&tx, stamp).unwrap();
        tx.execute(
            "INSERT INTO agent_director_owners
             (fleet_id, generation, drain_request, successor_session)
             VALUES (?1, 1, 'transfer', 'pending-successor')",
            [actor.fleet_id],
        )
        .unwrap();
        tx.commit().unwrap();
        let database_url = format!("sqlite:///{}", conn.path().unwrap());
        drop(conn);
        let mut conn = crate::db::connect(&database_url).unwrap();
        let transfer_params = json!({
            "successor_session_id": "pending-successor",
            "expected_owner_generation": 1,
            "operator_authorization": true,
        });
        prepare(&conn, &actor, &transfer_params, "transfer").unwrap();

        let write = envelope(
            &actor,
            "enable-capture",
            json!({"name": "capture", "state": "enabled", "expected_generation": 0}),
        );
        let held = execute(&mut conn, &actor, "capability", &write).unwrap_err();
        assert!(held.message().starts_with("busy:"), "{held}");

        let mut abort_params = transfer_params;
        abort_params["abort"] = json!(true);
        let abort = envelope(&actor, "abort", abort_params);
        let unsettled = execute(&mut conn, &actor, "handover", &abort).unwrap_err();
        assert!(unsettled.message().starts_with("uncertain:"), "{unsettled}");
        assert_eq!(
            launch.session.binding(&conn).unwrap(),
            Some(binding.clone())
        );

        let tx = conn.transaction().unwrap();
        reservation.release(&tx, stamp).unwrap();
        tx.commit().unwrap();
        let result = execute(&mut conn, &actor, "handover", &abort).unwrap();
        assert_eq!(result["disposition"], "aborted");
        assert_eq!(result["generation"], 1);
        assert_eq!(
            execute(&mut conn, &actor, "handover", &abort).unwrap(),
            result
        );
        assert_eq!(launch.session.binding(&conn).unwrap(), Some(binding));
        assert_eq!(get_message(&conn, queued.message_id).unwrap(), queued);
        assert_eq!(
            execute(&mut conn, &actor, "capability", &write).unwrap()["generation"],
            1
        );
    }

    #[test]
    fn reopened_transfer_replays_its_receipt_and_fences_new_old_owner_requests() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let binding = launch.bind(&mut conn);
        let successor: String = conn
            .query_row(
                "SELECT session_id FROM director_sessions WHERE fleet_id=?1",
                [binding.fleet_id],
                |row| row.get(0),
            )
            .unwrap();
        let old = Actor {
            fleet_id: binding.fleet_id,
            member_id: binding.director_id,
            director_id: binding.director_id,
            run_id: None,
            generation: 1,
            operator: true,
        };
        let enable = envelope(
            &old,
            "enable-handover",
            json!({"name": "handover", "state": "enabled", "expected_generation": 0}),
        );
        execute(&mut conn, &old, "capability", &enable).unwrap();
        let transfer = envelope(
            &old,
            "transfer",
            json!({
                "successor_session_id": successor,
                "expected_owner_generation": 1,
                "operator_authorization": true,
            }),
        );
        let receipt = json!({
            "director_member_id": binding.director_id,
            "generation": 2,
            "receipt_id": "transfer",
            "last_uncertain_message_id": null,
            "disposition": "transferred",
        });
        let tx = conn.transaction().unwrap();
        tx.execute(
            "INSERT INTO agent_director_owners (fleet_id, generation) VALUES (?1, 2)",
            [old.fleet_id],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO agent_receipts
             (fleet_id, member_id, generation, operator, operation, request_id, digest, result)
             VALUES (?1, ?2, 1, 1, 'handover', 'transfer', ?3, ?4)",
            params![
                old.fleet_id,
                old.director_id,
                sha256_hex(canonical_json(&transfer).as_bytes()),
                receipt.to_string(),
            ],
        )
        .unwrap();
        tx.commit().unwrap();
        let database_url = format!("sqlite:///{}", conn.path().unwrap());
        drop(conn);
        let mut conn = crate::db::connect(&database_url).unwrap();

        assert_eq!(
            execute(&mut conn, &old, "handover", &transfer).unwrap(),
            receipt
        );
        let mut new_request = transfer;
        new_request["request_id"] = json!("new-transfer");
        let stale = execute(&mut conn, &old, "handover", &new_request).unwrap_err();
        assert_eq!(stale.message(), "conflict: owner generation changed");
        let write = envelope(
            &old,
            "enable-capture",
            json!({"name": "capture", "state": "enabled", "expected_generation": 0}),
        );
        let stale = execute(&mut conn, &old, "capability", &write).unwrap_err();
        assert_eq!(stale.message(), "conflict: owner generation changed");
        let current = Actor {
            generation: 2,
            ..old
        };
        assert_eq!(
            execute(&mut conn, &current, "capability", &write).unwrap()["generation"],
            1
        );
        assert_eq!(launch.session.binding(&conn).unwrap(), Some(binding));
    }
}
