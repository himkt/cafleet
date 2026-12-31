use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, from_value, json};
use std::sync::mpsc::{self, SyncSender};

use super::{Actor, evidence, fail};
use crate::broker::runtime::{self, RunOwner, RuntimeEventKind};
use crate::error::Result;

pub(crate) const SCHEMA: &str = "
CREATE TABLE agent_capture_chunks (
    run_id INTEGER NOT NULL REFERENCES member_runs(run_id),
    owner_epoch INTEGER NOT NULL,
    stream_generation INTEGER NOT NULL CHECK(stream_generation > 0),
    sequence INTEGER NOT NULL CHECK(sequence > 0),
    rows INTEGER NOT NULL CHECK(rows > 0),
    columns INTEGER NOT NULL CHECK(columns > 0),
    evidence_id TEXT NOT NULL REFERENCES agent_evidence(evidence_id) ON DELETE CASCADE,
    PRIMARY KEY (run_id, owner_epoch, stream_generation, sequence)
);
";

const PAGE_SIZE: i64 = 100;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventParams {
    message_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CaptureParams {
    member_id: i64,
    cursor: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    database_instance: String,
    reader_id: i64,
    reader_generation: i64,
    capability_generation: i64,
    target_id: i64,
    run_id: i64,
    owner_epoch: i64,
    stream_generation: i64,
    sequence: i64,
}

pub(crate) fn handle(
    conn: &Connection,
    actor: &Actor,
    operation: &str,
    params: &Value,
    _request_id: &str,
) -> Result<Value> {
    let invalid = |cause: serde_json::Error| fail("invalid_request", cause);
    match operation {
        "event-inspect" => {
            let EventParams { message_id } = from_value(params.clone()).map_err(invalid)?;
            Ok(inspect_event(conn, actor, message_id)?.0)
        }
        "capture" => capture(conn, actor, from_value(params.clone()).map_err(invalid)?),
        _ => Err(fail("unsupported", "unknown inspection operation")),
    }
}

fn inspect_event(
    conn: &Connection,
    actor: &Actor,
    message_id: i64,
) -> Result<(Value, Option<crate::runtime::PermissionInspectInput>)> {
    if message_id <= 0 {
        return Err(fail("invalid_request", "message_id must be positive"));
    }
    let exists: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE message_id=?1)",
        [message_id],
        |row| row.get(0),
    )?;
    if !exists {
        return Err(fail("not_found", "message not found"));
    }
    let message = crate::broker::get_message(conn, message_id)?;
    if message.to_member_id != actor.member_id {
        return Err(fail("forbidden", "message belongs to another inbox"));
    }
    let integrity = |cause: crate::error::CafleetError| fail("integrity_error", cause.message());
    let event_id = runtime::verified_message_event_id(conn, &message).map_err(integrity)?;
    let mut data = json!({"message_id": message_id, "event_id": event_id, "actionable": false});
    let Some(event_id) = event_id else {
        data["reason"] = json!("ordinary_message");
        return Ok((data, None));
    };
    let view = runtime::get_event(conn, event_id).map_err(integrity)?;
    if view.run.run.fleet_id != actor.fleet_id || view.run.run.director_member_id != actor.member_id
    {
        return Err(fail(
            "forbidden",
            "event belongs to another fleet or Director",
        ));
    }
    if view.event.kind == RuntimeEventKind::InteractionOpened
        && let Some(interaction) = view.interaction
        && interaction.closed_at.is_none()
    {
        data["reason"] = json!("live_inspection_unavailable");
        let input = crate::runtime::PermissionInspectInput {
            event_id,
            interaction_id: interaction.interaction_id,
            director_member_id: actor.member_id,
        };
        return Ok((data, Some(input)));
    }
    data["reason"] = json!("no_open_request");
    Ok((data, None))
}

pub(crate) fn enrich_event(
    conn: &mut Connection,
    settings: &crate::config::Settings,
    actor: &Actor,
    verified: Value,
) -> Result<Value> {
    let message_id = verified["message_id"]
        .as_i64()
        .ok_or_else(|| fail("integrity_error", "event inspection omitted the message ID"))?;
    let tx = conn.transaction()?;
    let (mut data, request) = inspect_event(&tx, actor, message_id)?;
    tx.commit()?;
    if data["event_id"] != verified["event_id"] {
        return Err(fail(
            "integrity_error",
            "message association changed during inspection",
        ));
    }
    let Some(request) = request else {
        return Ok(data);
    };
    if super::handover::generation(conn, actor.fleet_id)? != actor.generation {
        return Err(fail(
            "conflict",
            "Director generation changed before inspection",
        ));
    }
    if let Ok((inspection, missing)) =
        crate::runtime::inspect_permission(conn, settings, &request, crate::time::Deadline::new())
    {
        if super::handover::generation(conn, actor.fleet_id)? != actor.generation {
            return Err(fail(
                "conflict",
                "Director generation changed during inspection",
            ));
        }
        let actionable = inspection.answer_capability == runtime::Coverage::Tested;
        data["actionable"] = json!(actionable);
        data["reason"] = json!(inspection.capability_reason);
        data["request"] =
            crate::output::json::permission_inspection(&inspection, &missing)["request"].clone();
        data["owner_generation"] = json!(actor.generation);
        if super::handover::managed(conn, actor.fleet_id)? {
            data["request"]["owner_generation"] = json!(actor.generation);
            data["request"]["response_commands"] = json!(crate::cli::managed_permission_commands(
                &inspection,
                settings,
                actor.generation
            ));
        }
    }
    Ok(data)
}

pub(crate) struct CaptureObservation<'a> {
    pub(crate) stream_generation: i64,
    pub(crate) sequence: i64,
    pub(crate) rows: u16,
    pub(crate) columns: u16,
    pub(crate) bytes: &'a [u8],
}

pub(crate) struct CaptureRecorder {
    sender: SyncSender<Frame>,
    stream_generation: i64,
    sequence: i64,
    tail: Vec<u8>,
}

struct Frame {
    stream_generation: i64,
    sequence: i64,
    rows: u16,
    columns: u16,
    bytes: Vec<u8>,
}

pub(crate) fn enabled_generation(conn: &Connection, fleet_id: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT generation FROM agent_capabilities
             WHERE fleet_id=?1 AND name='capture' AND state='enabled'",
            [fleet_id],
            |row| row.get(0),
        )
        .optional()?)
}

impl CaptureRecorder {
    pub(crate) fn start(
        database_url: &str,
        owner: RunOwner,
        fleet_id: i64,
        capability_generation: i64,
    ) -> Result<Self> {
        let mut conn = crate::db::connect(database_url)?;
        conn.busy_timeout(std::time::Duration::from_millis(100))?;
        let (sender, receiver) = mpsc::sync_channel::<Frame>(16);
        std::thread::Builder::new()
            .name("cafleet-capture".into())
            .spawn(move || {
                for frame in receiver {
                    let result = (|| -> Result<bool> {
                        let tx = conn
                            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                        if enabled_generation(&tx, fleet_id)? != Some(capability_generation) {
                            return Ok(false);
                        }
                        record_capture(
                            &tx,
                            &owner,
                            CaptureObservation {
                                stream_generation: frame.stream_generation,
                                sequence: frame.sequence,
                                rows: frame.rows,
                                columns: frame.columns,
                                bytes: &frame.bytes,
                            },
                        )?;
                        tx.commit()?;
                        Ok(true)
                    })();
                    match result {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(cause) => {
                            eprintln!("Capture chunk {} unavailable: {cause}", frame.sequence);
                        }
                    }
                }
            })
            .map_err(crate::runtime::io_error)?;
        Ok(Self {
            sender,
            stream_generation: 1,
            sequence: 0,
            tail: Vec::new(),
        })
    }

    pub(crate) fn observe(&mut self, rows: u16, columns: u16, bytes: &[u8]) -> bool {
        if self.redraw_observed(bytes) {
            self.stream_generation = self
                .stream_generation
                .checked_add(1)
                .expect("capture generation fits i64");
            self.sequence = 0;
        }
        self.sequence = self
            .sequence
            .checked_add(1)
            .expect("capture sequence fits i64");
        // The terminal remains responsive under backpressure; a subsequent recorded
        // sequence exposes the gap to readers.
        let sent = self.sender.try_send(Frame {
            stream_generation: self.stream_generation,
            sequence: self.sequence,
            rows,
            columns,
            bytes: bytes.to_vec(),
        });
        !matches!(sent, Err(mpsc::TrySendError::Disconnected(_)))
    }

    fn redraw_observed(&mut self, bytes: &[u8]) -> bool {
        const RESET_MARKERS: [&[u8]; 4] = [b"\x1bc", b"\x1b[2J", b"\x1b[?1049h", b"\x1b[?1049l"];
        const TAIL_LIMIT: usize = 7;
        let previous_length = self.tail.len();
        self.tail.extend_from_slice(bytes);
        let reset = RESET_MARKERS.iter().any(|marker| {
            self.tail
                .windows(marker.len())
                .enumerate()
                .any(|(start, window)| start + marker.len() > previous_length && window == *marker)
        });
        let keep_from = self.tail.len().saturating_sub(TAIL_LIMIT);
        self.tail.drain(..keep_from);
        reset
    }
}

pub(crate) fn record_capture(
    conn: &Connection,
    owner: &RunOwner,
    observation: CaptureObservation<'_>,
) -> Result<()> {
    if conn.is_autocommit() {
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
        append(&tx, owner, observation)?;
        tx.commit()?;
        return Ok(());
    }
    append(conn, owner, observation)
}

fn append(conn: &Connection, owner: &RunOwner, observation: CaptureObservation<'_>) -> Result<()> {
    let run = runtime::validate_owner(conn, owner)?;
    if run.status.terminal() {
        return Err(fail("conflict", "capture requires a live run"));
    }
    let CaptureObservation {
        stream_generation,
        sequence,
        rows,
        columns,
        bytes,
    } = observation;
    if stream_generation <= 0 || sequence <= 0 || rows == 0 || columns == 0 {
        return Err(fail(
            "invalid_request",
            "capture requires positive stream coordinates and geometry",
        ));
    }
    let latest: Option<(i64, i64)> = conn
        .query_row(
            "SELECT stream_generation, sequence FROM agent_capture_chunks
         WHERE run_id=?1 AND owner_epoch=?2 ORDER BY stream_generation DESC, sequence DESC LIMIT 1",
            params![run.run_id, owner.owner_epoch],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if latest.is_some_and(|position| (stream_generation, sequence) <= position) {
        return Err(fail("conflict", "capture position must advance"));
    }
    let producer = Actor {
        fleet_id: run.fleet_id,
        member_id: run.member_id,
        director_id: run.director_member_id,
        run_id: Some(run.run_id),
        generation: owner.owner_epoch,
        operator: false,
    };
    let id = evidence::publish(conn, &producer, "capture", "director", bytes)?;
    conn.execute(
        "INSERT INTO agent_capture_chunks
         (run_id, owner_epoch, stream_generation, sequence, rows, columns, evidence_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            run.run_id,
            owner.owner_epoch,
            stream_generation,
            sequence,
            rows,
            columns,
            id
        ],
    )?;
    Ok(())
}

fn capture(conn: &Connection, actor: &Actor, params: CaptureParams) -> Result<Value> {
    let CaptureParams { member_id, cursor } = params;
    if member_id <= 0 {
        return Err(fail("invalid_request", "member_id must be positive"));
    }
    if !actor.is_director() && member_id != actor.member_id {
        return Err(fail(
            "forbidden",
            "capture target belongs to another member",
        ));
    }
    if crate::broker::get_member(conn, member_id, actor.fleet_id)?.is_none() {
        return Err(fail("forbidden", "capture target is outside the fleet"));
    }
    let run_id: i64 = conn.query_row(
        "SELECT run_id FROM member_runs WHERE member_id=?1 AND fleet_id=?2 ORDER BY run_id DESC LIMIT 1",
        params![member_id, actor.fleet_id],
        |row| row.get(0),
    ).optional()?.ok_or_else(|| fail("not_found", "capture target has no runner"))?;
    if !actor.is_director() && actor.run_id != Some(run_id) {
        return Err(fail(
            "forbidden",
            "capture caller is outside the current run",
        ));
    }
    let run = runtime::get_run(conn, run_id)?;
    let identity = runtime::database_identity(conn)?;
    if identity != run.database_identity_json {
        return Err(fail(
            "integrity_error",
            "capture run belongs to another database instance",
        ));
    }
    let database_instance = identity["instance_id"]
        .as_str()
        .expect("validated database instance");
    let capability_generation = super::capability_generation(conn, actor.fleet_id, "capture")?;
    let (generation, latest_sequence, rows, columns): (i64, i64, u16, u16) = conn
        .query_row(
            "SELECT stream_generation, sequence, rows, columns FROM agent_capture_chunks
         WHERE run_id=?1 AND owner_epoch=?2 ORDER BY stream_generation DESC, sequence DESC LIMIT 1",
            params![run_id, run.owner_epoch],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?
        .ok_or_else(|| fail("unsupported", "no current capture recording is available"))?;

    let mut sequence = 0;
    let mut reset = false;
    if let Some(cursor) = cursor {
        let invalid = || fail("stale_cursor", "invalid or mismatched capture cursor");
        let bytes = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| invalid())?;
        let cursor: Cursor = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if cursor.database_instance != database_instance
            || cursor.reader_id != actor.member_id
            || cursor.reader_generation != actor.generation
            || cursor.capability_generation != capability_generation
            || cursor.target_id != member_id
            || cursor.sequence < 0
        {
            return Err(invalid());
        }
        let cursor_stream = (cursor.run_id, cursor.owner_epoch, cursor.stream_generation);
        let current_stream = (run_id, run.owner_epoch, generation);
        if (cursor_stream, cursor.sequence) > (current_stream, latest_sequence) {
            return Err(invalid());
        }
        reset = cursor_stream != current_stream;
        if !reset {
            let present: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM agent_capture_chunks WHERE run_id=?1
                 AND owner_epoch=?2 AND stream_generation=?3 AND sequence=?4)",
                params![run_id, run.owner_epoch, generation, cursor.sequence],
                |row| row.get(0),
            )?;
            if present {
                sequence = cursor.sequence;
            } else {
                reset = true;
            }
        }
    }

    let mut stmt = conn.prepare(
        "SELECT sequence, evidence_id, rows, columns FROM agent_capture_chunks
         WHERE run_id=?1 AND owner_epoch=?2 AND stream_generation=?3 AND sequence>?4
         ORDER BY sequence LIMIT ?5",
    )?;
    let mut chunks = stmt.query(params![
        run_id,
        run.owner_epoch,
        generation,
        sequence,
        PAGE_SIZE + 1
    ])?;
    let mut evidence_ids = Vec::<String>::new();
    let mut observations = Vec::new();
    let mut more = false;
    while let Some(chunk) = chunks.next()? {
        if evidence_ids.len() == PAGE_SIZE as usize {
            more = true;
            break;
        }
        let next: i64 = chunk.get(0)?;
        reset |= sequence.checked_add(1) != Some(next);
        sequence = next;
        let id: String = chunk.get(1)?;
        let rows: u16 = chunk.get(2)?;
        let columns: u16 = chunk.get(3)?;
        observations.push(json!({"sequence": next, "rows": rows, "columns": columns}));
        evidence_ids.push(id);
    }
    let cursor = Cursor {
        database_instance: database_instance.to_owned(),
        reader_id: actor.member_id,
        reader_generation: actor.generation,
        capability_generation,
        target_id: member_id,
        run_id,
        owner_epoch: run.owner_epoch,
        stream_generation: generation,
        sequence,
    };
    let cursor =
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&cursor).expect("capture cursor serializes"));
    Ok(json!({
        "run_id": run_id,
        "stream_generation": generation,
        "geometry": {"rows": rows, "columns": columns},
        "reset": reset,
        "cursor": cursor,
        "more": more,
        "evidence_ids": evidence_ids,
        "observations": observations,
        "coverage": "recorded_chunks",
        "screen_reconstruction": "unverified"
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::Actor;
    use crate::broker::runtime::test_support::Fixture;
    use crate::broker::send_message;
    use serde_json::{Value, json};

    fn director(fixture: &Fixture) -> Actor {
        Actor {
            fleet_id: fixture.fleet,
            member_id: fixture.director,
            director_id: fixture.director,
            run_id: None,
            generation: 1,
            operator: false,
        }
    }

    fn capture_page(fixture: &Fixture, cursor: Option<&Value>) -> Result<Value> {
        let mut params = json!({"member_id": fixture.member});
        if let Some(cursor) = cursor {
            params["cursor"] = cursor.clone();
        }
        handle(
            &fixture.conn,
            &director(fixture),
            "capture",
            &params,
            "capture-page",
        )
    }

    fn capture_bytes(fixture: &Fixture, page: &Value) -> Vec<Vec<u8>> {
        page["evidence_ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|id| {
                evidence::read(&fixture.conn, &director(fixture), id.as_str().unwrap()).unwrap()
            })
            .collect()
    }

    fn record_chunk(fixture: &Fixture, owner: &RunOwner, sequence: i64, bytes: &[u8]) {
        record_capture(
            &fixture.conn,
            owner,
            CaptureObservation {
                stream_generation: 1,
                sequence,
                rows: 24,
                columns: 80,
                bytes,
            },
        )
        .unwrap();
    }

    #[test]
    fn event_inspection_distinguishes_durable_associations_from_identical_message_text() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let event = fixture.open(&owner);
        let event_message = event.message_id.unwrap();
        let body = event.payload_json.to_string();
        let ordinary =
            send_message(&mut fixture.conn, fixture.member, fixture.director, &body).unwrap();
        let actor = director(&fixture);

        for (case, message_id, event_id) in [
            ("associated", event_message, json!(event.event_id)),
            ("ordinary", ordinary.message_id, Value::Null),
        ] {
            let data = handle(
                &fixture.conn,
                &actor,
                "event-inspect",
                &json!({"message_id": message_id}),
                case,
            )
            .unwrap();
            assert_eq!(data["message_id"], message_id, "{case}");
            assert_eq!(data.get("event_id"), Some(&event_id), "{case}");
            assert_eq!(data["actionable"], false, "{case}");
        }

        fixture
            .conn
            .execute(
                "UPDATE messages SET text=text || ' ' WHERE message_id=?1",
                [event_message],
            )
            .unwrap();
        let error = handle(
            &fixture.conn,
            &actor,
            "event-inspect",
            &json!({"message_id": event_message}),
            "tampered",
        )
        .unwrap_err();
        assert!(error.message().starts_with("integrity_error"), "{error}");
    }

    #[test]
    fn inspection_and_capture_enforce_the_authenticated_member_scope() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let event = fixture.open(&owner);
        let message_id = event.message_id.unwrap();
        let unrelated = fixture.second_owner();
        let unrelated = crate::broker::runtime::get_run(&fixture.conn, unrelated.run_id).unwrap();
        let actor = Actor {
            member_id: unrelated.member_id,
            run_id: Some(unrelated.run_id),
            ..director(&fixture)
        };
        for (operation, params) in [
            ("event-inspect", json!({"message_id": message_id})),
            ("capture", json!({"member_id": fixture.member})),
        ] {
            let error = handle(&fixture.conn, &actor, operation, &params, operation).unwrap_err();
            assert!(
                error.message().starts_with("forbidden"),
                "{operation}: {error}"
            );
        }
    }

    #[test]
    fn capture_cursor_returns_exact_appends_and_resets_after_a_split_redraw() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let (sender, receiver) = mpsc::sync_channel(1);
        let mut recorder = CaptureRecorder {
            sender,
            stream_generation: 1,
            sequence: 0,
            tail: Vec::new(),
        };
        let mut observe = |rows, columns, bytes: &[u8]| {
            assert!(recorder.observe(rows, columns, bytes));
            let frame = receiver.try_recv().unwrap();
            record_capture(
                &fixture.conn,
                &owner,
                CaptureObservation {
                    stream_generation: frame.stream_generation,
                    sequence: frame.sequence,
                    rows: frame.rows,
                    columns: frame.columns,
                    bytes: &frame.bytes,
                },
            )
            .unwrap();
        };

        observe(24, 80, b"first\x00");
        let baseline = capture_page(&fixture, None).unwrap();
        assert_eq!(baseline["run_id"], fixture.run.run_id);
        assert_eq!(baseline["stream_generation"], 1);
        assert_eq!(baseline["geometry"], json!({"rows": 24, "columns": 80}));
        assert_eq!(capture_bytes(&fixture, &baseline), [b"first\x00".to_vec()]);

        observe(30, 100, b"second\xff");
        observe(30, 100, b"third\r\n\x1b[?1049");
        let delta = capture_page(&fixture, Some(&baseline["cursor"])).unwrap();
        assert_eq!(delta["reset"], false);
        assert_eq!(delta["geometry"], json!({"rows": 30, "columns": 100}));
        assert_eq!(
            capture_bytes(&fixture, &delta),
            [b"second\xff".to_vec(), b"third\r\n\x1b[?1049".to_vec()]
        );

        observe(30, 100, b"h");
        let reset = capture_page(&fixture, Some(&delta["cursor"])).unwrap();
        assert_eq!(reset["stream_generation"], 2);
        assert_eq!(reset["reset"], true);
        assert_eq!(reset["screen_reconstruction"], "unverified");
        assert_eq!(capture_bytes(&fixture, &reset), [b"h".to_vec()]);
        assert_eq!(
            capture_bytes(&fixture, &delta),
            [b"second\xff".to_vec(), b"third\r\n\x1b[?1049".to_vec()]
        );
        assert_eq!(capture_bytes(&fixture, &baseline), [b"first\x00".to_vec()]);

        observe(30, 100, b"redrawn");
        let resumed = capture_page(&fixture, Some(&reset["cursor"])).unwrap();
        assert_eq!(resumed["stream_generation"], 2);
        assert_eq!(resumed["reset"], false);
        assert_eq!(capture_bytes(&fixture, &resumed), [b"redrawn".to_vec()]);
    }

    #[test]
    fn capture_cursor_reports_missing_sequences_with_remaining_evidence() {
        for (case, next_sequence, expire_cursor) in
            [("sequence gap", 3, false), ("expired cursor", 2, true)]
        {
            let mut fixture = Fixture::new();
            let owner = fixture.activate();
            record_chunk(&fixture, &owner, 1, b"baseline");
            let baseline = capture_page(&fixture, None).unwrap();
            record_chunk(&fixture, &owner, next_sequence, b"available");
            if expire_cursor {
                let removed = fixture
                    .conn
                    .execute(
                        "DELETE FROM agent_evidence WHERE evidence_id=?1",
                        [baseline["evidence_ids"][0].as_str().unwrap()],
                    )
                    .unwrap();
                assert_eq!(removed, 1, "{case}");
            }

            let reset = capture_page(&fixture, Some(&baseline["cursor"]))
                .unwrap_or_else(|err| panic!("{case}: {err}"));
            assert_eq!(reset["reset"], true, "{case}");
            assert_eq!(reset["screen_reconstruction"], "unverified", "{case}");
            assert_eq!(
                reset["observations"][0]["sequence"], next_sequence,
                "{case}"
            );
            assert_eq!(
                capture_bytes(&fixture, &reset),
                [b"available".to_vec()],
                "{case}"
            );

            record_chunk(&fixture, &owner, next_sequence + 1, b"continued");
            let resumed = capture_page(&fixture, Some(&reset["cursor"]))
                .unwrap_or_else(|err| panic!("{case}: {err}"));
            assert_eq!(resumed["reset"], false, "{case}");
            assert_eq!(
                capture_bytes(&fixture, &resumed),
                [b"continued".to_vec()],
                "{case}"
            );
        }
    }

    #[test]
    fn capture_cursor_resets_to_the_new_owner_recording_on_the_same_run() {
        let mut fixture = Fixture::new();
        let original = fixture.activate();
        record_chunk(&fixture, &original, 1, b"original owner");
        let baseline = capture_page(&fixture, None).unwrap();

        let successor = fixture.recoverer();
        record_chunk(&fixture, &successor, 1, b"successor");
        let reset = capture_page(&fixture, Some(&baseline["cursor"])).unwrap();
        assert_eq!(reset["run_id"], baseline["run_id"]);
        assert_eq!(reset["stream_generation"], baseline["stream_generation"]);
        assert_eq!(reset["reset"], true);
        assert_eq!(capture_bytes(&fixture, &reset), [b"successor".to_vec()]);
        assert_eq!(
            capture_bytes(&fixture, &baseline),
            [b"original owner".to_vec()]
        );
    }

    #[test]
    fn capture_cursor_rejects_a_previous_capability_generation() {
        let mut fixture = Fixture::new();
        let owner = fixture.activate();
        let actor = director(&fixture);
        let set_capability = |state, expected_generation| {
            super::super::capability(
                &fixture.conn,
                &actor,
                &json!({
                    "name": "capture",
                    "state": state,
                    "expected_generation": expected_generation
                }),
            )
            .unwrap();
        };
        set_capability("enabled", 0);
        record_chunk(&fixture, &owner, 1, b"before");
        let baseline = capture_page(&fixture, None).unwrap();

        set_capability("disabled", 1);
        set_capability("enabled", 2);
        record_chunk(&fixture, &owner, 2, b"after");
        let error = capture_page(&fixture, Some(&baseline["cursor"])).unwrap_err();
        assert!(error.message().starts_with("stale_cursor:"), "{error}");
        let fresh = capture_page(&fixture, None).unwrap();
        assert_eq!(
            capture_bytes(&fixture, &fresh).last().map(Vec::as_slice),
            Some(b"after".as_slice())
        );
        let caught_up = capture_page(&fixture, Some(&fresh["cursor"])).unwrap();
        assert_eq!(caught_up["reset"], false);
        assert!(capture_bytes(&fixture, &caught_up).is_empty());
    }
}
