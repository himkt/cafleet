use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Actor, fail};
use crate::coding_agent::coding_agent;
use crate::digest::sha256_hex;
use crate::error::Result;

pub(crate) const SCHEMA: &str = "
CREATE TABLE agent_workflows (
    workflow_id INTEGER PRIMARY KEY AUTOINCREMENT,
    fleet_id INTEGER NOT NULL REFERENCES fleets(fleet_id),
    version INTEGER NOT NULL CHECK(version = 1),
    kind TEXT NOT NULL CHECK(kind IN ('create', 'execute')),
    path TEXT NOT NULL,
    revision INTEGER NOT NULL,
    phase TEXT NOT NULL,
    document_revision TEXT,
    review_base TEXT,
    correction_member_id INTEGER REFERENCES members(member_id),
    correction_reference TEXT,
    correction_kind TEXT,
    document_author_id INTEGER REFERENCES members(member_id),
    reviewer_id INTEGER REFERENCES members(member_id),
    reviewed_digest TEXT,
    verified_digest TEXT,
    approved_digest TEXT,
    approval_text TEXT,
    prior_phase TEXT,
    UNIQUE(fleet_id, kind, path)
);
CREATE TABLE agent_tasks (
    task_id INTEGER PRIMARY KEY AUTOINCREMENT,
    workflow_id INTEGER NOT NULL REFERENCES agent_workflows(workflow_id) ON DELETE CASCADE,
    revision INTEGER NOT NULL,
    member_id INTEGER REFERENCES members(member_id),
    role TEXT,
    state TEXT NOT NULL,
    title TEXT NOT NULL,
    document_revision TEXT NOT NULL,
    tdd_required INTEGER NOT NULL DEFAULT 0 CHECK(tdd_required IN (0, 1)),
    dependency_ids TEXT NOT NULL DEFAULT '[]',
    approved_test_commit TEXT
);
CREATE TABLE agent_task_revisions (
    task_id INTEGER NOT NULL REFERENCES agent_tasks(task_id) ON DELETE CASCADE,
    revision INTEGER NOT NULL,
    member_id INTEGER REFERENCES members(member_id),
    role TEXT,
    state TEXT NOT NULL,
    document_revision TEXT NOT NULL,
    dependency_ids TEXT NOT NULL,
    approved_test_commit TEXT,
    PRIMARY KEY(task_id, revision)
);
CREATE TABLE agent_workflow_events (
    workflow_id INTEGER NOT NULL REFERENCES agent_workflows(workflow_id) ON DELETE CASCADE,
    sequence INTEGER NOT NULL,
    actor_id INTEGER NOT NULL REFERENCES members(member_id),
    role TEXT NOT NULL,
    action TEXT NOT NULL,
    target_id INTEGER NOT NULL,
    expected_revision INTEGER NOT NULL,
    request_id TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    PRIMARY KEY(workflow_id, sequence)
);
CREATE TABLE agent_outbox (
    workflow_id INTEGER NOT NULL,
    sequence INTEGER NOT NULL,
    member_id INTEGER NOT NULL REFERENCES members(member_id),
    wake_sequence INTEGER NOT NULL,
    PRIMARY KEY(workflow_id, sequence),
    FOREIGN KEY(workflow_id, sequence) REFERENCES agent_workflow_events(workflow_id, sequence) ON DELETE CASCADE
);
CREATE TABLE agent_projections (
    workflow_id INTEGER PRIMARY KEY REFERENCES agent_workflows(workflow_id) ON DELETE CASCADE,
    old_digest TEXT,
    new_digest TEXT NOT NULL,
    new_bytes BLOB NOT NULL
);
CREATE TABLE agent_workflow_checkpoints (
    workflow_id INTEGER PRIMARY KEY REFERENCES agent_workflows(workflow_id) ON DELETE CASCADE,
    revision INTEGER NOT NULL,
    owner_generation INTEGER NOT NULL,
    capability_generation INTEGER NOT NULL,
    consumed_through INTEGER NOT NULL,
    state_json TEXT NOT NULL
);
CREATE TABLE agent_workflow_implementation (
    workflow_id INTEGER PRIMARY KEY REFERENCES agent_workflows(workflow_id) ON DELETE CASCADE,
    revision INTEGER NOT NULL,
    repository TEXT,
    verified_snapshot TEXT,
    verification_evidence_json TEXT,
    reviewed_snapshot TEXT,
    approved_snapshot TEXT
);
CREATE TABLE agent_workflow_reviews (
    workflow_id INTEGER NOT NULL REFERENCES agent_workflows(workflow_id) ON DELETE CASCADE,
    workflow_revision INTEGER NOT NULL,
    implementation_revision INTEGER NOT NULL,
    reviewer_id INTEGER NOT NULL REFERENCES members(member_id),
    coverage TEXT NOT NULL,
    outcome TEXT NOT NULL,
    record_json TEXT NOT NULL,
    PRIMARY KEY(workflow_id, workflow_revision)
);
CREATE TABLE agent_workflow_findings (
    workflow_id INTEGER NOT NULL REFERENCES agent_workflows(workflow_id) ON DELETE CASCADE,
    review_sequence INTEGER NOT NULL,
    finding_id TEXT NOT NULL,
    evidence_id TEXT NOT NULL,
    document_revision TEXT NOT NULL,
    implementation_revision INTEGER,
    review_snapshot TEXT,
    path TEXT,
    state TEXT NOT NULL CHECK(state IN ('open', 'routed', 'submitted', 'superseded')),
    PRIMARY KEY(workflow_id, review_sequence, finding_id),
    FOREIGN KEY(workflow_id, review_sequence) REFERENCES agent_workflow_events(workflow_id, sequence)
        ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED
);
";

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
struct Open {
    kind: String,
    entry_mode: String,
    path: PathBuf,
    document_condition: DocumentCondition,
    review_base: Option<String>,
    user_choice: Option<String>,
    tdd_tasks: Option<Vec<usize>>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum DocumentCondition {
    Absent(Absent),
    Present { digest: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Absent {
    Absent,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct View {
    workflow_id: i64,
    task_id: Option<i64>,
    after_sequence: Option<i64>,
    reuse: Option<ReuseRequest>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReuseRequest {
    member_id: i64,
    role: String,
    backend: String,
    revision: i64,
    remaining_context: u64,
    required_context: u64,
    independent_first_review: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transition {
    workflow_id: i64,
    action: String,
    target_id: i64,
    expected_workflow_revision: i64,
    expected_task_revision: Option<i64>,
    expected_document_revision: Option<String>,
    payload: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Assign {
    member_id: i64,
    role: String,
    approved_test_commit: Option<String>,
    assignment_evidence_id: Option<String>,
    #[serde(default)]
    dependency_task_ids: Vec<i64>,
}

#[derive(Serialize)]
struct Task {
    task_id: i64,
    revision: i64,
    member_id: Option<i64>,
    role: Option<String>,
    state: String,
    title: String,
    document_revision: String,
    tdd_required: bool,
    approved_test_commit: Option<String>,
    dependency_task_ids: Vec<i64>,
}

struct Workflow {
    path: PathBuf,
    revision: i64,
    kind: String,
    phase: String,
    document_revision: Option<String>,
    review_base: Option<String>,
    correction_member_id: Option<i64>,
    correction_reference: Option<String>,
    correction_kind: Option<String>,
    document_author_id: Option<i64>,
    reviewer_id: Option<i64>,
    reviewed_digest: Option<String>,
    verified_digest: Option<String>,
    approved_digest: Option<String>,
    prior_phase: Option<String>,
}

fn parse<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T> {
    serde_json::from_value(value.clone()).map_err(|error| fail("invalid_request", error))
}

fn io_error(error: std::io::Error) -> crate::error::CafleetError {
    fail("uncertain", error)
}

fn read_document(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {
            let mut file = OpenOptions::new()
                .read(true)
                .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
                .open(path)
                .map_err(io_error)?;
            if !file.metadata().map_err(io_error)?.is_file() {
                return Err(fail(
                    "invalid_request",
                    "document target must be a regular file",
                ));
            }
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut file, &mut bytes).map_err(io_error)?;
            Ok(Some(bytes))
        }
        Ok(_) => Err(fail(
            "invalid_request",
            "document target must be a regular file",
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(error)),
    }
}

fn document_text(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| fail("invalid_request", "document must be UTF-8"))
}

fn director(actor: &Actor) -> Result<()> {
    if actor.is_director() {
        Ok(())
    } else {
        Err(fail("forbidden", "operation requires the current Director"))
    }
}

fn open(conn: &Connection, actor: &Actor, request: Open) -> Result<Value> {
    director(actor)?;
    if conn.is_autocommit() {
        return Err(fail(
            "conflict",
            "workflow open requires the agent write transaction",
        ));
    }
    if !request.path.is_absolute() {
        return Err(fail("invalid_request", "document path must be absolute"));
    }
    let parent = request.path.parent().ok_or_else(|| {
        fail(
            "invalid_request",
            "document path requires a parent directory",
        )
    })?;
    let name = request
        .path
        .file_name()
        .ok_or_else(|| fail("invalid_request", "document path requires a file name"))?;
    let resolved = parent.canonicalize().map_err(io_error)?.join(name);
    let path = resolved
        .to_str()
        .ok_or_else(|| fail("invalid_request", "document path must be UTF-8"))?;
    let bytes = read_document(&resolved)?;
    let digest = bytes.as_deref().map(sha256_hex);
    let expected = match request.document_condition {
        DocumentCondition::Absent(Absent::Absent) => None,
        DocumentCondition::Present { digest } => Some(digest),
    };
    if digest != expected {
        return Err(fail(
            "conflict",
            "document bytes differ from the requested revision",
        ));
    }
    let text = bytes.as_deref().map(document_text).transpose()?;
    let has_user_marker = text.is_some_and(|document| {
        document
            .lines()
            .map(marker_text)
            .any(|line| line.starts_with("COMMENT(user-relay):"))
    });
    let phase = match (request.kind.as_str(), request.entry_mode.as_str(), text) {
        ("create", "fresh", None) => "clarification",
        ("create", "resume", Some(_)) if has_user_marker => "resume",
        ("create", "review_only", Some(_))
            if !has_user_marker && request.user_choice.as_deref() == Some("review_only") =>
        {
            "review"
        }
        ("create", "fresh", Some(_))
            if !has_user_marker && request.user_choice.as_deref() == Some("fresh") =>
        {
            "clarification"
        }
        ("execute", "execute", Some(document))
            if document
                .lines()
                .take_while(|line| !line.starts_with("## "))
                .any(|line| line.trim() == "**Status**: Approved")
                && request.review_base.as_deref().is_some_and(git_object_id) =>
        {
            "execute"
        }
        _ => {
            return Err(fail(
                "invalid_request",
                "document condition and entry mode do not authorize this workflow",
            ));
        }
    };
    let checkbox_count = text.map_or(0, |document| implementation_tasks(document).count());
    let tdd_tasks = request.tdd_tasks.as_deref().unwrap_or(&[]);
    let tdd_ordinals: BTreeSet<_> = tdd_tasks.iter().copied().collect();
    if (request.tdd_tasks.is_some() && phase != "execute")
        || tdd_ordinals.len() != tdd_tasks.len()
        || tdd_ordinals
            .iter()
            .any(|ordinal| !(1..=checkbox_count).contains(ordinal))
    {
        return Err(fail(
            "invalid_request",
            "TDD tasks must identify distinct one-based Execute checkbox ordinals",
        ));
    }
    let id = conn.query_row(
        "INSERT INTO agent_workflows(fleet_id, version, kind, path, revision, phase, document_revision, review_base)
         VALUES (?1, 1, ?2, ?3, 1, ?4, ?5, ?6)
         ON CONFLICT(fleet_id, kind, path) DO NOTHING RETURNING workflow_id",
        params![actor.fleet_id, request.kind, path, phase, digest, request.review_base],
        |row| row.get::<_, i64>(0),
    ).optional()?.ok_or_else(|| fail("conflict", "a workflow already binds this document"))?;
    if phase == "execute" {
        conn.execute(
            "INSERT INTO agent_workflow_implementation(workflow_id, revision) VALUES (?1, 1)",
            [id],
        )?;
        let (Some(document), Some(digest)) = (text, digest.as_deref()) else {
            return Err(fail(
                "integrity_error",
                "Execute workflow requires its approved document",
            ));
        };
        for (index, line) in implementation_tasks(document).enumerate() {
            let title = task_title(line);
            let state = if line.trim_start().starts_with("- [x] ") {
                "accepted"
            } else {
                "pending"
            };
            let task_id = conn.query_row(
                "INSERT INTO agent_tasks(workflow_id, revision, state, title, document_revision, tdd_required)
                 VALUES (?1, 1, ?2, ?3, ?4, ?5) RETURNING task_id",
                params![id, state, title, digest, tdd_ordinals.contains(&(index + 1))],
                |row| row.get(0),
            )?;
            record_task_revision(conn, task_id)?;
        }
    }
    Ok(json!({"workflow_id": id, "revision": 1}))
}

fn git_object_id(value: &str) -> bool {
    [40, 64].contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn implementation_tasks(document: &str) -> impl Iterator<Item = &str> {
    document
        .lines()
        .skip_while(|line| line.trim() != "## Implementation")
        .skip(1)
        .take_while(|line| !line.starts_with("## ") && !line.starts_with("# "))
        .filter(|line| is_task(line))
}

fn is_task(line: &str) -> bool {
    ["- [ ] ", "- [x] "]
        .iter()
        .any(|prefix| line.trim_start().starts_with(prefix))
}

fn task_title(line: &str) -> &str {
    let title = &line.trim_start()[6..];
    title
        .split_once("<!--")
        .map_or(title, |(title, _)| title)
        .trim_end()
}

fn load_workflow(conn: &Connection, fleet: i64, id: i64) -> Result<Workflow> {
    conn.query_row(
        "SELECT path, revision, kind, phase, document_revision, review_base, correction_member_id,
          correction_reference, correction_kind, document_author_id, reviewer_id, reviewed_digest,
          approved_digest, prior_phase, verified_digest
         FROM agent_workflows WHERE fleet_id = ?1 AND workflow_id = ?2",
        params![fleet, id],
        |row| {
            Ok(Workflow {
                path: PathBuf::from(row.get::<_, String>(0)?),
                revision: row.get(1)?,
                kind: row.get(2)?,
                phase: row.get(3)?,
                document_revision: row.get(4)?,
                review_base: row.get(5)?,
                correction_member_id: row.get(6)?,
                correction_reference: row.get(7)?,
                correction_kind: row.get(8)?,
                document_author_id: row.get(9)?,
                reviewer_id: row.get(10)?,
                reviewed_digest: row.get(11)?,
                approved_digest: row.get(12)?,
                prior_phase: row.get(13)?,
                verified_digest: row.get(14)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| fail("not_found", "workflow is unavailable in the current fleet"))
}

fn view(conn: &Connection, actor: &Actor, request: View) -> Result<Value> {
    let workflow = load_workflow(conn, actor.fleet_id, request.workflow_id)?;
    let mut statement = conn.prepare(
        "SELECT task_id, revision, member_id, role, state, title, document_revision, approved_test_commit, dependency_ids, tdd_required
         FROM agent_tasks WHERE workflow_id = ?1 AND (?2 IS NULL OR task_id = ?2)
         AND (?3 OR member_id = ?4) ORDER BY task_id",
    )?;
    let tasks = statement
        .query_map(
            params![
                request.workflow_id,
                request.task_id,
                actor.is_director(),
                actor.member_id
            ],
            |row| {
                Ok(Task {
                    task_id: row.get(0)?,
                    revision: row.get(1)?,
                    member_id: row.get(2)?,
                    role: row.get(3)?,
                    state: row.get(4)?,
                    title: row.get(5)?,
                    document_revision: row.get(6)?,
                    tdd_required: row.get(9)?,
                    approved_test_commit: row.get(7)?,
                    dependency_task_ids: serde_json::from_str(&row.get::<_, String>(8)?).map_err(
                        |error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                8,
                                rusqlite::types::Type::Text,
                                Box::new(error),
                            )
                        },
                    )?,
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !actor.is_director()
        && tasks.is_empty()
        && workflow.correction_member_id != Some(actor.member_id)
        && !managed_workflow_role(conn, actor, request.workflow_id, None)?
    {
        return Err(fail(
            "forbidden",
            "workflow has no assignment for the current member",
        ));
    }
    if request.task_id.is_some() && tasks.is_empty() {
        return Err(fail(
            "not_found",
            "the selected task is unavailable in this workflow view",
        ));
    }
    let checkpoint = if actor.is_director() {
        workflow_checkpoint(conn, actor, request.workflow_id, workflow.revision)?
    } else {
        None
    };
    let after = request.after_sequence.or_else(|| {
        actor.is_director().then(|| {
            checkpoint
                .as_ref()
                .and_then(|checkpoint| checkpoint["consumed_through"].as_i64())
                .unwrap_or(0)
        })
    });
    let events = after
        .map(|after| workflow_events(conn, actor, request.workflow_id, workflow.revision, after))
        .transpose()?;
    let reuse = request
        .reuse
        .as_ref()
        .map(|reuse| session_reuse(conn, actor, &request, &workflow, reuse))
        .transpose()?;
    let document = scoped_document(&workflow, &tasks)?;
    let implementation = (workflow.kind == "execute")
        .then(|| implementation(conn, request.workflow_id))
        .transpose()?;
    let blocker = workflow
        .prior_phase
        .as_deref()
        .map(|phase| workflow_blocker(conn, actor, request.workflow_id, phase))
        .transpose()?;
    let correction = correction_view(conn, actor, request.workflow_id, &workflow)?;
    Ok(json!({
        "revision": workflow.revision,
        "document_revision": workflow.document_revision,
        "document_path": workflow.path,
        "phase": workflow.phase,
        "review_base": workflow.review_base,
        "tasks": tasks,
        "document": document,
        "gates": {
            "independent_review": workflow.reviewed_digest.is_some() && workflow.reviewed_digest == workflow.document_revision,
            "verification": workflow.kind == "execute",
            "current_verification": workflow.verified_digest.is_some() && workflow.verified_digest == workflow.document_revision,
            "user_approval": workflow.approved_digest.is_some() && workflow.approved_digest == workflow.document_revision,
            "tdd_test_commit_required_after_tester": workflow.kind == "execute",
        },
        "next_action": match workflow.phase.as_str() {
            "blocked" => Some("resume"),
            "clarification" => Some("record-answers"),
            "draft" => Some("submit-draft"),
            "resume" => Some("route-rework"),
            "rework" => Some("submit-fix"),
            "review" if workflow.reviewed_digest.is_none() => Some("record-review"),
            "review" if workflow.approved_digest.is_none() => Some("record-user-approval"),
            "review" => Some("finalize-create"),
            "execute" if tasks.iter().any(|task| task.state == "pending") => Some("assign-task"),
            "execute" if tasks.iter().any(|task| task.state == "assigned") => Some("submit-task"),
            "execute" if tasks.iter().any(|task| task.state == "completed" && task.tdd_required && task.role.as_deref() == Some("tester")) => Some("assign-task"),
            "execute" if tasks.iter().any(|task| task.state == "completed") => Some("accept-task"),
            "execute" if workflow.verified_digest.is_none() => Some("record-verification"),
            "execute" if workflow.reviewed_digest.is_none() => Some("record-review"),
            "execute" if workflow.approved_digest.is_none() => Some("record-user-approval"),
            "execute" => Some("finalize-execute"),
            _ => None,
        },
        "blocker": blocker,
        "checkpoint": checkpoint,
        "events": events,
        "session_reuse": reuse,
        "implementation": implementation,
        "correction": correction,
    }))
}

fn correction_view(
    conn: &Connection,
    actor: &Actor,
    workflow_id: i64,
    workflow: &Workflow,
) -> Result<Option<Value>> {
    let Some(member) = workflow.correction_member_id else {
        return Ok(None);
    };
    let (Some(kind), Some(reference)) = (&workflow.correction_kind, &workflow.correction_reference)
    else {
        return Ok(None);
    };
    if !actor.is_director() && member != actor.member_id {
        return Ok(None);
    }
    let finding = if kind == "finding" {
        Some(
            conn.query_row(
                "SELECT review_sequence, evidence_id, path FROM agent_workflow_findings
             WHERE workflow_id = ?1 AND finding_id = ?2 AND state = 'routed'",
                params![workflow_id, reference],
                |row| {
                    Ok(json!({"review_sequence": row.get::<_, i64>(0)?,
                "evidence_id": row.get::<_, String>(1)?, "path": row.get::<_, Option<String>>(2)?}))
                },
            )
            .optional()?
            .ok_or_else(|| {
                fail(
                    "integrity_error",
                    "correction is missing its routed finding",
                )
            })?,
        )
    } else {
        None
    };
    Ok(Some(
        json!({"member_id": member, "kind": kind, "reference": reference, "finding": finding}),
    ))
}

fn workflow_blocker(conn: &Connection, actor: &Actor, id: i64, prior_phase: &str) -> Result<Value> {
    let (sequence, reporter, payload): (i64, i64, String) = conn
        .query_row(
            "SELECT sequence, actor_id, payload_json FROM agent_workflow_events
         WHERE workflow_id = ?1 AND action = 'block' ORDER BY sequence DESC LIMIT 1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| {
            fail(
                "integrity_error",
                "blocked workflow has no recorded blocker",
            )
        })?;
    let evidence = (actor.is_director() || actor.member_id == reporter)
        .then(|| {
            serde_json::from_str::<Value>(&payload).map_err(|error| fail("integrity_error", error))
        })
        .transpose()?;
    Ok(
        json!({"prior_phase": prior_phase, "action": "resume", "event_sequence": sequence,
        "reported_by": reporter, "details": evidence}),
    )
}

fn scoped_document(workflow: &Workflow, tasks: &[Task]) -> Result<Value> {
    let Some(expected) = workflow.document_revision.as_deref() else {
        return Ok(json!({"status": "absent"}));
    };
    let Some(bytes) = read_document(&workflow.path)? else {
        return Ok(json!({"status": "unavailable", "expected_digest": expected}));
    };
    if sha256_hex(&bytes) != expected {
        return Ok(json!({"status": "external_edit", "expected_digest": expected}));
    }
    let document = document_text(&bytes)?;
    let lines: Vec<_> = document.lines().collect();
    let markers: Vec<_> = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            let marker = marker_text(line);
            ["COMMENT(", "FIXME(", "DONE("]
                .iter()
                .any(|prefix| marker.starts_with(prefix))
                .then(|| json!({"line": index + 1, "text": marker}))
        })
        .collect();
    let section = |heading: &str| {
        let start = lines.iter().position(|line| *line == heading)?;
        let depth = heading_depth(heading)?;
        let end = lines
            .iter()
            .enumerate()
            .skip(start + 1)
            .find(|(_, line)| heading_depth(line).is_some_and(|next| next <= depth))
            .map_or(lines.len(), |(index, _)| index);
        Some(
            json!({"start_line": start + 1, "end_line": end, "text": lines[start..end].join("\n")}),
        )
    };
    let criteria = section("## Success Criteria");
    let shared = section("### Boundaries shared by all stages");
    let authority = section("### Authority and release-one interfaces");
    let steps = if tasks.is_empty() {
        None
    } else {
        task_steps(&lines, tasks)
    };
    let complete_scope =
        steps.is_some() && criteria.is_some() && shared.is_some() && authority.is_some();
    Ok(json!({
        "status": "current",
        "scope": if complete_scope { "assigned" } else { "full" },
        "source": {"path": workflow.path, "sha256": expected, "length": bytes.len()},
        "full_text": (!complete_scope && bytes.len() <= 32 * 1024).then_some(document),
        "success_criteria": criteria,
        "global_invariants": shared,
        "authority": authority,
        "steps": steps,
        "markers": markers,
    }))
}

fn heading_depth(line: &str) -> Option<usize> {
    let depth = line.bytes().take_while(|byte| *byte == b'#').count();
    (depth > 0 && line.as_bytes().get(depth) == Some(&b' ')).then_some(depth)
}

fn task_steps(lines: &[&str], tasks: &[Task]) -> Option<Vec<Value>> {
    let mut heading = None;
    let mut implementation = false;
    let mut matched = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if line.starts_with("## ") || line.starts_with("# ") {
            implementation = *line == "## Implementation";
            heading = None;
        }
        if !implementation {
            continue;
        }
        if line.starts_with("### ") {
            heading = Some((index, *line));
        }
        if is_task(line) {
            let marked = line
                .split_once("<!-- task-id: ")
                .and_then(|(_, suffix)| suffix.split_once(" -->"))
                .and_then(|(id, _)| id.parse::<i64>().ok());
            for task in tasks.iter().filter(|task| {
                marked.map_or_else(|| task.title == task_title(line), |id| task.task_id == id)
            }) {
                let (start, heading) = heading?;
                let end = lines
                    .iter()
                    .enumerate()
                    .skip(start + 1)
                    .find(|(_, line)| heading_depth(line).is_some_and(|depth| depth <= 3))
                    .map_or(lines.len(), |(index, _)| index);
                matched.push(
                    json!({"task_id": task.task_id, "heading": heading, "line": index + 1,
                    "step": {"start_line": start + 1, "end_line": end},
                    "requirement": line, "dependency_task_ids": task.dependency_task_ids}),
                );
            }
        }
    }
    let unique = matched
        .iter()
        .filter_map(|step| step["line"].as_u64())
        .collect::<BTreeSet<_>>();
    (unique.len() == tasks.len()
        && tasks.iter().all(|task| {
            matched
                .iter()
                .filter(|step| step["task_id"] == task.task_id)
                .count()
                == 1
        }))
    .then_some(matched)
}

fn workflow_checkpoint(
    conn: &Connection,
    actor: &Actor,
    id: i64,
    revision: i64,
) -> Result<Option<Value>> {
    let record = conn
        .query_row(
            "SELECT revision, owner_generation, capability_generation, consumed_through, state_json
         FROM agent_workflow_checkpoints WHERE workflow_id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((saved_revision, generation, capabilities, consumed, state)) = record else {
        return Ok(None);
    };
    let capability_generation = workflow_capability_generation(conn, actor.fleet_id)?;
    if generation != actor.generation
        || capabilities != capability_generation
        || saved_revision > revision
    {
        return Ok(Some(json!({"status": "stale"})));
    }
    let state: Value =
        serde_json::from_str(&state).map_err(|error| fail("integrity_error", error))?;
    Ok(Some(
        json!({"status": "current", "revision": saved_revision, "consumed_through": consumed,
        "state": state}),
    ))
}

fn workflow_capability_generation(conn: &Connection, fleet: i64) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(SUM(generation), 0) FROM agent_capabilities WHERE fleet_id = ?1",
        [fleet],
        |row| row.get(0),
    )?)
}

fn workflow_events(
    conn: &Connection,
    actor: &Actor,
    id: i64,
    revision: i64,
    after: i64,
) -> Result<Value> {
    if !(0..=revision).contains(&after) {
        return Err(fail(
            "invalid_request",
            "event sequence must be within the workflow history",
        ));
    }
    let mut statement = conn.prepare(
        "SELECT e.sequence, e.actor_id, e.role, e.action, e.target_id FROM agent_workflow_events e
         LEFT JOIN agent_outbox o ON o.workflow_id = e.workflow_id AND o.sequence = e.sequence
         WHERE e.workflow_id = ?1 AND e.sequence > ?2 AND (?3 OR e.actor_id = ?4 OR o.member_id = ?4)
         ORDER BY e.sequence LIMIT 33",
    )?;
    let mut events = statement.query_map(params![id, after, actor.is_director(), actor.member_id], |row| {
        Ok(json!({"sequence": row.get::<_, i64>(0)?, "actor_id": row.get::<_, i64>(1)?,
            "role": row.get::<_, String>(2)?, "action": row.get::<_, String>(3)?, "target_id": row.get::<_, i64>(4)?}))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    let next = if events.len() > 32 {
        events.truncate(32);
        events.last().and_then(|event| event["sequence"].as_i64())
    } else {
        None
    };
    Ok(json!({"records": events, "after_sequence": next}))
}

fn session_reuse(
    conn: &Connection,
    actor: &Actor,
    view: &View,
    workflow: &Workflow,
    request: &ReuseRequest,
) -> Result<Value> {
    if request.member_id != actor.member_id && !actor.is_director() {
        return Err(fail(
            "forbidden",
            "member may inspect only their current session",
        ));
    }
    if request.revision != workflow.revision
        || request.independent_first_review
        || request.required_context == 0
        || request.remaining_context < request.required_context
    {
        return Ok(json!({"eligible": false, "reason": "revision_independence_or_context"}));
    }
    if request.role == "reviewer" {
        let reviewed: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_workflow_events e
             WHERE e.workflow_id = ?1 AND e.actor_id = ?2 AND e.action = 'record-review'
               AND json_extract(e.payload_json, '$.coverage') = 'full')",
            params![view.workflow_id, request.member_id],
            |row| row.get(0),
        )?;
        if !reviewed {
            return Ok(json!({"eligible": false, "reason": "independent_first_review"}));
        }
    }
    let (Some(backend), Ok(prefix_digest)) = (
        coding_agent(&request.backend),
        super::plan::reuse_prefix_digest(&workflow.kind, &request.role),
    ) else {
        return Ok(json!({"eligible": false, "reason": "session_binding"}));
    };
    let matching = super::plan::reusable_member(
        conn,
        actor,
        super::plan::ReuseBinding {
            workflow_id: view.workflow_id,
            workflow_revision: workflow.revision,
            task_id: view.task_id,
            task_revision: None,
            member_id: Some(request.member_id),
            run_id: actor.run_id,
            role: &request.role,
            backend,
            prefix_digest: &prefix_digest,
        },
    )?
    .is_some();
    Ok(json!({"eligible": matching, "reason": (!matching).then_some("session_binding")}))
}

fn record_task_revision(conn: &Connection, task_id: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO agent_task_revisions(task_id, revision, member_id, role, state, document_revision, approved_test_commit, dependency_ids)
         SELECT task_id, revision, member_id, role, state, document_revision, approved_test_commit, dependency_ids
         FROM agent_tasks WHERE task_id = ?1",
        [task_id],
    )?;
    Ok(())
}

fn verify_assignee(conn: &Connection, actor: &Actor, member_id: i64) -> Result<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM members WHERE member_id = ?1 AND fleet_id = ?2 AND status = 'active')",
        params![member_id, actor.fleet_id],
        |row| row.get(0),
    )?;
    if exists && member_id != actor.director_id {
        Ok(())
    } else {
        Err(fail(
            "forbidden",
            "assignee must be a member of the current fleet",
        ))
    }
}

fn assign_task(
    conn: &Connection,
    actor: &Actor,
    workflow: &Workflow,
    request: &Transition,
) -> Result<i64> {
    director(actor)?;
    bound_document(workflow)?;
    let assignment: Assign = parse(&request.payload)?;
    verify_assignee(conn, actor, assignment.member_id)?;
    let (has_managed_run, matches): (bool, bool) = conn.query_row(
        "SELECT COUNT(*) > 0, COALESCE(MAX(p.workflow_id = ?3 AND
            json_extract(p.audit, '$.role') = ?4 AND (p.task_id IS NULL OR p.task_id = ?5)), 0)
         FROM agent_spawn_admissions a JOIN agent_spawn_plans p USING(plan_id)
           JOIN member_runs r ON r.run_id = a.run_id
         WHERE p.fleet_id = ?1 AND a.member_id = ?2 AND r.status IN ('starting', 'prepared', 'running', 'degraded')",
        params![actor.fleet_id, assignment.member_id, request.workflow_id, assignment.role, request.target_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if has_managed_run && !matches {
        return Err(fail(
            "forbidden",
            "assignment differs from the admitted workflow, role, or task",
        ));
    }
    if !matches!(
        assignment.role.as_str(),
        "tester" | "programmer" | "verifier" | "reviewer"
    ) || assignment
        .approved_test_commit
        .as_deref()
        .is_some_and(|commit| !git_object_id(commit))
    {
        return Err(fail(
            "invalid_request",
            "assignment role or approved test commit is invalid",
        ));
    }
    for dependency in &assignment.dependency_task_ids {
        let accepted: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_tasks WHERE workflow_id = ?1 AND task_id = ?2
              AND task_id <> ?3 AND state = 'accepted')",
            params![request.workflow_id, dependency, request.target_id],
            |row| row.get(0),
        )?;
        if !accepted {
            return Err(fail(
                "conflict",
                "assignment requires accepted dependencies in this workflow",
            ));
        }
    }
    let revision = conn
        .query_row(
            "UPDATE agent_tasks SET revision = revision + 1, member_id = ?1, role = ?2,
          state = 'assigned', approved_test_commit = CASE
              WHEN tdd_required AND role = 'programmer' THEN approved_test_commit ELSE ?3 END,
          dependency_ids = ?7,
          document_revision = (SELECT document_revision FROM agent_workflows WHERE workflow_id = ?4)
         WHERE workflow_id = ?4 AND task_id = ?5 AND revision = ?6
         AND (state IN ('pending', 'assigned', 'needs_review')
             OR (state = 'completed' AND role = 'tester' AND ?2 = 'programmer' AND ?3 IS NOT NULL))
         AND (?2 <> 'programmer' OR role IS NOT 'tester' OR (state = 'completed' AND ?3 IS NOT NULL))
         AND (NOT tdd_required
             OR (?2 = 'tester' AND (role IS NULL OR role = 'tester') AND ?3 IS NULL)
             OR (?2 = 'programmer' AND (
                 (role = 'tester' AND state = 'completed' AND ?3 IS NOT NULL)
                 OR (role = 'programmer' AND approved_test_commit IS NOT NULL
                     AND (?3 IS NULL OR ?3 = approved_test_commit)))))
         RETURNING revision",
            params![
                assignment.member_id,
                assignment.role,
                assignment.approved_test_commit,
                request.workflow_id,
                request.target_id,
                request.expected_task_revision,
                json!(assignment.dependency_task_ids).to_string(),
            ],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .ok_or_else(|| fail("conflict", "task revision or assignment state has changed"))?;
    record_task_revision(conn, request.target_id)?;
    if let Some(evidence_id) = assignment.assignment_evidence_id {
        super::evidence::grant_assignment(conn, actor, &evidence_id, request.target_id, revision)?;
    }
    Ok(assignment.member_id)
}

pub(crate) fn prepare_projection(
    conn: &Connection,
    workflow_id: i64,
    old_digest: &str,
    new_bytes: &[u8],
) -> Result<()> {
    prepare_publication(conn, workflow_id, Some(old_digest), new_bytes)
}

fn prepare_publication(
    conn: &Connection,
    workflow_id: i64,
    old_digest: Option<&str>,
    new_bytes: &[u8],
) -> Result<()> {
    let inserted = conn.execute(
        "INSERT INTO agent_projections(workflow_id, old_digest, new_digest, new_bytes)
         SELECT workflow_id, ?2, ?3, ?4 FROM agent_workflows
         WHERE workflow_id = ?1 AND document_revision IS ?2
         ON CONFLICT(workflow_id) DO NOTHING",
        params![workflow_id, old_digest, sha256_hex(new_bytes), new_bytes],
    )?;
    if inserted == 0 {
        return Err(fail(
            "conflict",
            "a pending projection or changed document requires reconciliation",
        ));
    }
    Ok(())
}

pub(crate) fn recover_projection(conn: &Connection, workflow_id: i64) -> Result<()> {
    if !conn.is_autocommit() {
        return Err(fail(
            "conflict",
            "document publication requires a committed preparation",
        ));
    }
    let path = conn
        .query_row(
            "SELECT w.path FROM agent_workflows w JOIN agent_projections p USING(workflow_id)
             WHERE w.workflow_id = ?1",
            [workflow_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let Some(path) = path else { return Ok(()) };
    let path = Path::new(&path);
    let parent = path
        .parent()
        .ok_or_else(|| fail("integrity_error", "document has no parent"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| fail("integrity_error", "document has no valid file name"))?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(parent.join(format!(".{name}.cafleet.lock")))
        .map_err(io_error)?;
    lock.try_lock().map_err(|error| fail("busy", error))?;
    let pending = conn.query_row(
        "SELECT old_digest, new_digest, new_bytes FROM agent_projections WHERE workflow_id = ?1",
        [workflow_id],
        |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?, row.get::<_, Vec<u8>>(2)?)),
    ).optional()?;
    let Some((old, new, bytes)) = pending else {
        return Ok(());
    };
    if sha256_hex(&bytes) != new {
        return Err(fail(
            "integrity_error",
            "prepared projection digest differs from its bytes",
        ));
    }
    let current = read_document(path)?.map(|bytes| sha256_hex(&bytes));
    if current.as_deref() != Some(new.as_str()) {
        if current != old {
            return Err(fail(
                "conflict",
                "external document edit requires reconciliation",
            ));
        }
        let mut staged = tempfile::NamedTempFile::new_in(parent).map_err(io_error)?;
        staged.write_all(&bytes).map_err(io_error)?;
        if old.is_some() {
            let metadata = fs::metadata(path).map_err(io_error)?;
            staged
                .as_file()
                .set_permissions(fs::Permissions::from_mode(metadata.permissions().mode()))
                .map_err(io_error)?;
        }
        staged.as_file().sync_all().map_err(io_error)?;
        if read_document(path)?.as_deref().map(sha256_hex) != old {
            return Err(fail(
                "conflict",
                "document changed before atomic replacement",
            ));
        }
        if old.is_some() {
            staged
                .persist(path)
                .map_err(|error| io_error(error.error))?;
        } else {
            staged.persist_noclobber(path).map_err(|error| {
                if error.error.kind() == std::io::ErrorKind::AlreadyExists {
                    fail("conflict", "document appeared before atomic publication")
                } else {
                    io_error(error.error)
                }
            })?;
        }
        fs::File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(io_error)?;
    }
    let tx = conn.unchecked_transaction()?;
    let confirmed = tx.execute(
        "UPDATE agent_workflows SET document_revision = ?1 WHERE workflow_id = ?2 AND document_revision IS ?3",
        params![new, workflow_id, old],
    )?;
    if confirmed != 1 {
        return Err(fail(
            "conflict",
            "workflow revision changed before publication confirmation",
        ));
    }
    tx.execute(
        "DELETE FROM agent_projections WHERE workflow_id = ?1",
        [workflow_id],
    )?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn recover_pending(conn: &Connection) -> Result<()> {
    let workflows = conn
        .prepare("SELECT workflow_id FROM agent_projections ORDER BY workflow_id")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    let mut recovery = Ok(());
    for workflow_id in workflows {
        recovery = crate::error::CafleetError::merge_cleanup(
            recovery,
            recover_projection(conn, workflow_id),
        );
    }
    recovery
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Correction {
    member_id: i64,
    role: String,
    marker: Option<String>,
    user_request: Option<String>,
    finding_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fix {
    marker: Option<String>,
    user_request: Option<String>,
    finding_id: Option<String>,
    document_digest: Option<String>,
    evidence_ids: Option<Vec<String>>,
    implementation: Option<SnapshotBinding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    coverage: String,
    outcome: String,
    evidence_id: Option<String>,
    implementation: Option<SnapshotBinding>,
    paths: Option<BTreeSet<String>>,
    requirements: Option<BTreeSet<String>>,
    dependencies: Option<BTreeMap<String, BTreeSet<String>>>,
    open_finding_paths: Option<BTreeSet<String>>,
    findings: Option<Vec<ReviewFinding>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewFinding {
    finding_id: String,
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckboxMapping {
    document_digest: String,
    mappings: Vec<CheckboxIdentity>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckboxIdentity {
    ordinal: usize,
    task_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    authorization: String,
    implementation_snapshot_id: Option<String>,
    implementation_revision: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvidencePayload {
    evidence_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Verification {
    evidence_ids: Vec<String>,
    outcome: String,
    implementation: SnapshotBinding,
    check_evidence_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotBinding {
    repository: PathBuf,
    snapshot_id: String,
    implementation_revision: i64,
}

#[derive(Serialize)]
struct Implementation {
    revision: i64,
    repository: Option<String>,
    verified_snapshot: Option<String>,
    reviewed_snapshot: Option<String>,
    approved_snapshot: Option<String>,
}

fn implementation(conn: &Connection, workflow_id: i64) -> Result<Implementation> {
    conn.query_row(
        "SELECT revision, repository, verified_snapshot, reviewed_snapshot, approved_snapshot
         FROM agent_workflow_implementation WHERE workflow_id = ?1",
        [workflow_id],
        |row| {
            Ok(Implementation {
                revision: row.get(0)?,
                repository: row.get(1)?,
                verified_snapshot: row.get(2)?,
                reviewed_snapshot: row.get(3)?,
                approved_snapshot: row.get(4)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| {
        fail(
            "integrity_error",
            "Execute workflow has no implementation revision",
        )
    })
}

fn verify_snapshot(
    conn: &Connection,
    actor: &Actor,
    workflow: &Workflow,
    workflow_id: i64,
    binding: &SnapshotBinding,
) -> Result<BTreeSet<String>> {
    let current = implementation(conn, workflow_id)?;
    let repository = binding.repository.canonicalize().map_err(io_error)?;
    if repository != binding.repository
        || !workflow.path.starts_with(&repository)
        || current.revision != binding.implementation_revision
        || current
            .repository
            .as_deref()
            .is_some_and(|path| Some(path) != repository.to_str())
    {
        return Err(fail(
            "conflict",
            "snapshot repository or implementation revision differs from the bound workflow",
        ));
    }
    let base = workflow
        .review_base
        .as_deref()
        .ok_or_else(|| fail("integrity_error", "Execute workflow has no review base"))?;
    let result = super::context::handle(
        conn,
        actor,
        "repo-query",
        &json!({
            "kind": "snapshot", "repository": repository, "base": base,
        }),
        "workflow-snapshot",
    )?;
    if result["snapshot_id"] != binding.snapshot_id
        || result["base"] != base
        || !result["selection"].is_null()
    {
        return Err(fail(
            "conflict",
            "current repository snapshot differs from the submitted implementation",
        ));
    }
    let parsed = if let Some(pointer) = result["changed_paths_evidence_id"].as_str() {
        serde_json::from_slice(&super::evidence::read(conn, actor, pointer)?)
    } else {
        serde_json::from_value(result["changed_paths"].clone())
    };
    parsed.map_err(|error| fail("integrity_error", error))
}

fn check_bound_snapshot(
    conn: &Connection,
    actor: &Actor,
    workflow: &Workflow,
    id: i64,
    current: &Implementation,
    snapshot: &str,
) -> Result<BTreeSet<String>> {
    let repository = current.repository.as_deref().ok_or_else(|| {
        fail(
            "integrity_error",
            "implementation has no repository binding",
        )
    })?;
    verify_snapshot(
        conn,
        actor,
        workflow,
        id,
        &SnapshotBinding {
            repository: PathBuf::from(repository),
            snapshot_id: snapshot.to_owned(),
            implementation_revision: current.revision,
        },
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    consumed_through: i64,
    pending_decision_ids: Vec<String>,
    ownership: Vec<i64>,
    unresolved_receipt_ids: Vec<String>,
    next_action: Option<String>,
    advisory_note: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelAssignment {
    member_id: i64,
    failure: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Clarification {
    member_id: i64,
    question_evidence_id: String,
    answer_evidence_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    document_evidence_id: String,
    document_digest: String,
}

struct Outcome {
    role: String,
    recipient: Option<i64>,
    resume_task_receipt: Option<String>,
}

impl Outcome {
    fn new(role: &str, recipient: Option<i64>) -> Self {
        Self {
            role: role.to_string(),
            recipient,
            resume_task_receipt: None,
        }
    }
}

fn bound_document(workflow: &Workflow) -> Result<Vec<u8>> {
    let document = read_document(&workflow.path)?
        .ok_or_else(|| fail("conflict", "the bound document is missing"))?;
    if workflow.document_revision.as_deref() != Some(sha256_hex(&document).as_str()) {
        return Err(fail(
            "conflict",
            "document changed after the bound revision",
        ));
    }
    Ok(document)
}

fn correction_reference<'a>(
    marker: Option<&'a str>,
    user_request: Option<&'a str>,
    finding_id: Option<&'a str>,
) -> Result<(&'static str, &'a str)> {
    match (marker, user_request, finding_id) {
        (Some(marker), None, None) if !marker.trim().is_empty() => Ok(("marker", marker)),
        (None, Some(request), None) if !request.trim().is_empty() => Ok(("user_request", request)),
        (None, None, Some(id)) if !id.trim().is_empty() => Ok(("finding", id)),
        _ => Err(fail(
            "invalid_request",
            "one exact correction reference is required",
        )),
    }
}

fn marker_text(line: &str) -> &str {
    let line = line.trim();
    line.strip_prefix("<!--")
        .and_then(|text| text.strip_suffix("-->"))
        .map(str::trim)
        .unwrap_or(line)
}

fn managed_workflow_role(
    conn: &Connection,
    actor: &Actor,
    workflow_id: i64,
    role: Option<&str>,
) -> Result<bool> {
    let Some(run_id) = actor.run_id else {
        return Ok(false);
    };
    Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_spawn_admissions a JOIN agent_spawn_plans p USING(plan_id)
             WHERE a.member_id = ?1 AND a.run_id = ?2 AND p.workflow_id = ?3 AND p.fleet_id = ?4
                 AND (?5 IS NULL OR json_extract(p.audit, '$.role') = ?5))",
            params![actor.member_id, run_id, workflow_id, actor.fleet_id, role],
            |row| row.get(0),
    )?)
}

fn assigned_role(conn: &Connection, actor: &Actor, workflow_id: i64, role: &str) -> Result<()> {
    let assigned = managed_workflow_role(conn, actor, workflow_id, Some(role))?;
    #[cfg(test)]
    let assigned = if actor.run_id.is_none() {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM members m WHERE m.member_id = ?1 AND m.fleet_id = ?2 AND m.name = ?3
                AND NOT EXISTS(SELECT 1 FROM member_runs r WHERE r.member_id = m.member_id))",
            params![actor.member_id, actor.fleet_id, role],
            |row| row.get(0),
        )?
    } else {
        assigned
    };
    if actor.is_director() || !assigned {
        return Err(fail(
            "forbidden",
            "operation requires the assigned workflow role",
        ));
    }
    Ok(())
}

fn member_has_managed_run(conn: &Connection, fleet: i64, member: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM member_runs r JOIN agent_spawn_admissions a USING(run_id)
         WHERE r.fleet_id = ?1 AND r.member_id = ?2 AND r.status IN ('starting','prepared','running','degraded'))",
        params![fleet, member],
        |row| row.get(0),
    )?)
}

fn member_has_workflow_role(
    conn: &Connection,
    fleet: i64,
    member: i64,
    workflow_id: i64,
    role: &str,
) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM member_runs r JOIN agent_spawn_admissions a USING(run_id)
           JOIN agent_spawn_plans p USING(plan_id)
         WHERE r.fleet_id = ?1 AND r.member_id = ?2 AND p.workflow_id = ?3
           AND json_extract(p.audit, '$.role') = ?4 AND r.status IN ('starting','prepared','running','degraded'))",
        params![fleet, member, workflow_id, role],
        |row| row.get(0),
    )?)
}

pub(crate) fn correction_grants_finding(
    conn: &Connection,
    actor: &Actor,
    evidence_id: &str,
) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_workflow_findings f JOIN agent_workflows w USING(workflow_id)
           JOIN members m ON m.member_id = w.correction_member_id AND m.fleet_id = w.fleet_id
         WHERE f.evidence_id = ?1 AND w.fleet_id = ?2 AND m.member_id = ?3 AND m.status = 'active'
           AND f.state = 'routed' AND w.phase IN ('rework', 'blocked') AND w.correction_kind = 'finding'
           AND w.correction_reference = f.finding_id AND w.document_revision = f.document_revision
           AND f.review_sequence = (SELECT MAX(e.sequence) FROM agent_workflow_events e
             WHERE e.workflow_id = w.workflow_id AND e.action = 'record-review')
           AND f.implementation_revision IS (SELECT i.revision FROM agent_workflow_implementation i
             WHERE i.workflow_id = w.workflow_id)
           AND (?4 IS NULL OR EXISTS(SELECT 1 FROM agent_spawn_admissions a JOIN agent_spawn_plans p USING(plan_id)
             WHERE a.run_id = ?4 AND a.member_id = m.member_id AND p.workflow_id = w.workflow_id
               AND json_extract(p.audit, '$.role') = CASE w.kind WHEN 'create' THEN 'drafter' ELSE 'programmer' END)))",
        params![evidence_id, actor.fleet_id, actor.member_id, actor.run_id],
        |row| row.get(0),
    )?)
}

fn route_finding(
    conn: &Connection,
    actor: &Actor,
    workflow: &Workflow,
    request: &Transition,
    finding_id: &str,
) -> Result<()> {
    let (evidence_id, snapshot): (String, Option<String>) = conn.query_row(
        "UPDATE agent_workflow_findings SET state = 'routed'
         WHERE workflow_id = ?1 AND finding_id = ?2 AND document_revision = ?3 AND state = 'open'
           AND review_sequence = (SELECT MAX(sequence) FROM agent_workflow_events
             WHERE workflow_id = ?1 AND action = 'record-review')
           AND implementation_revision IS (SELECT revision FROM agent_workflow_implementation WHERE workflow_id = ?1)
         RETURNING evidence_id, review_snapshot",
        params![request.workflow_id, finding_id, workflow.document_revision],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?.ok_or_else(|| fail("conflict", "finding is not open on the current reviewed revision"))?;
    super::evidence::read(conn, actor, &evidence_id)?;
    if workflow.kind == "execute" {
        let snapshot = snapshot.as_deref().ok_or_else(|| {
            fail(
                "integrity_error",
                "Execute finding lacks its reviewed snapshot",
            )
        })?;
        let implementation = implementation(conn, request.workflow_id)?;
        check_bound_snapshot(
            conn,
            actor,
            workflow,
            request.workflow_id,
            &implementation,
            snapshot,
        )?;
    }
    Ok(())
}

fn submit_finding(conn: &Connection, workflow_id: i64, finding_id: &str) -> Result<()> {
    let changed = conn.execute(
        "UPDATE agent_workflow_findings SET state = 'submitted'
         WHERE workflow_id = ?1 AND finding_id = ?2 AND state = 'routed'
           AND review_sequence = (SELECT MAX(sequence) FROM agent_workflow_events
             WHERE workflow_id = ?1 AND action = 'record-review')",
        params![workflow_id, finding_id],
    )?;
    if changed != 1 {
        return Err(fail(
            "conflict",
            "finding is not assigned on the current review",
        ));
    }
    Ok(())
}

fn route_rework(
    conn: &Connection,
    actor: &Actor,
    workflow: &Workflow,
    request: &Transition,
) -> Result<Outcome> {
    director(actor)?;
    let correction: Correction = parse(&request.payload)?;
    let create = workflow.kind == "create";
    let required_role = if create { "drafter" } else { "programmer" };
    if correction.role != required_role
        || request.target_id != request.workflow_id
        || request.expected_document_revision != workflow.document_revision
    {
        return Err(fail(
            "invalid_request",
            "correction requires its current workflow target, document revision and role",
        ));
    }
    verify_assignee(conn, actor, correction.member_id)?;
    if member_has_managed_run(conn, actor.fleet_id, correction.member_id)?
        && !member_has_workflow_role(
            conn,
            actor.fleet_id,
            correction.member_id,
            request.workflow_id,
            required_role,
        )?
    {
        return Err(fail(
            "forbidden",
            "correction assignee has a different admitted workflow or role",
        ));
    }
    let (kind, reference) = correction_reference(
        correction.marker.as_deref(),
        correction.user_request.as_deref(),
        correction.finding_id.as_deref(),
    )?;
    let document = bound_document(workflow)?;
    let matching_resume = create
        && kind == "marker"
        && workflow.phase == "resume"
        && reference.starts_with("COMMENT(user-relay):")
        && document_text(&document)?
            .lines()
            .map(marker_text)
            .any(|line| line == reference);
    let reviewed_request = create
        && kind == "user_request"
        && workflow.phase == "review"
        && workflow.reviewed_digest.is_some()
        && workflow.reviewed_digest == workflow.document_revision;
    let finding = kind == "finding" && workflow.phase == if create { "review" } else { "execute" };
    if !matching_resume && !reviewed_request && !finding {
        return Err(fail(
            "conflict",
            "correction does not match the currently bound document or review",
        ));
    }
    if finding {
        route_finding(conn, actor, workflow, request, reference)?;
    }
    conn.execute(
        "UPDATE agent_workflows SET phase = 'rework', correction_member_id = ?1, correction_kind = ?2,
          correction_reference = ?3, reviewed_digest = NULL, verified_digest = NULL,
          approved_digest = NULL, approval_text = NULL
         WHERE workflow_id = ?4",
        params![correction.member_id, kind, reference, request.workflow_id],
    )?;
    if !create {
        conn.execute(
            "UPDATE agent_workflow_implementation SET verified_snapshot = NULL, verification_evidence_json = NULL,
              reviewed_snapshot = NULL, approved_snapshot = NULL WHERE workflow_id = ?1",
            [request.workflow_id],
        )?;
    }
    Ok(Outcome::new("director", Some(correction.member_id)))
}

fn submit_fix(
    conn: &Connection,
    actor: &Actor,
    workflow: &Workflow,
    request: &Transition,
) -> Result<Outcome> {
    if workflow.phase != "rework" || workflow.correction_member_id != Some(actor.member_id) {
        return Err(fail(
            "forbidden",
            "the current member does not own the correction",
        ));
    }
    if request.target_id != request.workflow_id
        || request.expected_document_revision != workflow.document_revision
    {
        return Err(fail(
            "conflict",
            "fix requires the bound workflow target and document revision",
        ));
    }
    let fix: Fix = parse(&request.payload)?;
    let (kind, reference) = correction_reference(
        fix.marker.as_deref(),
        fix.user_request.as_deref(),
        fix.finding_id.as_deref(),
    )?;
    if workflow.correction_kind.as_deref() != Some(kind)
        || workflow.correction_reference.as_deref() != Some(reference)
    {
        return Err(fail(
            "conflict",
            "submission does not match the correction assignment",
        ));
    }
    if workflow.kind == "execute" {
        return submit_implementation_fix(conn, actor, workflow, request, &fix, reference);
    }
    let digest = fix
        .document_digest
        .as_deref()
        .filter(|_| fix.implementation.is_none() && fix.evidence_ids.is_none())
        .ok_or_else(|| fail("invalid_request", "Create fix requires a document digest"))?;
    let bytes = read_document(&workflow.path)?
        .ok_or_else(|| fail("conflict", "corrected document is missing"))?;
    let document = document_text(&bytes)?;
    if sha256_hex(&bytes) != digest
        || Some(digest) == workflow.document_revision.as_deref()
        || (kind == "marker"
            && document
                .lines()
                .map(marker_text)
                .any(|line| line == reference))
    {
        return Err(fail(
            "conflict",
            "observed document must contain the new revision with the routed marker resolved",
        ));
    }
    if kind == "finding" {
        submit_finding(conn, request.workflow_id, reference)?;
    }
    conn.execute(
        "UPDATE agent_workflows SET phase = 'review', document_revision = ?1, document_author_id = ?2,
          correction_kind = NULL, correction_reference = NULL, reviewed_digest = NULL,
          approved_digest = NULL, approval_text = NULL WHERE workflow_id = ?3",
        params![digest, actor.member_id, request.workflow_id],
    )?;
    Ok(Outcome::new("drafter", Some(actor.director_id)))
}

fn submit_implementation_fix(
    conn: &Connection,
    actor: &Actor,
    workflow: &Workflow,
    request: &Transition,
    fix: &Fix,
    finding_id: &str,
) -> Result<Outcome> {
    let binding = fix
        .implementation
        .as_ref()
        .filter(|_| fix.document_digest.is_none() && fix.finding_id.is_some())
        .ok_or_else(|| {
            fail(
                "invalid_request",
                "Execute fix requires its finding and implementation snapshot",
            )
        })?;
    let evidence_ids = fix.evidence_ids.as_deref().ok_or_else(|| {
        fail(
            "invalid_request",
            "Execute fix requires exact evidence originals",
        )
    })?;
    bound_document(workflow)?;
    let prior_snapshot: String = conn
        .query_row(
            "SELECT review_snapshot FROM agent_workflow_findings WHERE workflow_id = ?1
          AND finding_id = ?2 AND state = 'routed' AND implementation_revision = ?3",
            params![
                request.workflow_id,
                finding_id,
                binding.implementation_revision
            ],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| {
            fail(
                "conflict",
                "correction does not match the routed implementation revision",
            )
        })?;
    if prior_snapshot == binding.snapshot_id {
        return Err(fail(
            "conflict",
            "correction must produce a new implementation snapshot",
        ));
    }
    check_evidence(conn, actor, evidence_ids)?;
    verify_snapshot(conn, actor, workflow, request.workflow_id, binding)?;
    submit_finding(conn, request.workflow_id, finding_id)?;
    conn.execute(
        "UPDATE agent_workflows SET phase = 'execute', correction_kind = NULL,
          correction_reference = NULL WHERE workflow_id = ?1",
        [request.workflow_id],
    )?;
    invalidate_workflow_approval(conn, request.workflow_id)?;
    Ok(Outcome::new("programmer", Some(actor.director_id)))
}

fn record_review(
    conn: &Connection,
    actor: &Actor,
    workflow: &Workflow,
    request: &Transition,
) -> Result<Outcome> {
    assigned_role(conn, actor, request.workflow_id, "reviewer")?;
    if workflow.document_author_id == Some(actor.member_id)
        || workflow.correction_member_id == Some(actor.member_id)
    {
        return Err(fail(
            "forbidden",
            "review must be independent of the document author",
        ));
    }
    if workflow.kind == "execute" {
        let contributed: bool = conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM agent_task_revisions r JOIN agent_tasks t USING(task_id)
                WHERE t.workflow_id = ?1 AND r.member_id = ?2 AND r.state = 'completed'
                  AND r.role IN ('tester', 'programmer')
                UNION ALL
                SELECT 1 FROM agent_workflow_events
                WHERE workflow_id = ?1 AND actor_id = ?2 AND action = 'submit-fix')",
            params![request.workflow_id, actor.member_id],
            |row| row.get(0),
        )?;
        if contributed {
            return Err(fail(
                "forbidden",
                "review must be independent of implementation contributors",
            ));
        }
    }
    if !matches!(workflow.phase.as_str(), "review" | "execute") {
        return Err(fail("conflict", "workflow is not ready for review"));
    }
    if request.expected_document_revision != workflow.document_revision {
        return Err(fail(
            "conflict",
            "review requires the current bound document revision",
        ));
    }
    let review: Review = parse(&request.payload)?;
    if !matches!(review.coverage.as_str(), "full" | "delta")
        || !matches!(review.outcome.as_str(), "approved" | "findings")
    {
        return Err(fail(
            "invalid_request",
            "review requires full coverage and an explicit outcome",
        ));
    }
    if (review.outcome == "findings" || workflow.kind == "execute") && review.evidence_id.is_none()
    {
        return Err(fail(
            "invalid_request",
            "findings require an exact evidence original",
        ));
    }
    if let Some(evidence_id) = &review.evidence_id {
        super::evidence::read(conn, actor, evidence_id)?;
    }
    bound_document(workflow)?;
    if workflow.kind == "execute" {
        record_implementation_review(conn, actor, workflow, request, &review)?;
    } else if review.coverage != "full" || review.implementation.is_some() {
        return Err(fail(
            "invalid_request",
            "Create review requires a full pass over its document revision",
        ));
    }
    record_review_findings(conn, workflow, request, &review)?;
    conn.execute(
        "UPDATE agent_workflows SET reviewer_id = ?1, reviewed_digest = ?2,
          approved_digest = NULL, approval_text = NULL
         WHERE workflow_id = ?3",
        params![
            actor.member_id,
            workflow
                .document_revision
                .as_ref()
                .filter(|_| review.outcome == "approved"),
            request.workflow_id
        ],
    )?;
    Ok(Outcome::new("reviewer", Some(actor.director_id)))
}

fn record_review_findings(
    conn: &Connection,
    workflow: &Workflow,
    request: &Transition,
    review: &Review,
) -> Result<()> {
    let findings = review.findings.as_deref().unwrap_or_default();
    if (review.outcome == "findings") == findings.is_empty() {
        return Err(fail(
            "invalid_request",
            "a findings review must identify its findings and an approval resolves the finding scope",
        ));
    }
    let mut ids = BTreeSet::new();
    for finding in findings {
        if finding.finding_id.trim().is_empty() || !ids.insert(finding.finding_id.as_str()) {
            return Err(fail(
                "invalid_request",
                "review finding IDs must be nonempty and distinct",
            ));
        }
    }
    if workflow.kind == "execute" && review.outcome == "findings" {
        let paths = findings
            .iter()
            .map(|finding| finding.path.as_ref())
            .collect::<Option<BTreeSet<_>>>()
            .ok_or_else(|| {
                fail(
                    "invalid_request",
                    "Execute findings require an affected path",
                )
            })?;
        if review
            .open_finding_paths
            .as_ref()
            .map(|scope| scope.iter().collect::<BTreeSet<_>>())
            != Some(paths)
        {
            return Err(fail(
                "conflict",
                "finding paths must match the reviewed open finding scope",
            ));
        }
    }
    conn.execute(
        "UPDATE agent_workflow_findings SET state = 'superseded' WHERE workflow_id = ?1 AND state IN ('open','submitted')",
        [request.workflow_id],
    )?;
    if !findings.is_empty() {
        let original = review.evidence_id.as_deref().ok_or_else(|| {
            fail(
                "invalid_request",
                "findings require their exact evidence original",
            )
        })?;
        let digest = workflow
            .document_revision
            .as_deref()
            .ok_or_else(|| fail("integrity_error", "review finding has no document revision"))?;
        for finding in findings {
            conn.execute(
                "INSERT INTO agent_workflow_findings(workflow_id,review_sequence,finding_id,evidence_id,document_revision,
                  implementation_revision,review_snapshot,path,state) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'open')",
                params![request.workflow_id, workflow.revision + 1, finding.finding_id, original, digest,
                    review.implementation.as_ref().map(|binding| binding.implementation_revision),
                    review.implementation.as_ref().map(|binding| &binding.snapshot_id), finding.path],
            )?;
        }
    }
    Ok(())
}

fn record_implementation_review(
    conn: &Connection,
    actor: &Actor,
    workflow: &Workflow,
    request: &Transition,
    review: &Review,
) -> Result<()> {
    let binding = review.implementation.as_ref().ok_or_else(|| {
        fail(
            "invalid_request",
            "Execute review requires its repository snapshot",
        )
    })?;
    let required_paths = verify_snapshot(conn, actor, workflow, request.workflow_id, binding)?;
    let paths = review
        .paths
        .as_ref()
        .ok_or_else(|| fail("invalid_request", "review must enumerate the covered paths"))?;
    let requirements = review
        .requirements
        .as_ref()
        .filter(|requirements| !requirements.is_empty())
        .ok_or_else(|| {
            fail(
                "invalid_request",
                "review must identify its covered requirements",
            )
        })?;
    let dependencies = review.dependencies.as_ref().ok_or_else(|| {
        fail(
            "invalid_request",
            "review must state the known path dependency relationships",
        )
    })?;
    let findings = review
        .open_finding_paths
        .as_ref()
        .ok_or_else(|| fail("invalid_request", "review must state open finding scope"))?;
    if !findings.is_subset(paths) || (review.outcome == "approved" && !findings.is_empty()) {
        return Err(fail(
            "conflict",
            "review outcome and applicable findings disagree",
        ));
    }
    if review.coverage == "full" {
        if !required_paths.is_subset(paths) {
            return Err(fail(
                "conflict",
                "review does not cover the complete implementation change",
            ));
        }
    } else {
        let previous: String = conn.query_row(
            "SELECT record_json FROM agent_workflow_reviews WHERE workflow_id = ?1 AND reviewer_id = ?2
             AND coverage = 'full' ORDER BY workflow_revision DESC LIMIT 1",
            params![request.workflow_id, actor.member_id],
            |row| row.get(0),
        ).optional()?.ok_or_else(|| fail("conflict", "a fresh independent full pass is required"))?;
        let prior: Value =
            serde_json::from_str(&previous).map_err(|error| fail("integrity_error", error))?;
        if prior["document_revision"] != json!(workflow.document_revision)
            || prior["requirements"] != json!(requirements)
        {
            return Err(fail(
                "conflict",
                "requirements or document revision changed; a full review is required",
            ));
        }
        let scope = super::context::handle(
            conn,
            actor,
            "repo-query",
            &json!({
                "kind": "review-scope", "repository": binding.repository, "snapshot_id": binding.snapshot_id,
                "reviewer_id": actor.member_id, "paths": required_paths, "dependencies": dependencies,
                "previous": prior["context"],
            }),
            "workflow-review-scope",
        )?;
        let affected: BTreeSet<String> = serde_json::from_value(scope["paths"].clone())
            .map_err(|error| fail("integrity_error", error))?;
        if scope["mode"] != "delta" || !affected.is_subset(paths) {
            return Err(fail(
                "conflict",
                "complete impact evidence is required for delta review",
            ));
        }
    }
    let record = json!({
        "document_revision": workflow.document_revision, "requirements": requirements,
        "evidence_id": review.evidence_id,
        "context": {"snapshot_id": binding.snapshot_id, "reviewer_id": actor.member_id, "paths": paths,
            "dependencies": dependencies, "complete": true, "open_finding_paths": findings},
    });
    conn.execute(
        "INSERT INTO agent_workflow_reviews(workflow_id, workflow_revision, implementation_revision,
          reviewer_id, coverage, outcome, record_json) VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![request.workflow_id, workflow.revision + 1, binding.implementation_revision,
            actor.member_id, review.coverage, review.outcome, record.to_string()],
    )?;
    conn.execute(
        "UPDATE agent_workflow_implementation SET repository = ?1, reviewed_snapshot = ?2, approved_snapshot = NULL
         WHERE workflow_id = ?3",
        params![binding.repository.to_str(), (review.outcome == "approved").then_some(&binding.snapshot_id),
            request.workflow_id],
    )?;
    Ok(())
}

fn check_markers(workflow: &Workflow) -> Result<Vec<u8>> {
    let bytes = bound_document(workflow)?;
    let text = document_text(&bytes)?;
    if text.lines().map(marker_text).any(|line| {
        ["COMMENT(", "FIXME(", "DONE("]
            .iter()
            .any(|marker| line.starts_with(marker))
    }) {
        return Err(fail(
            "conflict",
            "all workflow markers must be resolved before approval",
        ));
    }
    Ok(bytes)
}

fn record_approval(
    conn: &Connection,
    actor: &Actor,
    workflow: &Workflow,
    request: &Transition,
) -> Result<Outcome> {
    director(actor)?;
    let approval: Approval = parse(&request.payload)?;
    if approval.authorization.trim().is_empty()
        || workflow.reviewed_digest.is_none()
        || workflow.reviewed_digest != workflow.document_revision
        || !matches!(workflow.phase.as_str(), "review" | "execute")
        || (workflow.kind == "execute" && workflow.verified_digest != workflow.document_revision)
    {
        return Err(fail(
            "conflict",
            "user approval requires an independently approved current revision",
        ));
    }
    check_markers(workflow)?;
    if workflow.kind == "execute" {
        let current = implementation(conn, request.workflow_id)?;
        let snapshot = current
            .reviewed_snapshot
            .as_deref()
            .filter(|snapshot| current.verified_snapshot.as_deref() == Some(*snapshot))
            .ok_or_else(|| {
                fail(
                    "conflict",
                    "review and verification require the same implementation snapshot",
                )
            })?;
        if approval.implementation_snapshot_id.as_deref() != Some(snapshot)
            || approval.implementation_revision != Some(current.revision)
        {
            return Err(fail(
                "conflict",
                "user authorization must bind the exact implementation revision and snapshot",
            ));
        }
        let remaining: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_tasks WHERE workflow_id = ?1 AND state <> 'accepted')",
            [request.workflow_id], |row| row.get(0),
        )?;
        if remaining {
            return Err(fail(
                "conflict",
                "Execute approval requires all implementation tasks to be accepted",
            ));
        }
        recheck_execute_approval(
            conn,
            actor,
            workflow,
            request.workflow_id,
            &current,
            snapshot,
        )?;
        conn.execute(
            "UPDATE agent_workflow_implementation SET approved_snapshot = ?1 WHERE workflow_id = ?2",
            params![snapshot, request.workflow_id],
        )?;
    }
    conn.execute(
        "UPDATE agent_workflows SET approved_digest = document_revision, approval_text = ?1 WHERE workflow_id = ?2",
        params![approval.authorization, request.workflow_id],
    )?;
    Ok(Outcome::new("director", workflow.correction_member_id))
}

fn finalize(
    conn: &Connection,
    actor: &Actor,
    workflow: &Workflow,
    request: &Transition,
) -> Result<Outcome> {
    let _: Empty = parse(&request.payload)?;
    let (role, status) = if request.action == "finalize-execute" && workflow.kind == "execute" {
        director(actor)?;
        ("director", "Complete")
    } else if request.action == "finalize-create"
        && workflow.kind == "create"
        && workflow.correction_member_id == Some(actor.member_id)
    {
        ("drafter", "Approved")
    } else {
        return Err(fail(
            "forbidden",
            "finalization requires the authorized workflow role",
        ));
    };
    let digest = workflow
        .approved_digest
        .as_deref()
        .filter(|digest| workflow.document_revision.as_deref() == Some(*digest))
        .ok_or_else(|| {
            fail(
                "conflict",
                "finalization requires user approval of the current revision",
            )
        })?;
    let bytes = check_markers(workflow)?;
    if workflow.kind == "execute" {
        let current = implementation(conn, request.workflow_id)?;
        let snapshot = current.approved_snapshot.as_deref().ok_or_else(|| {
            fail(
                "conflict",
                "Execute finalization requires a current approved implementation snapshot",
            )
        })?;
        recheck_execute_approval(
            conn,
            actor,
            workflow,
            request.workflow_id,
            &current,
            snapshot,
        )?;
    }
    let document = document_text(&bytes)?;
    let line = document
        .lines()
        .take_while(|line| !line.starts_with("## "))
        .find(|line| line.starts_with("**Status**: "))
        .ok_or_else(|| fail("conflict", "document metadata requires a Status line"))?;
    let authorized = format!("**Status**: {status}");
    if line != authorized {
        prepare_projection(
            conn,
            request.workflow_id,
            digest,
            document.replacen(line, &authorized, 1).as_bytes(),
        )?;
    }
    conn.execute(
        "UPDATE agent_workflows SET phase = 'finalized' WHERE workflow_id = ?1",
        [request.workflow_id],
    )?;
    Ok(Outcome::new(role, None))
}

fn step(
    conn: &Connection,
    actor: &Actor,
    workflow: &Workflow,
    request: &Transition,
) -> Result<Outcome> {
    match request.action.as_str() {
        "checkpoint" => {
            director(actor)?;
            let checkpoint: Checkpoint = parse(&request.payload)?;
            let previous: Option<i64> = conn.query_row(
                "SELECT consumed_through FROM agent_workflow_checkpoints WHERE workflow_id = ?1",
                [request.workflow_id], |row| row.get(0),
            ).optional()?;
            let state = serde_json::to_string(&checkpoint)
                .map_err(|error| fail("invalid_request", error))?;
            if !(previous.unwrap_or(0)..=workflow.revision).contains(&checkpoint.consumed_through)
                || state.len() > 16 * 1024
            {
                return Err(fail(
                    "invalid_request",
                    "checkpoint requires a monotonic event position and bounded state",
                ));
            }
            let generation = workflow_capability_generation(conn, actor.fleet_id)?;
            conn.execute(
                "INSERT INTO agent_workflow_checkpoints(workflow_id,revision,owner_generation,capability_generation,consumed_through,state_json)
                 VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(workflow_id) DO UPDATE SET
                 revision=excluded.revision, owner_generation=excluded.owner_generation, capability_generation=excluded.capability_generation,
                 consumed_through=excluded.consumed_through, state_json=excluded.state_json",
                params![request.workflow_id, workflow.revision, actor.generation, generation, checkpoint.consumed_through, state],
            )?;
            Ok(Outcome::new("director", None))
        }
        "cancel-assignment" if workflow.kind == "execute" => {
            director(actor)?;
            let cancellation: CancelAssignment = parse(&request.payload)?;
            if cancellation.failure.trim().is_empty() || cancellation.failure.len() > 1024 {
                return Err(fail(
                    "invalid_request",
                    "assignment cancellation requires a bounded failure description",
                ));
            }
            let previous: Option<i64> = conn.query_row(
                "UPDATE agent_tasks AS t SET revision = t.revision + 1,
                    (member_id, role, state, document_revision, dependency_ids, approved_test_commit) =
                    (SELECT member_id, role, state, document_revision, dependency_ids, approved_test_commit
                     FROM agent_task_revisions p WHERE p.task_id = t.task_id AND p.revision = t.revision - 1)
                 WHERE t.workflow_id = ?1 AND t.task_id = ?2 AND t.revision = ?3
                   AND t.state = 'assigned' AND t.member_id = ?4
                 RETURNING member_id",
                params![request.workflow_id, request.target_id, request.expected_task_revision, cancellation.member_id],
                |row| row.get(0),
            ).optional()?.ok_or_else(|| fail("conflict", "failed launch no longer owns the task assignment"))?;
            record_task_revision(conn, request.target_id)?;
            Ok(Outcome::new("director", previous))
        }
        "assign-task" if workflow.kind == "execute" => Ok(Outcome::new(
            "director",
            Some(assign_task(conn, actor, workflow, request)?),
        )),
        "route-rework" => route_rework(conn, actor, workflow, request),
        "submit-fix" => submit_fix(conn, actor, workflow, request),
        "map-checkboxes" if workflow.kind == "execute" && workflow.phase == "execute" => {
            map_checkboxes(conn, actor, workflow, request)
        }
        "record-answers" if workflow.kind == "create" && workflow.phase == "clarification" => {
            director(actor)?;
            let clarification: Clarification = parse(&request.payload)?;
            verify_assignee(conn, actor, clarification.member_id)?;
            check_evidence(
                conn,
                actor,
                &[
                    clarification.question_evidence_id,
                    clarification.answer_evidence_id,
                ],
            )?;
            conn.execute(
                "UPDATE agent_workflows SET phase = 'draft', correction_member_id = ?1 WHERE workflow_id = ?2",
                params![clarification.member_id, request.workflow_id],
            )?;
            Ok(Outcome::new("director", Some(clarification.member_id)))
        }
        "submit-draft" if workflow.kind == "create" && workflow.phase == "draft" => {
            if workflow.correction_member_id != Some(actor.member_id) {
                return Err(fail("forbidden", "only the assigned Drafter may submit"));
            }
            let draft: Draft = parse(&request.payload)?;
            let bytes = super::evidence::read(conn, actor, &draft.document_evidence_id)?;
            document_text(&bytes)?;
            if sha256_hex(&bytes) != draft.document_digest
                || read_document(&workflow.path)?.as_deref().map(sha256_hex)
                    != workflow.document_revision
            {
                return Err(fail(
                    "conflict",
                    "draft or previous authorized document differs from the expected digest",
                ));
            }
            prepare_publication(
                conn,
                request.workflow_id,
                workflow.document_revision.as_deref(),
                &bytes,
            )?;
            conn.execute(
                "UPDATE agent_workflows SET phase = 'review', document_author_id = ?1 WHERE workflow_id = ?2",
                params![actor.member_id, request.workflow_id],
            )?;
            Ok(Outcome::new("drafter", Some(actor.director_id)))
        }
        "record-review" => record_review(conn, actor, workflow, request),
        "record-verification" if workflow.kind == "execute" => {
            assigned_role(conn, actor, request.workflow_id, "verifier")?;
            let verification: Verification = parse(&request.payload)?;
            if request.expected_document_revision != workflow.document_revision
                || !matches!(
                    verification.outcome.as_str(),
                    "pass" | "finding" | "blocked"
                )
            {
                return Err(fail(
                    "conflict",
                    "verification requires the current bound revision and outcome",
                ));
            }
            check_evidence(conn, actor, &verification.evidence_ids)?;
            bound_document(workflow)?;
            let paths = verify_snapshot(
                conn,
                actor,
                workflow,
                request.workflow_id,
                &verification.implementation,
            )?;
            if verification.outcome == "pass" {
                verify_checks(
                    conn,
                    actor,
                    &verification.implementation.repository,
                    &verification.check_evidence_ids,
                    &paths,
                )?;
            }
            conn.execute(
                "UPDATE agent_workflow_implementation SET repository = ?1, verified_snapshot = ?2,
                 verification_evidence_json = ?3, approved_snapshot = NULL WHERE workflow_id = ?4",
                params![verification.implementation.repository.to_str(),
                    (verification.outcome == "pass").then_some(&verification.implementation.snapshot_id),
                    json!({"verification": verification.evidence_ids, "checks": verification.check_evidence_ids}).to_string(),
                    request.workflow_id],
            )?;
            conn.execute(
                "UPDATE agent_workflows SET verified_digest = ?1, approved_digest = NULL, approval_text = NULL
                 WHERE workflow_id = ?2",
                params![workflow.document_revision.as_ref().filter(|_| verification.outcome == "pass"),
                    request.workflow_id],
            )?;
            Ok(Outcome::new("verifier", Some(actor.director_id)))
        }
        "record-user-approval" => record_approval(conn, actor, workflow, request),
        "finalize-create" | "finalize-execute" => finalize(conn, actor, workflow, request),
        "block" | "resume" => block_or_resume(conn, actor, workflow, request),
        "submit-task" | "accept-task" if workflow.kind == "execute" => {
            bound_document(workflow)?;
            finish_task(conn, actor, request)
        }
        _ => Err(fail(
            "unsupported",
            "workflow action is unavailable in this workflow",
        )),
    }
}

fn block_or_resume(
    conn: &Connection,
    actor: &Actor,
    workflow: &Workflow,
    request: &Transition,
) -> Result<Outcome> {
    let payload: EvidencePayload = parse(&request.payload)?;
    check_evidence(conn, actor, &payload.evidence_ids)?;
    if request.action == "resume" {
        director(actor)?;
        let phase = workflow
            .prior_phase
            .as_deref()
            .ok_or_else(|| fail("conflict", "workflow has no recorded blocked phase"))?;
        let mut outcome = Outcome::new("director", workflow.correction_member_id);
        if workflow.kind == "execute" {
            let (reporter, target): (i64, i64) = conn.query_row(
                "SELECT actor_id, target_id FROM agent_workflow_events
                 WHERE workflow_id = ?1 AND action = 'block' ORDER BY sequence DESC LIMIT 1",
                [request.workflow_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            outcome.recipient = Some(reporter);
            outcome.resume_task_receipt =
                blocking_task_receipt(conn, request.workflow_id, reporter, target, None)?;
        }
        conn.execute(
            "UPDATE agent_workflows SET phase = ?1, prior_phase = NULL WHERE workflow_id = ?2",
            params![phase, request.workflow_id],
        )?;
        Ok(outcome)
    } else {
        let task = if workflow.kind == "execute" {
            blocking_task_receipt(
                conn,
                request.workflow_id,
                actor.member_id,
                request.target_id,
                request.expected_task_revision,
            )?
        } else {
            None
        };
        if workflow.kind == "execute" && request.expected_task_revision.is_some() && task.is_none()
        {
            return Err(fail(
                "conflict",
                "blocked task assignment or revision changed",
            ));
        }
        if task.is_none()
            && workflow.correction_member_id != Some(actor.member_id)
            && workflow.reviewer_id != Some(actor.member_id)
        {
            return Err(fail(
                "forbidden",
                "blocker must be reported by an assigned workflow member",
            ));
        }
        conn.execute(
            "UPDATE agent_workflows SET prior_phase = phase, phase = 'blocked' WHERE workflow_id = ?1",
            [request.workflow_id],
        )?;
        Ok(Outcome::new("assignee", Some(actor.director_id)))
    }
}

fn blocking_task_receipt(
    conn: &Connection,
    workflow_id: i64,
    member_id: i64,
    target_id: i64,
    expected_revision: Option<i64>,
) -> Result<Option<String>> {
    let mut statement = conn.prepare(
        "SELECT task_id, revision FROM agent_tasks
         WHERE workflow_id = ?1 AND member_id = ?2 AND state = 'assigned'
           AND (task_id = ?3 OR (?3 = ?1 AND ?4 IS NULL))
           AND (?4 IS NULL OR revision = ?4)
         ORDER BY (task_id = ?3) DESC LIMIT 2",
    )?;
    let mut rows = statement.query(params![
        workflow_id,
        member_id,
        target_id,
        expected_revision
    ])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let (task_id, revision): (i64, i64) = (row.get(0)?, row.get(1)?);
    if task_id != target_id && rows.next()?.is_some() {
        return Err(fail(
            "conflict",
            "block requires a specific task assignment",
        ));
    }
    Ok(Some(format!("task:{task_id}:{revision}")))
}

fn check_evidence(conn: &Connection, actor: &Actor, evidence_ids: &[String]) -> Result<()> {
    if evidence_ids.is_empty() {
        return Err(fail("invalid_request", "evidence originals are required"));
    }
    for evidence_id in evidence_ids {
        super::evidence::read(conn, actor, evidence_id)?;
    }
    Ok(())
}

fn verify_checks(
    conn: &Connection,
    actor: &Actor,
    repository: &Path,
    check_evidence_ids: &[String],
    paths: &BTreeSet<String>,
) -> Result<()> {
    if check_evidence_ids.is_empty() {
        return Err(fail(
            "invalid_request",
            "passing verification requires check observations",
        ));
    }
    let mut covered = BTreeSet::new();
    for evidence_id in check_evidence_ids {
        let summary = super::context::handle(
            conn,
            actor,
            "repo-query",
            &json!({
                "kind": "check-summary", "repository": repository, "evidence_id": evidence_id,
            }),
            "workflow-verification",
        )?;
        if summary["exit_code"] != 0
            || summary["failed_count"] != 0
            || !summary["signal"].is_null()
            || summary["output_truncated"] != false
            || !summary["missing_coverage"]
                .as_array()
                .is_some_and(Vec::is_empty)
        {
            return Err(fail(
                "conflict",
                "check evidence has a failure, incomplete coverage, or unknown outcome",
            ));
        }
        let scope: BTreeSet<String> = serde_json::from_value(summary["covered_scope"].clone())
            .map_err(|_| fail("conflict", "check evidence must identify its covered paths"))?;
        covered.extend(scope);
    }
    if !paths.is_subset(&covered) {
        return Err(fail(
            "conflict",
            "check evidence does not cover the current implementation change",
        ));
    }
    Ok(())
}

fn recheck_execute_approval(
    conn: &Connection,
    actor: &Actor,
    workflow: &Workflow,
    id: i64,
    implementation: &Implementation,
    snapshot: &str,
) -> Result<()> {
    let repository = implementation.repository.as_deref().ok_or_else(|| {
        fail(
            "integrity_error",
            "implementation has no repository binding",
        )
    })?;
    let paths = check_bound_snapshot(conn, actor, workflow, id, implementation, snapshot)?;
    let (verification, review): (String, String) = conn.query_row(
        "SELECT i.verification_evidence_json,
           (SELECT r.record_json FROM agent_workflow_reviews r WHERE r.workflow_id = i.workflow_id
            AND r.implementation_revision = i.revision AND r.outcome = 'approved'
            AND json_extract(r.record_json, '$.context.snapshot_id') = ?3 ORDER BY r.workflow_revision DESC LIMIT 1)
         FROM agent_workflow_implementation i WHERE i.workflow_id = ?1 AND i.revision = ?2",
        params![id, implementation.revision, snapshot],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let verification: Value =
        serde_json::from_str(&verification).map_err(|error| fail("integrity_error", error))?;
    let review: Value =
        serde_json::from_str(&review).map_err(|error| fail("integrity_error", error))?;
    let evidence: Vec<String> = serde_json::from_value(verification["verification"].clone())
        .map_err(|error| fail("integrity_error", error))?;
    check_evidence(conn, actor, &evidence)?;
    let checks: Vec<String> = serde_json::from_value(verification["checks"].clone())
        .map_err(|error| fail("integrity_error", error))?;
    verify_checks(conn, actor, Path::new(repository), &checks, &paths)?;
    let review_id = review["evidence_id"].as_str().ok_or_else(|| {
        fail(
            "integrity_error",
            "approved implementation review lacks evidence",
        )
    })?;
    super::evidence::read(conn, actor, review_id)?;
    Ok(())
}

fn invalidate_workflow_approval(conn: &Connection, workflow_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE agent_workflows SET reviewed_digest = NULL, verified_digest = NULL,
           approved_digest = NULL, approval_text = NULL WHERE workflow_id = ?1",
        [workflow_id],
    )?;
    conn.execute(
        "UPDATE agent_workflow_implementation SET revision = revision + 1, verified_snapshot = NULL,
           verification_evidence_json = NULL, reviewed_snapshot = NULL, approved_snapshot = NULL WHERE workflow_id = ?1",
        [workflow_id],
    )?;
    Ok(())
}

fn finish_task(conn: &Connection, actor: &Actor, request: &Transition) -> Result<Outcome> {
    let payload: EvidencePayload = parse(&request.payload)?;
    check_evidence(conn, actor, &payload.evidence_ids)?;
    let (prior, next, role, member) = if request.action == "accept-task" {
        director(actor)?;
        ("completed", "accepted", "director", None)
    } else {
        ("assigned", "completed", "assignee", Some(actor.member_id))
    };
    let changed = conn.execute(
        "UPDATE agent_tasks SET state = ?1, revision = revision + 1
         WHERE workflow_id = ?2 AND task_id = ?3 AND revision = ?4 AND state = ?5
         AND (?6 IS NULL OR member_id = ?6)
         AND (NOT tdd_required OR ?1 <> 'accepted'
              OR (role = 'programmer' AND approved_test_commit IS NOT NULL))",
        params![
            next,
            request.workflow_id,
            request.target_id,
            request.expected_task_revision,
            prior,
            member
        ],
    )?;
    if changed != 1 {
        return Err(fail(
            "conflict",
            "task state, revision, or assignee changed",
        ));
    }
    record_task_revision(conn, request.target_id)?;
    if request.action == "accept-task" {
        project_task(conn, actor, request)?;
    }
    invalidate_workflow_approval(conn, request.workflow_id)?;
    Ok(Outcome::new(role, member.map(|_| actor.director_id)))
}

fn project_task(conn: &Connection, actor: &Actor, request: &Transition) -> Result<()> {
    let workflow = load_workflow(conn, actor.fleet_id, request.workflow_id)?;
    let original = bound_document(&workflow)?;
    let document = document_text(&original)?;
    let tasks = conn
        .prepare(
            "SELECT task_id, title, state FROM agent_tasks WHERE workflow_id = ?1 ORDER BY task_id",
        )?
        .query_map([request.workflow_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let lines: Vec<_> = implementation_tasks(document).collect();
    if lines.len() != tasks.len() {
        return Err(fail(
            "conflict",
            "document checkboxes require explicit task mapping",
        ));
    }
    let has_ids = lines.iter().any(|line| line.contains("<!-- task-id: "));
    let mut seen = std::collections::HashSet::new();
    let mut replacements = Vec::with_capacity(lines.len());
    let completed = tasks
        .iter()
        .filter(|(_, _, state)| state == "accepted")
        .count();
    let stamp = crate::time::now_stamp();
    for (ordinal, line) in lines.into_iter().enumerate() {
        let (task_id, title, _) = if has_ids {
            let mapped = line
                .split_once("<!-- task-id: ")
                .and_then(|(_, suffix)| suffix.split_once(" -->"))
                .and_then(|(id, _)| id.parse::<i64>().ok())
                .and_then(|id| tasks.iter().find(|(task_id, _, _)| *task_id == id))
                .ok_or_else(|| {
                    fail(
                        "conflict",
                        "missing task identity requires explicit mapping",
                    )
                })?;
            if !seen.insert(mapped.0) {
                return Err(fail(
                    "conflict",
                    "duplicate task identity requires explicit mapping",
                ));
            }
            mapped
        } else {
            &tasks[ordinal]
        };
        if !has_ids && task_title(line) != title {
            return Err(fail(
                "conflict",
                "checkbox text changed before stable task identity publication",
            ));
        }
        let mut replacement = if *task_id == request.target_id {
            let checked = line.replacen("- [ ] ", "- [x] ", 1);
            let completion = format!("<!-- completed: {stamp} -->");
            if checked.contains("<!-- completed: -->") {
                checked.replacen("<!-- completed: -->", &completion, 1)
            } else {
                format!("{checked} {completion}")
            }
        } else {
            line.to_owned()
        };
        if !has_ids {
            replacement.push_str(&format!(" <!-- task-id: {task_id} -->"));
        }
        replacements.push(replacement);
    }
    let mut replacements = replacements.into_iter();
    let mut projection = String::with_capacity(document.len());
    let mut in_implementation = false;
    let mut progress_updated = false;
    for segment in document.split_inclusive('\n') {
        let line = segment.trim_end_matches(['\r', '\n']);
        let ending = &segment[line.len()..];
        if line.starts_with('#') && (line.starts_with("## ") || line.starts_with("# ")) {
            in_implementation = line == "## Implementation";
        }
        if in_implementation && is_task(line) {
            let updated = replacements
                .next()
                .ok_or_else(|| fail("integrity_error", "projection lost the selected checkbox"))?;
            projection.push_str(&updated);
        } else if !progress_updated && line.starts_with("**Progress**: ") {
            projection.push_str(&format!(
                "**Progress**: {completed}/{} tasks complete",
                tasks.len()
            ));
            progress_updated = true;
        } else {
            projection.push_str(line);
        }
        projection.push_str(ending);
    }
    if !progress_updated || replacements.next().is_some() {
        return Err(fail(
            "conflict",
            "document is missing the expected projection metadata",
        ));
    }
    let digest = workflow.document_revision.ok_or_else(|| {
        fail(
            "integrity_error",
            "Execute workflow has no document revision",
        )
    })?;
    prepare_projection(conn, request.workflow_id, &digest, projection.as_bytes())
}

fn mapped_checkbox(line: &str, task_id: i64) -> Result<String> {
    let mut rewritten = String::new();
    let mut rest = line;
    while let Some((before, marker)) = rest.split_once("<!-- task-id:") {
        let (_, after) = marker.split_once("-->").ok_or_else(|| {
            fail(
                "conflict",
                "checkbox contains an unterminated task identity",
            )
        })?;
        rewritten.push_str(before.strip_suffix(' ').unwrap_or(before));
        rest = after;
    }
    rewritten.push_str(rest);
    rewritten.push_str(&format!(" <!-- task-id: {task_id} -->"));
    Ok(rewritten)
}

fn map_checkboxes(
    conn: &Connection,
    actor: &Actor,
    workflow: &Workflow,
    request: &Transition,
) -> Result<Outcome> {
    director(actor)?;
    if request.target_id != request.workflow_id
        || request.expected_document_revision != workflow.document_revision
    {
        return Err(fail(
            "conflict",
            "mapping requires the current workflow and bound document revision",
        ));
    }
    let mapping: CheckboxMapping = parse(&request.payload)?;
    let bytes = read_document(&workflow.path)?
        .ok_or_else(|| fail("conflict", "the document to map is missing"))?;
    if sha256_hex(&bytes) != mapping.document_digest {
        return Err(fail("conflict", "document changed before checkbox mapping"));
    }
    let document = document_text(&bytes)?;
    let tasks = conn
        .prepare("SELECT task_id FROM agent_tasks WHERE workflow_id = ?1")?
        .query_map([request.workflow_id], |row| row.get(0))?
        .collect::<rusqlite::Result<BTreeSet<i64>>>()?;
    let count = implementation_tasks(document).count();
    let identities: BTreeMap<_, _> = mapping
        .mappings
        .iter()
        .map(|entry| (entry.ordinal, entry.task_id))
        .collect();
    let mapped_tasks = identities.values().copied().collect::<BTreeSet<_>>();
    if count != tasks.len()
        || mapping.mappings.len() != count
        || identities.keys().copied().ne(1..=count)
        || mapped_tasks != tasks
    {
        return Err(fail(
            "conflict",
            "mapping must bind every checkbox to one distinct current task",
        ));
    }
    let mut projection = String::with_capacity(bytes.len());
    let mut implementation = false;
    let mut ordinal = 0;
    for segment in document.split_inclusive('\n') {
        let line = segment.trim_end_matches(['\r', '\n']);
        if line.starts_with("# ") || line.starts_with("## ") {
            implementation = line.trim() == "## Implementation";
        }
        if implementation && is_task(line) {
            ordinal += 1;
            let task_id = identities
                .get(&ordinal)
                .ok_or_else(|| fail("integrity_error", "validated checkbox ordinal is missing"))?;
            projection.push_str(&mapped_checkbox(line, *task_id)?);
            projection.push_str(&segment[line.len()..]);
        } else {
            projection.push_str(segment);
        }
    }
    let existing = conn
        .query_row(
            "SELECT old_digest, new_digest FROM agent_projections WHERE workflow_id = ?1",
            [request.workflow_id],
            |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    if let Some((old, new)) = existing {
        if old.as_deref() == Some(mapping.document_digest.as_str())
            || new == mapping.document_digest
        {
            return Err(fail(
                "conflict",
                "the prior projection is recoverable before mapping",
            ));
        }
        conn.execute(
            "DELETE FROM agent_projections WHERE workflow_id = ?1",
            [request.workflow_id],
        )?;
    }
    conn.execute(
        "UPDATE agent_workflows SET document_revision = ?1 WHERE workflow_id = ?2 AND document_revision IS ?3",
        params![mapping.document_digest, request.workflow_id, workflow.document_revision],
    )?;
    prepare_projection(
        conn,
        request.workflow_id,
        &mapping.document_digest,
        projection.as_bytes(),
    )?;
    invalidate_workflow_approval(conn, request.workflow_id)?;
    Ok(Outcome::new("director", None))
}

fn transition(
    conn: &Connection,
    actor: &Actor,
    request: Transition,
    request_id: &str,
) -> Result<Value> {
    if conn.is_autocommit() {
        return Err(fail(
            "conflict",
            "workflow transition requires the agent write transaction",
        ));
    }
    let workflow = load_workflow(conn, actor.fleet_id, request.workflow_id)?;
    let pending: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_projections WHERE workflow_id = ?1)",
        [request.workflow_id],
        |row| row.get(0),
    )?;
    if pending && request.action != "map-checkboxes" {
        return Err(fail(
            "conflict",
            "workflow has an unreconciled document publication",
        ));
    }
    if workflow.revision != request.expected_workflow_revision
        || (request.expected_document_revision.is_some()
            && request.expected_document_revision != workflow.document_revision)
    {
        return Err(fail(
            "conflict",
            "workflow or document revision has changed",
        ));
    }
    if workflow.phase == "finalized"
        || (workflow.phase == "blocked") != (request.action == "resume")
        || (workflow.phase == "rework"
            && !matches!(
                request.action.as_str(),
                "submit-fix" | "block" | "checkpoint"
            ))
    {
        return Err(fail(
            "conflict",
            "workflow phase does not allow this action",
        ));
    }
    if workflow.kind == "create"
        && (request.target_id != request.workflow_id
            || request.expected_document_revision != workflow.document_revision)
    {
        return Err(fail(
            "conflict",
            "Create action requires its bound target and document revision",
        ));
    }
    let outcome = step(conn, actor, &workflow, &request)?;
    observe_workflow_progress(conn, actor, &request, &outcome)?;
    let revision = workflow.revision + 1;
    conn.execute(
        "UPDATE agent_workflows SET revision = ?1 WHERE workflow_id = ?2",
        params![revision, request.workflow_id],
    )?;
    conn.execute(
        "INSERT INTO agent_workflow_events(workflow_id, sequence, actor_id, role, action, target_id, expected_revision, request_id, payload_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![request.workflow_id, revision, actor.member_id, outcome.role, request.action,
            request.target_id, workflow.revision, request_id, request.payload.to_string()],
    )?;
    let outbox_sequence = if let Some(recipient) = outcome.recipient {
        let event = format!("workflow:{}:{revision}", request.workflow_id);
        let wake = super::wake::publish_wake(conn, actor.fleet_id, recipient, &event)?;
        conn.execute(
            "INSERT INTO agent_outbox(workflow_id,sequence,member_id,wake_sequence) VALUES (?1,?2,?3,?4)",
            params![request.workflow_id, revision, recipient, wake],
        )?;
        Some(revision)
    } else {
        None
    };
    Ok(json!({"revision": revision, "outbox_sequence": outbox_sequence}))
}

fn observe_workflow_progress(
    conn: &Connection,
    actor: &Actor,
    request: &Transition,
    outcome: &Outcome,
) -> Result<()> {
    let (member_id, receipt, observation) = match request.action.as_str() {
        "assign-task" => {
            let revision = request.expected_task_revision.ok_or_else(|| {
                fail(
                    "integrity_error",
                    "assignment requires its prior task revision",
                )
            })?;
            let recipient = outcome
                .recipient
                .ok_or_else(|| fail("integrity_error", "assignment requires its assignee"))?;
            (
                recipient,
                format!("task:{}:{}", request.target_id, revision + 1),
                "assigned",
            )
        }
        "submit-task" => {
            let revision = request.expected_task_revision.ok_or_else(|| {
                fail(
                    "integrity_error",
                    "submission requires its assigned task revision",
                )
            })?;
            (
                actor.member_id,
                format!("task:{}:{revision}", request.target_id),
                "completed",
            )
        }
        "cancel-assignment" => {
            let cancellation: CancelAssignment = parse(&request.payload)?;
            let revision = request.expected_task_revision.ok_or_else(|| {
                fail(
                    "integrity_error",
                    "cancellation requires the assigned task revision",
                )
            })?;
            (
                cancellation.member_id,
                format!("task:{}:{revision}", request.target_id),
                "completed",
            )
        }
        "record-answers" | "route-rework" => {
            let recipient = outcome.recipient.ok_or_else(|| {
                fail(
                    "integrity_error",
                    "document assignment requires its assignee",
                )
            })?;
            (
                recipient,
                format!("workflow:{}:document", request.workflow_id),
                "assigned",
            )
        }
        "submit-draft" | "submit-fix" => (
            actor.member_id,
            format!("workflow:{}:document", request.workflow_id),
            "completed",
        ),
        "resume" => {
            let Some(recipient) = outcome.recipient else {
                return Ok(());
            };
            (
                recipient,
                outcome
                    .resume_task_receipt
                    .clone()
                    .unwrap_or_else(|| format!("workflow:{}:document", request.workflow_id)),
                "verified_progress",
            )
        }
        _ => return Ok(()),
    };
    super::wake::observe_assignment(
        conn,
        actor.fleet_id,
        member_id,
        &receipt,
        jiff::Timestamp::now().as_millisecond(),
        observation,
    )
}

pub(crate) fn handle(
    conn: &Connection,
    actor: &Actor,
    operation: &str,
    params: &Value,
    request_id: &str,
) -> Result<Value> {
    match operation {
        "workflow-open" => open(conn, actor, parse(params)?),
        "workflow-view" => view(conn, actor, parse(params)?),
        "workflow-transition" => transition(conn, actor, parse(params)?, request_id),
        _ => Err(fail("unsupported", "unknown workflow operation")),
    }
}

#[cfg(test)]
mod tests {
    use super::{handle, prepare_projection, recover_projection};
    use crate::agent::Actor;
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::broker::members::test_support::{placement, register_member};
    use crate::db::test_support::initialized_file_conn;
    use crate::digest::sha256_hex;
    use rusqlite::{Connection, Transaction, TransactionBehavior};
    use serde_json::{Value, json};
    use std::fs;
    use std::path::PathBuf;

    const APPROVED: &[u8] = b"# Example\n\n**Status**: Approved\n\n**Progress**: 0/1 tasks complete\n\n## Implementation\n\n### Step 1: Record the revision\n\n- [ ] Record the revision. <!-- completed: -->\n";
    const REVIEW_BASE: &str = "0123456789abcdef0123456789abcdef01234567";

    struct Fixture {
        dir: tempfile::TempDir,
        path: PathBuf,
        actor: Actor,
        tester_id: i64,
        workflow_id: i64,
    }

    impl Fixture {
        fn create() -> (Self, Connection) {
            Self::open(APPROVED, |_| REVIEW_BASE.to_owned())
        }

        fn open(
            document: &[u8],
            review_base: impl FnOnce(&std::path::Path) -> String,
        ) -> (Self, Connection) {
            Self::open_with_tdd(document, review_base, None)
        }

        fn open_with_tdd(
            document: &[u8],
            review_base: impl FnOnce(&std::path::Path) -> String,
            tdd_tasks: Option<&[usize]>,
        ) -> (Self, Connection) {
            let dir = tempfile::tempdir().unwrap();
            let mut conn = initialized_file_conn(&dir);
            let (fleet_id, director_id) = create_fleet_fixture(&mut conn, "workflow");
            let tester_id = register_member(&mut conn, fleet_id, "tester", &placement(Some("%1")))
                .unwrap()
                .member_id;
            let actor = Actor {
                fleet_id,
                member_id: director_id,
                director_id,
                run_id: None,
                generation: 1,
                operator: false,
            };
            let repository = dir.path().canonicalize().unwrap().join("repository");
            fs::create_dir(&repository).unwrap();
            let path = repository.join("design-doc.md");
            fs::write(&path, document).unwrap();
            let review_base = review_base(&repository);
            let tx = immediate(&mut conn);
            let mut params = json!({
                "kind": "execute",
                "entry_mode": "execute",
                "path": path,
                "document_condition": {"digest": sha256_hex(document)},
                "review_base": review_base,
            });
            if let Some(tdd_tasks) = tdd_tasks {
                params["tdd_tasks"] = json!(tdd_tasks);
            }
            let opened = handle(&tx, &actor, "workflow-open", &params, "open").unwrap();
            tx.commit().unwrap();
            let workflow_id = opened["workflow_id"].as_i64().unwrap();
            (
                Self {
                    dir,
                    path,
                    actor,
                    tester_id,
                    workflow_id,
                },
                conn,
            )
        }

        fn view(&self, conn: &Connection) -> Value {
            handle(
                conn,
                &self.actor,
                "workflow-view",
                &json!({"workflow_id": self.workflow_id}),
                "view",
            )
            .unwrap()
        }

        fn member(&self, conn: &mut Connection, role: &str, pane: &str) -> Actor {
            Actor {
                member_id: register_member(conn, self.actor.fleet_id, role, &placement(Some(pane)))
                    .unwrap()
                    .member_id,
                ..self.actor.clone()
            }
        }

        fn workflow_action(&self, view: &Value, action: &str, payload: Value) -> Value {
            json!({
                "workflow_id": self.workflow_id,
                "target_id": self.workflow_id,
                "expected_workflow_revision": view["revision"],
                "expected_document_revision": view["document_revision"],
                "action": action,
                "payload": payload,
            })
        }

        fn assignment(&self, view: &Value) -> Value {
            let tasks = view["tasks"].as_array().unwrap();
            assert_eq!(tasks.len(), 1);
            json!({
                "action": "assign-task",
                "workflow_id": self.workflow_id,
                "target_id": tasks[0]["task_id"].as_i64().unwrap(),
                "expected_workflow_revision": view["revision"].as_i64().unwrap(),
                "expected_task_revision": tasks[0]["revision"].as_i64().unwrap(),
                "payload": {"member_id": self.tester_id, "role": "tester"},
            })
        }

        fn outbox(&self, conn: &Connection) -> Vec<i64> {
            conn.prepare(
                "SELECT sequence FROM agent_outbox WHERE workflow_id = ?1 ORDER BY sequence",
            )
            .unwrap()
            .query_map([self.workflow_id], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
        }

        fn rejects(
            &self,
            conn: &mut Connection,
            actor: &Actor,
            params: &Value,
            case: &str,
            expected_error: &str,
        ) {
            let before = self.view(conn);
            let outbox = self.outbox(conn);
            let bytes = fs::read(&self.path).unwrap();
            let refusal = self.transition(conn, actor, params, case).unwrap_err();
            assert!(
                refusal.message().contains(expected_error),
                "{case}: {refusal}"
            );
            assert_eq!(self.view(conn), before, "{case}");
            assert_eq!(self.outbox(conn), outbox, "{case}");
            assert_eq!(fs::read(&self.path).unwrap(), bytes, "{case}");
        }

        fn transition(
            &self,
            conn: &mut Connection,
            actor: &Actor,
            params: &Value,
            request_id: &str,
        ) -> crate::error::Result<Value> {
            let tx = immediate(conn);
            let result = handle(&tx, actor, "workflow-transition", params, request_id)?;
            tx.commit()?;
            Ok(result)
        }
    }

    fn immediate(conn: &mut Connection) -> Transaction<'_> {
        conn.transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap()
    }

    #[test]
    fn execute_tdd_requires_completed_tests_and_director_approved_test_commit() {
        use crate::agent::evidence;

        let (fixture, mut conn) =
            Fixture::open_with_tdd(APPROVED, |_| REVIEW_BASE.to_owned(), Some(&[1]));
        let tester = Actor {
            member_id: fixture.tester_id,
            ..fixture.actor.clone()
        };
        let programmer = fixture.member(&mut conn, "programmer", "%2");
        let tester_report =
            evidence::publish(&conn, &tester, "report", "director", b"Tests ready").unwrap();
        let assignment = |view: &Value, commit: Option<&str>| {
            let mut request = fixture.assignment(view);
            request["payload"] = json!({
                "role": "programmer",
                "member_id": programmer.member_id,
                "approved_test_commit": commit,
            });
            request
        };
        let initial = fixture.view(&conn);
        fixture.rejects(
            &mut conn,
            &fixture.actor,
            &assignment(&initial, Some(REVIEW_BASE)),
            "programmer-before-tester",
            "conflict",
        );
        fixture
            .transition(
                &mut conn,
                &fixture.actor,
                &fixture.assignment(&initial),
                "assign-tester",
            )
            .unwrap();
        let assigned = fixture.view(&conn);
        fixture.rejects(
            &mut conn,
            &fixture.actor,
            &assignment(&assigned, Some(REVIEW_BASE)),
            "programmer-before-test-submission",
            "conflict",
        );
        let mut submit = fixture.assignment(&assigned);
        submit["action"] = json!("submit-task");
        submit["payload"] = json!({"evidence_ids": [tester_report]});
        fixture
            .transition(&mut conn, &tester, &submit, "submit-tests")
            .unwrap();

        let tested = fixture.view(&conn);
        let mut accept = fixture.assignment(&tested);
        accept["action"] = json!("accept-task");
        accept["payload"] = submit["payload"].clone();
        fixture.rejects(
            &mut conn,
            &fixture.actor,
            &accept,
            "accept-tests-as-implementation",
            "conflict",
        );
        fixture.rejects(
            &mut conn,
            &fixture.actor,
            &assignment(&tested, None),
            "handoff-without-approved-test-commit",
            "conflict",
        );
        fixture
            .transition(
                &mut conn,
                &fixture.actor,
                &assignment(&tested, Some(REVIEW_BASE)),
                "handoff-with-approved-test-commit",
            )
            .unwrap();
        let programmed = fixture.view(&conn);
        assert_eq!(programmed["tasks"][0]["state"], "assigned");
        assert_eq!(programmed["tasks"][0]["role"], "programmer");
        assert_eq!(programmed["tasks"][0]["member_id"], programmer.member_id);
        assert_eq!(programmed["tasks"][0]["approved_test_commit"], REVIEW_BASE);
    }

    #[test]
    fn assigned_execute_tester_blocks_until_director_resumes_with_evidence() {
        use crate::agent::evidence;

        let (fixture, mut conn) = Fixture::create();
        let tester = Actor {
            member_id: fixture.tester_id,
            ..fixture.actor.clone()
        };
        let initial = fixture.view(&conn);
        fixture
            .transition(
                &mut conn,
                &fixture.actor,
                &fixture.assignment(&initial),
                "assign-tester",
            )
            .unwrap();
        let assigned = fixture.view(&conn);
        let failure = evidence::publish(
            &conn,
            &tester,
            "report",
            "director",
            b"Fixture dependency missing",
        )
        .unwrap();
        let block = fixture.workflow_action(&assigned, "block", json!({"evidence_ids": [failure]}));
        fixture
            .transition(&mut conn, &tester, &block, "block")
            .unwrap();
        let blocked = fixture.view(&conn);
        assert_eq!(blocked["phase"], "blocked");
        assert_eq!(blocked["tasks"], assigned["tasks"]);
        assert_eq!(blocked["blocker"]["prior_phase"], "execute");
        assert_eq!(blocked["blocker"]["reported_by"], tester.member_id);
        assert_eq!(blocked["blocker"]["details"], block["payload"]);
        let duplicate =
            fixture.workflow_action(&blocked, "block", json!({"evidence_ids": [failure]}));
        fixture.rejects(
            &mut conn,
            &tester,
            &duplicate,
            "replace-blocker",
            "conflict",
        );
        let resume =
            fixture.workflow_action(&blocked, "resume", json!({"evidence_ids": [failure]}));
        fixture.rejects(&mut conn, &tester, &resume, "tester-resume", "forbidden");
        let resolution = evidence::publish(
            &conn,
            &fixture.actor,
            "report",
            "director",
            b"Fixture dependency restored",
        )
        .unwrap();
        let resume =
            fixture.workflow_action(&blocked, "resume", json!({"evidence_ids": [resolution]}));
        fixture
            .transition(&mut conn, &fixture.actor, &resume, "resume")
            .unwrap();
        let resumed = fixture.view(&conn);
        assert_eq!(resumed["phase"], "execute");
        assert_eq!(resumed["tasks"], assigned["tasks"]);
        assert!(resumed["blocker"].is_null());
        assert_eq!(
            resumed["revision"].as_i64().unwrap(),
            blocked["revision"].as_i64().unwrap() + 1
        );
    }

    #[test]
    fn mismatched_workflow_or_task_revision_preserves_assignment_and_outbox() {
        let (fixture, mut conn) = Fixture::create();
        let initial_view = fixture.view(&conn);
        let initial_outbox = fixture.outbox(&conn);
        let params = fixture.assignment(&initial_view);
        for key in ["expected_workflow_revision", "expected_task_revision"] {
            let mut mismatched = params.clone();
            mismatched[key] = json!(params[key].as_i64().unwrap() + 1);
            let tx = immediate(&mut conn);
            let error =
                handle(&tx, &fixture.actor, "workflow-transition", &mismatched, key).unwrap_err();
            assert!(error.message().contains("conflict"), "{key}: {error}");
            tx.rollback().unwrap();
            assert_eq!(fixture.view(&conn), initial_view, "{key}");
            assert_eq!(fixture.outbox(&conn), initial_outbox, "{key}");
        }

        let tx = immediate(&mut conn);
        let assigned = handle(
            &tx,
            &fixture.actor,
            "workflow-transition",
            &params,
            "assign",
        )
        .unwrap();
        tx.commit().unwrap();

        let current = fixture.view(&conn);
        let current_params = fixture.assignment(&current);
        let outbox = fixture.outbox(&conn);
        let sequence = assigned["outbox_sequence"].as_i64().unwrap();
        assert_eq!(outbox, [initial_outbox, vec![sequence]].concat());
        assert_eq!(current["revision"], assigned["revision"]);
        assert_eq!(
            current["revision"].as_i64().unwrap(),
            initial_view["revision"].as_i64().unwrap() + 1
        );
        assert_eq!(
            current_params["expected_task_revision"].as_i64().unwrap(),
            params["expected_task_revision"].as_i64().unwrap() + 1
        );
        assert_eq!(current_params["target_id"], params["target_id"]);
    }

    #[test]
    fn workflow_transition_and_wake_commit_together() {
        let (fixture, mut conn) = Fixture::create();
        let initial_view = fixture.view(&conn);
        let initial_outbox = fixture.outbox(&conn);
        let params = fixture.assignment(&initial_view);
        let tx = immediate(&mut conn);
        let assigned = handle(
            &tx,
            &fixture.actor,
            "workflow-transition",
            &params,
            "assign",
        )
        .unwrap();
        let sequence = assigned["outbox_sequence"].as_i64().unwrap();
        assert!(fixture.outbox(&tx).contains(&sequence));
        tx.rollback().unwrap();

        assert_eq!(fixture.view(&conn), initial_view);
        assert_eq!(fixture.outbox(&conn), initial_outbox);
    }

    #[test]
    fn projection_recovers_from_both_crash_windows_and_preserves_external_edits() {
        const NEW: &[u8] =
            b"# Example\n\n**Status**: Approved\n\n**Progress**: 1/1 tasks complete\n";
        const EXTERNAL: &[u8] = b"# Edited outside CAFleet\n";
        let cases = [
            ("before replacement", None, false, NEW),
            ("after replacement", Some(NEW), false, NEW),
            ("external edit", Some(EXTERNAL), true, EXTERNAL),
        ];
        for (name, replacement, conflict, expected) in cases {
            let (fixture, mut conn) = Fixture::create();
            let old = fs::read(&fixture.path).unwrap();
            let tx = immediate(&mut conn);
            prepare_projection(&tx, fixture.workflow_id, &sha256_hex(&old), NEW)
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            tx.commit().unwrap();
            assert_eq!(fs::read(&fixture.path).unwrap(), old, "{name}");
            drop(conn);

            if let Some(bytes) = replacement {
                fs::write(&fixture.path, bytes).unwrap();
            }
            let conn = initialized_file_conn(&fixture.dir);
            let result = recover_projection(&conn, fixture.workflow_id);
            if conflict {
                let error = result.unwrap_err();
                assert!(error.message().contains("conflict"), "{name}: {error}");
            } else {
                result.unwrap_or_else(|error| panic!("{name}: {error}"));
            }
            assert_eq!(fs::read(&fixture.path).unwrap(), expected, "{name}");
        }
    }

    #[test]
    fn checkpoint_replays_only_unconsumed_events_until_its_generation_changes() {
        let (mut fixture, mut conn) = Fixture::create();
        let view = fixture.view(&conn);
        let assigned = fixture
            .transition(
                &mut conn,
                &fixture.actor,
                &fixture.assignment(&view),
                "assign",
            )
            .unwrap();
        let consumed = assigned["revision"].as_i64().unwrap();
        let state = json!({
            "consumed_through": consumed,
            "pending_decision_ids": ["decision-1"],
            "ownership": [fixture.tester_id],
            "unresolved_receipt_ids": ["receipt-1"],
            "next_action": "inspect receipt",
            "advisory_note": "Check the original.",
        });
        let mut params = json!({
            "workflow_id": fixture.workflow_id,
            "target_id": fixture.workflow_id,
            "action": "checkpoint",
            "expected_workflow_revision": consumed,
            "payload": state,
        });
        let saved = fixture
            .transition(&mut conn, &fixture.actor, &params, "checkpoint")
            .unwrap();
        drop(conn);

        let mut conn = initialized_file_conn(&fixture.dir);
        let resumed = fixture.view(&conn);
        assert_eq!(resumed["checkpoint"]["status"], "current");
        assert_eq!(resumed["checkpoint"]["state"], state);
        assert_eq!(resumed["events"]["records"].as_array().unwrap().len(), 1);
        assert_eq!(
            resumed["events"]["records"][0]["sequence"],
            saved["revision"]
        );
        assert_eq!(resumed["events"]["records"][0]["action"], "checkpoint");

        params["expected_workflow_revision"] = saved["revision"].clone();
        params["payload"]["consumed_through"] = json!(consumed - 1);
        let refusal = fixture
            .transition(&mut conn, &fixture.actor, &params, "rewind")
            .unwrap_err();
        assert!(refusal.message().contains("invalid_request"), "{refusal}");
        assert_eq!(fixture.view(&conn), resumed);

        fixture.actor.generation += 1;
        let successor = fixture.view(&conn);
        assert_eq!(successor["checkpoint"], json!({"status": "stale"}));
        assert_eq!(successor["events"]["records"][0]["action"], "assign-task");

        fixture.actor.generation -= 1;
        conn.execute(
            "INSERT INTO agent_capabilities(fleet_id, name, generation, state)
             VALUES (?1, 'workflow', 1, 'enabled')",
            [fixture.actor.fleet_id],
        )
        .unwrap();
        let after_capability_change = fixture.view(&conn);
        assert_eq!(
            after_capability_change["checkpoint"],
            successor["checkpoint"]
        );
        assert_eq!(after_capability_change["events"], successor["events"]);
    }

    fn git(repository: &std::path::Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(repository)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "user.name=Workflow Fixture",
                "-c",
                "user.email=workflow@example.test",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn execute_repository() -> (Fixture, Connection) {
        Fixture::open(APPROVED, |repository| {
            git(repository, &["init", "--quiet"]);
            git(repository, &["add", "design-doc.md"]);
            git(
                repository,
                &["commit", "--quiet", "-m", "Create workflow fixture"],
            );
            git(repository, &["rev-parse", "HEAD"]).trim().to_owned()
        })
    }

    fn snapshot(
        conn: &Connection,
        actor: &Actor,
        repository: &std::path::Path,
        base: &Value,
    ) -> String {
        crate::agent::context::handle(
            conn,
            actor,
            "repo-query",
            &json!({"kind": "snapshot", "repository": repository, "base": base}),
            "test-snapshot",
        )
        .unwrap()["snapshot_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn execute_finalization_requires_current_verification_review_and_user_approval() {
        use crate::agent::evidence;

        let (fixture, mut conn) = execute_repository();
        let programmer = fixture.member(&mut conn, "programmer", "%2");
        let verifier = fixture.member(&mut conn, "verifier", "%3");
        let reviewer = fixture.member(&mut conn, "reviewer", "%4");
        let repository = fixture.path.parent().unwrap();
        fs::write(
            repository.join(".git/info/exclude"),
            "/.design-doc.md.cafleet.lock\n",
        )
        .unwrap();
        let change = repository.join("change.txt");
        fs::write(&change, "implemented behavior\n").unwrap();
        let initial = fixture.view(&conn);
        let mut assignment = fixture.assignment(&initial);
        assignment["payload"] = json!({"role": "programmer", "member_id": programmer.member_id});
        fixture
            .transition(&mut conn, &fixture.actor, &assignment, "assign-programmer")
            .unwrap();
        let assigned = fixture.view(&conn);
        let patch = evidence::publish(
            &conn,
            &programmer,
            "report",
            "director",
            b"Implementation ready",
        )
        .unwrap();
        let mut submit = fixture.assignment(&assigned);
        submit["action"] = json!("submit-task");
        submit["payload"] = json!({"evidence_ids": [patch]});
        fixture
            .transition(&mut conn, &programmer, &submit, "submit-implementation")
            .unwrap();
        let submitted = fixture.view(&conn);
        let mut accept = fixture.assignment(&submitted);
        accept["action"] = json!("accept-task");
        accept["payload"] = submit["payload"].clone();
        fixture
            .transition(&mut conn, &fixture.actor, &accept, "accept-implementation")
            .unwrap();
        recover_projection(&conn, fixture.workflow_id).unwrap();

        let accepted = fixture.view(&conn);
        assert_eq!(accepted["tasks"][0]["state"], "accepted");
        let accepted_document = fs::read_to_string(&fixture.path).unwrap();
        assert!(accepted_document.contains("**Progress**: 1/1 tasks complete"));
        assert!(accepted_document.contains("- [x] Record the revision."));
        let current_snapshot =
            snapshot(&conn, &fixture.actor, repository, &accepted["review_base"]);
        let implementation = json!({
            "repository": repository,
            "snapshot_id": current_snapshot,
            "implementation_revision": accepted["implementation"]["revision"],
        });
        let review_report = evidence::publish(
            &conn,
            &reviewer,
            "report",
            "director",
            b"Independent full review",
        )
        .unwrap();
        let mut review = fixture.workflow_action(
            &accepted,
            "record-review",
            json!({
                "coverage": "full",
                "outcome": "approved",
                "evidence_id": review_report,
                "implementation": implementation,
                "paths": ["change.txt"],
                "requirements": ["Record the revision"],
                "dependencies": {},
                "open_finding_paths": [],
            }),
        );
        fixture.rejects(
            &mut conn,
            &fixture.actor,
            &review,
            "director-self-review",
            "forbidden",
        );
        fixture.rejects(
            &mut conn,
            &reviewer,
            &review,
            "partial-full-review",
            "conflict",
        );
        let paths = json!(["change.txt", "design-doc.md"]);
        review["payload"]["paths"] = paths.clone();
        fixture
            .transition(&mut conn, &reviewer, &review, "record-independent-review")
            .unwrap();
        let reviewed = fixture.view(&conn);
        let approval = json!({
            "authorization": "I approve this exact implementation.",
            "implementation_snapshot_id": current_snapshot,
            "implementation_revision": accepted["implementation"]["revision"],
        });
        fixture.rejects(
            &mut conn,
            &fixture.actor,
            &fixture.workflow_action(&reviewed, "record-user-approval", approval.clone()),
            "approve-without-verification",
            "conflict",
        );
        let verification_report = evidence::publish(
            &conn,
            &verifier,
            "report",
            "director",
            b"Verification report",
        )
        .unwrap();
        let check = |scope: Value| {
            serde_json::to_vec(&json!({
                "command": ["mise", "//:test", "fixture"],
                "exit_code": 0,
                "failed": [],
                "output_truncated": false,
                "missing_coverage": [],
                "covered_scope": scope,
            }))
            .unwrap()
        };
        let partial_check = evidence::publish(
            &conn,
            &verifier,
            "report",
            "director",
            &check(json!(["change.txt"])),
        )
        .unwrap();
        let full_check =
            evidence::publish(&conn, &verifier, "report", "director", &check(paths)).unwrap();
        let mut verification = json!({
            "outcome": "pass",
            "evidence_ids": [verification_report],
            "check_evidence_ids": [partial_check],
            "implementation": implementation,
        });
        fixture.rejects(
            &mut conn,
            &verifier,
            &fixture.workflow_action(&reviewed, "record-verification", verification.clone()),
            "partial-verification",
            "conflict",
        );
        verification["check_evidence_ids"] = json!([full_check]);
        fixture
            .transition(
                &mut conn,
                &verifier,
                &fixture.workflow_action(&reviewed, "record-verification", verification.clone()),
                "record-verification",
            )
            .unwrap();
        let verified = fixture.view(&conn);
        let mut stale_approval = approval.clone();
        stale_approval["implementation_revision"] =
            json!(accepted["implementation"]["revision"].as_i64().unwrap() - 1);
        fixture.rejects(
            &mut conn,
            &fixture.actor,
            &fixture.workflow_action(&verified, "record-user-approval", stale_approval),
            "approve-stale-implementation-revision",
            "conflict",
        );
        fixture
            .transition(
                &mut conn,
                &fixture.actor,
                &fixture.workflow_action(&verified, "record-user-approval", approval),
                "record-current-user-approval",
            )
            .unwrap();
        let approved = fixture.view(&conn);
        assert_eq!(approved["gates"]["user_approval"], true);
        let finalize = fixture.workflow_action(&approved, "finalize-execute", json!({}));
        fixture.rejects(
            &mut conn,
            &reviewer,
            &finalize,
            "reviewer-finalization",
            "forbidden",
        );
        fs::write(&change, "unreviewed edit\n").unwrap();
        fixture.rejects(
            &mut conn,
            &fixture.actor,
            &finalize,
            "finalize-after-worktree-edit",
            "conflict",
        );
        fs::write(&change, "implemented behavior\n").unwrap();
        fixture
            .transition(
                &mut conn,
                &fixture.actor,
                &finalize,
                "finalize-approved-snapshot",
            )
            .unwrap();
        recover_projection(&conn, fixture.workflow_id).unwrap();
        assert_eq!(fixture.view(&conn)["phase"], "finalized");
        assert_eq!(
            fs::read_to_string(&fixture.path).unwrap(),
            accepted_document.replacen("**Status**: Approved", "**Status**: Complete", 1)
        );
    }

    #[test]
    fn execute_review_binds_live_snapshot_and_expires_on_task_submission() {
        use crate::agent::evidence;

        let (fixture, mut conn) = execute_repository();
        let reviewer = fixture.member(&mut conn, "reviewer", "%2");
        let repository = fixture.path.parent().unwrap();
        fs::write(repository.join("change.txt"), "first change\n").unwrap();
        let start = fixture.view(&conn);
        let assignment = fixture.assignment(&start);
        fixture
            .transition(&mut conn, &fixture.actor, &assignment, "assign")
            .unwrap();
        let assigned = fixture.view(&conn);
        let review_evidence = evidence::publish(
            &conn,
            &reviewer,
            "report",
            "director",
            b"Full review of change.txt",
        )
        .unwrap();
        let old_snapshot = snapshot(&conn, &reviewer, repository, &assigned["review_base"]);
        fs::write(repository.join("change.txt"), "changed after inspection\n").unwrap();
        let current_snapshot = snapshot(&conn, &reviewer, repository, &assigned["review_base"]);
        assert_ne!(old_snapshot, current_snapshot);
        let mut review = json!({
            "workflow_id": fixture.workflow_id,
            "target_id": fixture.workflow_id,
            "action": "record-review",
            "expected_workflow_revision": assigned["revision"],
            "expected_document_revision": assigned["document_revision"],
            "payload": {
                "coverage": "full", "outcome": "approved", "evidence_id": review_evidence,
                "implementation": {
                    "repository": repository, "snapshot_id": old_snapshot,
                    "implementation_revision": assigned["implementation"]["revision"],
                },
                "paths": ["change.txt"], "requirements": ["Record the revision"],
                "dependencies": {}, "open_finding_paths": [],
            },
        });
        let refusal = fixture
            .transition(&mut conn, &reviewer, &review, "stale-snapshot")
            .unwrap_err();
        assert!(
            refusal.message().contains("current repository snapshot"),
            "{refusal}"
        );
        assert_eq!(fixture.view(&conn), assigned);

        review["payload"]["implementation"]["snapshot_id"] = json!(current_snapshot);
        fixture
            .transition(&mut conn, &reviewer, &review, "review-current")
            .unwrap();
        let reviewed = fixture.view(&conn);
        assert_eq!(
            reviewed["implementation"]["reviewed_snapshot"],
            current_snapshot
        );
        assert_eq!(reviewed["gates"]["independent_review"], true);

        let tester = Actor {
            member_id: fixture.tester_id,
            ..fixture.actor.clone()
        };
        let report =
            evidence::publish(&conn, &tester, "report", "director", b"Task submission").unwrap();
        let submit = json!({
            "workflow_id": fixture.workflow_id,
            "target_id": reviewed["tasks"][0]["task_id"],
            "action": "submit-task",
            "expected_workflow_revision": reviewed["revision"],
            "expected_task_revision": reviewed["tasks"][0]["revision"],
            "payload": {"evidence_ids": [report]},
        });
        fixture
            .transition(&mut conn, &tester, &submit, "submit")
            .unwrap();
        let submitted = fixture.view(&conn);
        assert_eq!(
            submitted["implementation"]["revision"].as_i64().unwrap(),
            reviewed["implementation"]["revision"].as_i64().unwrap() + 1
        );
        assert_eq!(
            submitted["implementation"]["reviewed_snapshot"],
            Value::Null
        );
        assert_eq!(submitted["gates"]["independent_review"], false);

        review["expected_workflow_revision"] = submitted["revision"].clone();
        let refusal = fixture
            .transition(&mut conn, &reviewer, &review, "stale-revision")
            .unwrap_err();
        assert!(
            refusal
                .message()
                .contains("implementation revision differs"),
            "{refusal}"
        );
        assert_eq!(fixture.view(&conn), submitted);
    }

    #[test]
    fn execute_finding_routes_to_programmer_and_fixed_snapshot_requires_recheck() {
        use crate::agent::evidence;

        let (fixture, mut conn) = execute_repository();
        let reviewer = fixture.member(&mut conn, "reviewer", "%2");
        let programmer = fixture.member(&mut conn, "programmer", "%3");
        let repository = fixture.path.parent().unwrap();
        let change = repository.join("change.txt");
        fs::write(&change, "broken behavior\n").unwrap();
        let initial = fixture.view(&conn);
        let before = snapshot(&conn, &reviewer, repository, &initial["review_base"]);
        let report = evidence::publish(
            &conn,
            &reviewer,
            "report",
            "director",
            b"F-1: change.txt contains broken behavior.",
        )
        .unwrap();
        let mut review = json!({
            "coverage": "full",
            "outcome": "findings",
            "evidence_id": report,
            "implementation": {
                "repository": repository, "snapshot_id": before,
                "implementation_revision": initial["implementation"]["revision"],
            },
            "paths": ["change.txt"],
            "requirements": ["Record the revision"],
            "dependencies": {},
            "open_finding_paths": ["change.txt"],
            "findings": [{"finding_id": "F-1", "path": "change.txt"}],
        });
        fixture
            .transition(
                &mut conn,
                &reviewer,
                &fixture.workflow_action(&initial, "record-review", review.clone()),
                "record-finding",
            )
            .unwrap();
        let found = fixture.view(&conn);
        let route = fixture.workflow_action(
            &found,
            "route-rework",
            json!({"member_id": programmer.member_id, "role": "programmer", "finding_id": "F-1"}),
        );
        fixture
            .transition(&mut conn, &fixture.actor, &route, "route-finding")
            .unwrap();
        let routed = fixture.view(&conn);
        assert_eq!(routed["phase"], "rework");

        fs::write(&change, "corrected behavior\n").unwrap();
        let fixed = snapshot(&conn, &programmer, repository, &initial["review_base"]);
        assert_ne!(fixed, before);
        let patch =
            evidence::publish(&conn, &programmer, "report", "director", b"F-1 fixed.").unwrap();
        let mut submit = fixture.workflow_action(
            &routed,
            "submit-fix",
            json!({
                "finding_id": "F-1",
                "evidence_ids": [patch],
                "implementation": {
                    "repository": repository, "snapshot_id": fixed,
                    "implementation_revision": routed["implementation"]["revision"],
                },
            }),
        );
        fixture
            .transition(&mut conn, &fixture.actor, &submit, "wrong-assignee")
            .unwrap_err();
        submit["payload"]["implementation"]["snapshot_id"] = json!(before);
        fixture
            .transition(&mut conn, &programmer, &submit, "old-snapshot")
            .unwrap_err();
        assert_eq!(fixture.view(&conn), routed);

        submit["payload"]["implementation"]["snapshot_id"] = json!(fixed);
        fixture
            .transition(&mut conn, &programmer, &submit, "submit-finding-fix")
            .unwrap();
        let submitted = fixture.view(&conn);
        assert_eq!(submitted["phase"], "execute");
        assert_eq!(
            submitted["implementation"]["revision"].as_i64().unwrap(),
            routed["implementation"]["revision"].as_i64().unwrap() + 1
        );
        assert_eq!(submitted["gates"]["independent_review"], false);
        assert_eq!(submitted["gates"]["current_verification"], false);
        assert_eq!(submitted["gates"]["user_approval"], false);

        let recheck =
            evidence::publish(&conn, &reviewer, "report", "director", b"F-1 rechecked.").unwrap();
        review["outcome"] = json!("approved");
        review["evidence_id"] = json!(recheck);
        review["findings"] = json!([]);
        review["open_finding_paths"] = json!([]);
        review["implementation"]["snapshot_id"] = json!(fixed);
        review["implementation"]["implementation_revision"] =
            submitted["implementation"]["revision"].clone();
        fixture
            .transition(
                &mut conn,
                &reviewer,
                &fixture.workflow_action(&submitted, "record-review", review),
                "recheck-finding",
            )
            .unwrap();
        assert_eq!(
            fixture.view(&conn)["implementation"]["reviewed_snapshot"],
            fixed
        );
    }

    #[test]
    fn director_mapping_restores_missing_checkbox_identity_after_reordering() {
        let document = String::from_utf8(APPROVED.to_vec())
            .unwrap()
            .replace("0/1 tasks complete", "1/2 tasks complete")
            + "- [x] Preserve the evidence.\n";
        let (fixture, mut conn) = Fixture::open(document.as_bytes(), |_| REVIEW_BASE.to_owned());
        let initial = fixture.view(&conn);
        let first = initial["tasks"][0]["task_id"].as_i64().unwrap();
        let second = initial["tasks"][1]["task_id"].as_i64().unwrap();
        let original_first = "- [ ] Record the revision. <!-- completed: -->";
        let original_second = "- [x] Preserve the evidence.";
        let moved_second = format!("{original_second} <!-- task-id: {second} -->");
        let reordered = document.replace(
            &format!("{original_first}\n{original_second}"),
            &format!("{moved_second}\n{original_first}"),
        );
        fs::write(&fixture.path, &reordered).unwrap();
        let mut mapping = fixture.workflow_action(
            &initial,
            "map-checkboxes",
            json!({
                "document_digest": sha256_hex(reordered.as_bytes()),
                "mappings": [{"ordinal": 1, "task_id": second}, {"ordinal": 2, "task_id": first}],
            }),
        );
        let tester = Actor {
            member_id: fixture.tester_id,
            ..fixture.actor.clone()
        };
        fixture
            .transition(&mut conn, &tester, &mapping, "member-map")
            .unwrap_err();
        let stale = fixture.workflow_action(&initial, "map-checkboxes", {
            let mut payload = mapping["payload"].clone();
            payload["document_digest"] = initial["document_revision"].clone();
            payload
        });
        fixture
            .transition(&mut conn, &fixture.actor, &stale, "stale-map")
            .unwrap_err();
        mapping["payload"]["mappings"][1]["task_id"] = json!(second);
        fixture
            .transition(&mut conn, &fixture.actor, &mapping, "duplicate-map")
            .unwrap_err();
        assert_eq!(fixture.view(&conn)["revision"], initial["revision"]);
        assert_eq!(fs::read_to_string(&fixture.path).unwrap(), reordered);

        mapping["payload"]["mappings"][1]["task_id"] = json!(first);
        fixture
            .transition(&mut conn, &fixture.actor, &mapping, "publish-map")
            .unwrap();
        recover_projection(&conn, fixture.workflow_id).unwrap();
        let published = fs::read_to_string(&fixture.path).unwrap();
        assert_eq!(
            published,
            reordered.replace(
                original_first,
                &format!("{original_first} <!-- task-id: {first} -->")
            )
        );
        let mapped = fixture.view(&conn);
        assert_eq!(
            mapped["document_revision"],
            sha256_hex(published.as_bytes())
        );
        assert_eq!(mapped["tasks"][0]["task_id"], first);
        assert_eq!(mapped["tasks"][1]["task_id"], second);
    }

    mod create {
        use super::*;
        use crate::error::Result;
        use tempfile::TempDir;

        const MARKER: &str = "COMMENT(user-relay): Fix the wording.";
        const REWORK: &str = "Use the revised wording.";
        const APPROVAL: &str = "I approve this exact revision.";

        #[derive(Clone, Copy)]
        enum Role {
            Director,
            Drafter,
            Reviewer,
        }

        struct Resume {
            _dir: TempDir,
            path: PathBuf,
            conn: Connection,
            director: Actor,
            drafter: Actor,
            reviewer: Actor,
            workflow_id: i64,
            request_count: u32,
        }

        impl Resume {
            fn open() -> Self {
                Self::open_existing(
                    "resume",
                    None,
                    &document(&format!("Original wording.\n\n{MARKER}")),
                )
            }

            fn open_existing(mode: &str, choice: Option<&str>, original: &str) -> Self {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("design-doc.md");
                fs::write(&path, original).unwrap();
                let mut conn = initialized_file_conn(&dir);
                let (fleet_id, director_id) = create_fleet_fixture(&mut conn, "create");
                let actor = |member_id| Actor {
                    fleet_id,
                    member_id,
                    director_id,
                    run_id: None,
                    generation: 1,
                    operator: false,
                };
                let director = actor(director_id);
                let drafter = actor(
                    register_member(&mut conn, fleet_id, "drafter", &placement(Some("%1")))
                        .unwrap()
                        .member_id,
                );
                let reviewer = actor(
                    register_member(&mut conn, fleet_id, "reviewer", &placement(Some("%2")))
                        .unwrap()
                        .member_id,
                );
                let tx = immediate(&mut conn);
                let opened = handle(
                    &tx,
                    &director,
                    "workflow-open",
                    &json!({
                        "kind": "create",
                        "entry_mode": mode,
                        "user_choice": choice,
                        "path": path,
                        "document_condition": {"digest": sha256_hex(original.as_bytes())},
                    }),
                    "open-create",
                )
                .unwrap();
                tx.commit().unwrap();
                assert_eq!(fs::read_to_string(&path).unwrap(), original);
                Self {
                    _dir: dir,
                    path,
                    conn,
                    director,
                    drafter,
                    reviewer,
                    workflow_id: opened["workflow_id"].as_i64().unwrap(),
                    request_count: 0,
                }
            }

            fn view(&self) -> Value {
                handle(
                    &self.conn,
                    &self.director,
                    "workflow-view",
                    &json!({"workflow_id": self.workflow_id}),
                    "view",
                )
                .unwrap()
            }

            fn transition(&mut self, role: Role, action: &str, payload: Value) -> Result<Value> {
                self.request_count += 1;
                let view = self.view();
                let actor = match role {
                    Role::Director => &self.director,
                    Role::Drafter => &self.drafter,
                    Role::Reviewer => &self.reviewer,
                };
                let tx = immediate(&mut self.conn);
                let result = handle(
                    &tx,
                    actor,
                    "workflow-transition",
                    &json!({
                        "workflow_id": self.workflow_id,
                        "target_id": self.workflow_id,
                        "action": action,
                        "expected_workflow_revision": view["revision"].as_i64().unwrap(),
                        "expected_document_revision": view["document_revision"].as_str().unwrap(),
                        "payload": payload,
                    }),
                    &format!("{action}-{}", self.request_count),
                )?;
                tx.commit()?;
                Ok(result)
            }

            fn route_marker(&mut self, marker: &str) -> Result<Value> {
                self.transition(
                    Role::Director,
                    "route-rework",
                    json!({"member_id": self.drafter.member_id, "role": "drafter", "marker": marker}),
                )
            }

            fn review(&mut self, role: Role) -> Result<Value> {
                self.transition(
                    role,
                    "record-review",
                    json!({"coverage": "full", "outcome": "approved"}),
                )
            }

            fn approve(&mut self) -> Result<Value> {
                self.transition(
                    Role::Director,
                    "record-user-approval",
                    json!({"authorization": APPROVAL}),
                )
            }

            fn finalize(&mut self) -> Result<Value> {
                self.transition(Role::Drafter, "finalize-create", json!({}))
            }

            fn fix_initial_marker(&mut self) -> String {
                self.route_marker(MARKER).unwrap();
                let fixed = document("Fixed wording.");
                fs::write(&self.path, &fixed).unwrap();
                let payload =
                    json!({"marker": MARKER, "document_digest": sha256_hex(fixed.as_bytes())});
                let before = self.view();
                self.transition(Role::Reviewer, "submit-fix", payload.clone())
                    .unwrap_err();
                assert_eq!(self.view(), before);
                self.transition(Role::Drafter, "submit-fix", payload)
                    .unwrap();
                assert_eq!(
                    self.view()["document_revision"],
                    sha256_hex(fixed.as_bytes())
                );
                fixed
            }
        }

        fn document(body: &str) -> String {
            format!(
                "# Example\n\n**Status**: Approved\n\n**Progress**: 0/1 tasks complete\n\n**Last Updated**: 2026-01-01\n\n## Overview\n\n{body}\n\n## Implementation\n\n### Step 1: Record the revision\n\n- [ ] Record the revision. <!-- completed: -->\n"
            )
        }

        fn assert_finalized(path: &std::path::Path, approved: &str) {
            let actual = fs::read_to_string(path).unwrap();
            let (metadata, body) = actual.split_once("\n## Overview\n").unwrap();
            assert!(metadata.contains("**Status**: Approved\n"));
            assert!(metadata.contains("**Progress**: 0/1 tasks complete\n"));
            assert_eq!(body, approved.split_once("\n## Overview\n").unwrap().1);
        }

        #[test]
        fn existing_create_preserves_bytes_until_an_authorized_draft_is_published() {
            use crate::agent::evidence::publish;

            let original = document("Existing wording.");
            let external = document("Wording changed during clarification.");
            let draft =
                document("New draft wording.").replace("**Status**: Approved", "**Status**: Draft");
            let cases = [
                ("review only", "review_only", "review", None),
                ("fresh rewrite", "fresh", "clarification", None),
                (
                    "fresh rewrite with external edit",
                    "fresh",
                    "clarification",
                    Some(&external),
                ),
            ];
            for (name, mode, phase, edit) in cases {
                let mut workflow = Resume::open_existing(mode, Some(mode), &original);
                let opened = workflow.view();
                assert_eq!(opened["phase"], phase, "{name}");
                assert_eq!(
                    opened["document_revision"],
                    sha256_hex(original.as_bytes()),
                    "{name}"
                );
                let draft_id = publish(
                    &workflow.conn,
                    &workflow.drafter,
                    "report",
                    "director",
                    draft.as_bytes(),
                )
                .unwrap();
                let payload = json!({
                    "document_evidence_id": draft_id,
                    "document_digest": sha256_hex(draft.as_bytes()),
                });
                workflow
                    .transition(Role::Drafter, "submit-draft", payload.clone())
                    .expect_err(name);
                assert_eq!(
                    fs::read_to_string(&workflow.path).unwrap(),
                    original,
                    "{name}"
                );
                if mode == "review_only" {
                    workflow.review(Role::Reviewer).expect(name);
                    assert_eq!(
                        workflow.view()["gates"]["independent_review"],
                        true,
                        "{name}"
                    );
                    assert_eq!(
                        fs::read_to_string(&workflow.path).unwrap(),
                        original,
                        "{name}"
                    );
                    continue;
                }

                let question = publish(
                    &workflow.conn,
                    &workflow.director,
                    "report",
                    "director",
                    b"Which wording should the new draft use?",
                )
                .unwrap();
                let answer = publish(
                    &workflow.conn,
                    &workflow.director,
                    "report",
                    "director",
                    b"Use the new wording.",
                )
                .unwrap();
                if let Some(bytes) = edit {
                    fs::write(&workflow.path, bytes).unwrap();
                }
                workflow
                    .transition(
                        Role::Director,
                        "record-answers",
                        json!({
                            "member_id": workflow.drafter.member_id,
                            "question_evidence_id": question,
                            "answer_evidence_id": answer,
                        }),
                    )
                    .expect(name);
                let authorized = workflow.view();
                assert_eq!(authorized["phase"], "draft", "{name}");
                assert_eq!(
                    authorized["document_revision"], opened["document_revision"],
                    "{name}"
                );
                let prior = edit.unwrap_or(&original);
                assert_eq!(
                    fs::read_to_string(&workflow.path).unwrap(),
                    *prior,
                    "{name}"
                );

                let submitted = workflow.transition(Role::Drafter, "submit-draft", payload);
                if edit.is_some() {
                    let error = submitted.expect_err(name);
                    assert!(error.message().contains("conflict"), "{name}: {error}");
                    assert_eq!(workflow.view(), authorized, "{name}");
                    recover_projection(&workflow.conn, workflow.workflow_id).expect(name);
                    assert_eq!(
                        fs::read_to_string(&workflow.path).unwrap(),
                        *prior,
                        "{name}"
                    );
                    continue;
                }

                submitted.expect(name);
                assert_eq!(
                    fs::read_to_string(&workflow.path).unwrap(),
                    original,
                    "{name}"
                );
                recover_projection(&workflow.conn, workflow.workflow_id).expect(name);
                assert_eq!(fs::read_to_string(&workflow.path).unwrap(), draft, "{name}");
                let published = workflow.view();
                assert_eq!(published["phase"], "review", "{name}");
                assert_eq!(
                    published["document_revision"],
                    sha256_hex(draft.as_bytes()),
                    "{name}"
                );
            }
        }

        #[test]
        fn resume_routes_the_bound_marker_and_requires_independent_review_and_user_approval() {
            let mut resume = Resume::open();
            let original_view = resume.view();
            resume
                .route_marker("COMMENT(user-relay): Unrelated.")
                .unwrap_err();
            assert_eq!(resume.view(), original_view);
            resume.approve().unwrap_err();

            let fixed = resume.fix_initial_marker();
            let fixed_view = resume.view();
            resume.review(Role::Drafter).unwrap_err();
            resume.approve().unwrap_err();
            assert_eq!(resume.view(), fixed_view);

            resume.review(Role::Reviewer).unwrap();
            resume.finalize().unwrap_err();
            resume.approve().unwrap();
            resume.finalize().unwrap();
            assert_finalized(&resume.path, &fixed);
        }

        #[test]
        fn create_finding_routes_to_drafter_and_fixed_document_requires_recheck() {
            let mut resume = Resume::open();
            resume.fix_initial_marker();
            let report = crate::agent::evidence::publish(
                &resume.conn,
                &resume.reviewer,
                "report",
                "director",
                b"F-1: clarify the document wording.",
            )
            .unwrap();
            resume
                .transition(
                    Role::Reviewer,
                    "record-review",
                    json!({
                        "coverage": "full", "outcome": "findings", "evidence_id": report,
                        "findings": [{"finding_id": "F-1"}],
                    }),
                )
                .unwrap();
            let reviewed = resume.view();
            let mut route = json!({
                "member_id": resume.drafter.member_id, "role": "drafter", "finding_id": "F-2",
            });
            resume
                .transition(Role::Director, "route-rework", route.clone())
                .unwrap_err();
            assert_eq!(resume.view(), reviewed);
            route["finding_id"] = json!("F-1");
            resume
                .transition(Role::Director, "route-rework", route)
                .unwrap();
            assert_eq!(resume.view()["phase"], "rework");

            let fixed = document("Clarified wording.");
            let digest = sha256_hex(fixed.as_bytes());
            fs::write(&resume.path, &fixed).unwrap();
            let mut submit = json!({"finding_id": "F-2", "document_digest": digest});
            resume
                .transition(Role::Drafter, "submit-fix", submit.clone())
                .unwrap_err();
            submit["finding_id"] = json!("F-1");
            resume
                .transition(Role::Drafter, "submit-fix", submit)
                .unwrap();
            let submitted = resume.view();
            assert_eq!(submitted["phase"], "review");
            assert_eq!(submitted["document_revision"], digest);
            assert_eq!(submitted["gates"]["independent_review"], false);
            resume.approve().unwrap_err();

            resume.review(Role::Reviewer).unwrap();
            resume.approve().unwrap();
            assert_eq!(resume.view()["gates"]["user_approval"], true);
        }

        #[test]
        fn new_document_revision_requires_fresh_review_and_user_approval() {
            let mut resume = Resume::open();
            resume.fix_initial_marker();
            resume.review(Role::Reviewer).unwrap();
            resume.approve().unwrap();

            resume
                .transition(
                    Role::Director,
                    "route-rework",
                    json!({
                        "member_id": resume.drafter.member_id,
                        "role": "drafter",
                        "user_request": REWORK,
                    }),
                )
                .unwrap();
            resume.finalize().unwrap_err();
            let revised = document("Revised wording.");
            fs::write(&resume.path, &revised).unwrap();
            resume
                .transition(
                    Role::Drafter,
                    "submit-fix",
                    json!({
                        "user_request": REWORK,
                        "document_digest": sha256_hex(revised.as_bytes()),
                    }),
                )
                .unwrap();
            let revised_view = resume.view();
            assert_eq!(
                revised_view["document_revision"],
                sha256_hex(revised.as_bytes())
            );
            resume.approve().unwrap_err();
            assert_eq!(resume.view(), revised_view);

            resume.review(Role::Reviewer).unwrap();
            resume.finalize().unwrap_err();
            resume.approve().unwrap();
            resume.finalize().unwrap();
            assert_finalized(&resume.path, &revised);
        }
    }
}
