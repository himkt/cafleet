use super::{Actor, fail};
use crate::broker::runtime::RunRecord;
use crate::coding_agent::{CodingAgent, SpawnProbe, coding_agent};
use crate::digest::sha256_hex;
use crate::error::Result;
use crate::runtime::system::{BoundedFailure, SystemProbe, run_until_exit};
use rusqlite::{Connection, OptionalExtension, named_params, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

const CATALOG: &str = include_str!("../../assets/skills/cafleet/coding-agents.md");
const STARTUP: &str = include_str!("../../assets/skills/cafleet/managed-startup.md");
const CORE: &str = include_str!("../../assets/skills/cafleet/SKILL.md");
const MANIFEST_VERSION: u32 = 2;

pub(crate) const SCHEMA: &str = "
CREATE TABLE agent_spawn_plans (
    plan_id INTEGER PRIMARY KEY AUTOINCREMENT,
    fleet_id INTEGER NOT NULL REFERENCES fleets(fleet_id),
    director_id INTEGER NOT NULL REFERENCES members(member_id),
    owner_generation INTEGER NOT NULL,
    capability_generation INTEGER NOT NULL,
    workflow_id INTEGER NOT NULL REFERENCES agent_workflows(workflow_id),
    workflow_revision INTEGER NOT NULL,
    task_id INTEGER,
    task_revision INTEGER,
    prompt_evidence_id TEXT NOT NULL,
    assignment_evidence_id TEXT,
    audit TEXT NOT NULL,
    audit_digest TEXT NOT NULL,
    CHECK ((task_id IS NULL) = (task_revision IS NULL))
) STRICT;
CREATE TABLE agent_spawn_admissions (
    plan_id INTEGER PRIMARY KEY REFERENCES agent_spawn_plans(plan_id) ON DELETE CASCADE,
    member_id INTEGER NOT NULL REFERENCES members(member_id),
    run_id INTEGER NOT NULL UNIQUE REFERENCES member_runs(run_id),
    startup_digest TEXT NOT NULL,
    assignment_message_id INTEGER REFERENCES messages(message_id)
) STRICT;";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    workflow_id: i64,
    expected_revision: i64,
    role: String,
    prompt_evidence_id: String,
    assignment_evidence_id: Option<String>,
    task_id: Option<i64>,
    expected_task_revision: Option<i64>,
    approved_test_commit: Option<String>,
    backend: Option<CodingAgent>,
    model: Option<String>,
    effort: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReuseRequest {
    workflow_id: i64,
    expected_revision: i64,
    task_id: i64,
    expected_task_revision: i64,
    role: String,
    backend: CodingAgent,
    required_input_tokens: u64,
    observation: Option<ContextObservation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextObservation {
    run_id: i64,
    remaining_tokens: u64,
}

pub(super) struct ReuseBinding<'a> {
    pub(super) workflow_id: i64,
    pub(super) workflow_revision: i64,
    pub(super) task_id: Option<i64>,
    pub(super) task_revision: Option<i64>,
    pub(super) member_id: Option<i64>,
    pub(super) run_id: Option<i64>,
    pub(super) role: &'a str,
    pub(super) backend: CodingAgent,
    pub(super) prefix_digest: &'a str,
}

#[derive(Serialize, Deserialize)]
struct Audit {
    version: u32,
    fragments: Vec<String>,
    role: String,
    source: String,
    backend: String,
    model_reference: Option<String>,
    model: String,
    effort: Option<String>,
    permission_mode: String,
    prefix_digest: String,
    prompt_digest: String,
    approved_test_commit: Option<String>,
}

fn key(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn catalog_rows() -> impl Iterator<Item = (&'static str, &'static str)> {
    CATALOG.lines().filter_map(|line| {
        let mut columns = line.strip_prefix("| ")?.split('|').map(str::trim);
        Some((columns.next()?, columns.next()?))
    })
}

fn backend_section(backend: CodingAgent) -> &'static str {
    let heading = format!("\n## {}\n", backend.name());
    CATALOG
        .split_once(&heading)
        .expect("shipped catalog has every backend")
        .1
        .split("\n## ")
        .next()
        .expect("backend has a catalog section")
}

fn role_default(backend: CodingAgent, role: &str, field: &str) -> Option<&'static str> {
    let category = if role == "reviewer" {
        "reviewer"
    } else {
        "other"
    };
    let prefix = format!("| `{{{category}_{field}}}` |");
    let value = backend_section(backend)
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .expect("shipped catalog defines every role default")
        .trim()
        .trim_end_matches('|')
        .trim()
        .trim_matches('`');
    if value == "—" { None } else { Some(value) }
}

fn model_default(backend: CodingAgent, role: &str) -> &'static str {
    role_default(backend, role, "model").expect("every backend has a role model")
}

fn routing_error(message: &str) -> crate::error::CafleetError {
    fail(
        "invalid_request",
        format!("{message}. Relay an explicit backend and model choice to the operator"),
    )
}

fn matching_model<'a>(
    candidates: impl Iterator<Item = &'a str>,
    reference: &str,
) -> Result<Option<&'a str>> {
    let mut matches = candidates.collect::<BTreeSet<_>>().into_iter();
    let first = matches.next();
    if matches.next().is_some() {
        return Err(routing_error(&format!(
            "ambiguous model reference {reference:?}"
        )));
    }
    Ok(first)
}

fn opencode_catalog() -> impl Iterator<Item = (&'static str, &'static str)> {
    catalog_rows().filter_map(|(token, _)| {
        let (provider, id) = token.split_once('/')?;
        matches!(provider, "opencode" | "opencode-go").then_some((token, id))
    })
}

fn native_family(reference: &str) -> Option<CodingAgent> {
    if ["claude", "opus", "sonnet", "fable", "haiku"]
        .into_iter()
        .any(|name| reference.starts_with(name))
    {
        Some(CodingAgent::Claude)
    } else if reference.starts_with("gpt") {
        Some(CodingAgent::Codex)
    } else {
        None
    }
}

fn model_matches(model: &str, reference: &str) -> bool {
    let model_key = key(model);
    model_key == reference || model_key.strip_prefix("claude") == Some(reference)
}

fn native_catalog_match(backend: CodingAgent, reference: &str) -> Result<Option<&'static str>> {
    let prefix = if backend == CodingAgent::Claude {
        "claude-"
    } else {
        "gpt-"
    };
    matching_model(
        catalog_rows().filter_map(|(model, alias)| {
            (model.starts_with(prefix)
                && (model_matches(model, reference) || key(alias) == reference))
                .then_some(model)
        }),
        reference,
    )
}

fn bare_opencode_match(reference: &str) -> Result<Option<&'static str>> {
    matching_model(
        opencode_catalog().filter_map(|(_, id)| model_matches(id, reference).then_some(id)),
        reference,
    )
}

fn native_model(backend: CodingAgent, role: &str, model: &str, model_key: &str) -> Result<String> {
    let family = if backend == CodingAgent::Claude {
        "claude"
    } else {
        "gpt"
    };
    if model_key == family {
        return Ok(model_default(backend, role).into());
    }
    if model.contains('/') || native_family(model_key) != Some(backend) {
        return Err(routing_error(&format!(
            "model {model:?} does not match {}",
            backend.name()
        )));
    }
    if let Some(token) = native_catalog_match(backend, model_key)? {
        return Ok(token.into());
    }
    if let Some(token) = bare_opencode_match(model_key)? {
        return Ok(token.into());
    }
    if let Some(suffix) = model
        .strip_prefix(family)
        .and_then(|token| token.strip_prefix('-'))
        && !suffix.is_empty()
        && suffix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
    {
        return Ok(model.into());
    }
    Err(routing_error(&format!("unknown native model {model:?}")))
}

fn opencode_model(
    role: &str,
    model: Option<&str>,
    model_key: &str,
    list_models: impl FnOnce() -> Result<String>,
) -> Result<String> {
    if let Some(model) = model.filter(|model| model.contains('/')) {
        return Ok(model.into());
    }
    let candidate = match model {
        None => model_default(CodingAgent::Opencode, role).into(),
        Some(_) if model_key == "claude" => {
            format!("opencode/{}", model_default(CodingAgent::Claude, role))
        }
        Some(_) if model_key == "gpt" => {
            format!("opencode/{}", model_default(CodingAgent::Codex, role))
        }
        Some(_) if matches!(model_key, "fable" | "opus" | "sonnet" | "haiku") => {
            native_catalog_match(CodingAgent::Claude, model_key)?
                .ok_or_else(|| routing_error("unknown Claude alias"))?
                .into()
        }
        Some(model) => bare_opencode_match(model_key)?
            .ok_or_else(|| routing_error(&format!("unknown OpenCode model {model:?}")))?
            .into(),
    };
    let listing = list_models()?;
    let available: BTreeSet<_> = listing.lines().collect();
    let catalog: BTreeSet<_> = opencode_catalog().map(|(token, _)| token).collect();
    let eligible = |token: &str| available.contains(token) && catalog.contains(token);
    if candidate.contains('/') {
        if eligible(&candidate) {
            return Ok(candidate);
        }
    } else {
        for provider in ["opencode-go", "opencode"] {
            let token = format!("{provider}/{candidate}");
            if eligible(&token) {
                return Ok(token);
            }
        }
    }
    Err(routing_error(&format!(
        "OpenCode listing lacks {candidate:?}"
    )))
}

fn resolve_launch(
    inherited: CodingAgent,
    role: &str,
    pin: Option<CodingAgent>,
    model: Option<&str>,
    effort: Option<&str>,
    list_models: impl FnOnce() -> Result<String>,
) -> Result<(CodingAgent, String, Option<String>)> {
    let model_key = model.map(key).unwrap_or_default();
    let backend = match (pin, model) {
        (Some(backend), _) => backend,
        (None, None) => inherited,
        (None, Some(model)) if model.contains('/') => CodingAgent::Opencode,
        (None, Some(model)) => match native_family(&model_key) {
            Some(backend) => backend,
            None if bare_opencode_match(&model_key)?.is_some() => CodingAgent::Opencode,
            None => {
                return Err(routing_error(&format!(
                    "cannot infer backend for {model:?}"
                )));
            }
        },
    };
    let effort = effort.or_else(|| role_default(backend, role, "effort"));
    backend
        .validate_effort(effort)
        .map_err(|error| routing_error(&error.message()))?;
    let model = if backend == CodingAgent::Opencode {
        opencode_model(role, model, &model_key, list_models)?
    } else if let Some(model) = model {
        native_model(backend, role, model, &model_key)?
    } else {
        model_default(backend, role).into()
    };
    backend
        .validate_model(Some(&model))
        .map_err(|error| routing_error(&error.message()))?;
    if model.starts_with('-')
        || model
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(routing_error("model must be one native argument token"));
    }
    Ok((backend, model, effort.map(str::to_owned)))
}

fn list_opencode_models() -> Result<String> {
    const MAX_LISTING_BYTES: usize = 1 << 20;
    let binary = SystemProbe
        .resolve_binary("opencode")
        .ok_or_else(|| routing_error("binary opencode was not found on PATH"))?;
    let config = CodingAgent::Opencode.forwarded_config(&|name| SystemProbe.env_var(name))?;
    let environment: Vec<_> = config
        .iter()
        .map(|(name, path)| (name.as_str(), Path::new(path)))
        .collect();
    let output = run_until_exit(
        &binary,
        &["models"],
        &environment,
        Instant::now() + Duration::from_secs(2),
        MAX_LISTING_BYTES + 1,
    )
    .map_err(|error| match error {
        BoundedFailure::NotStarted(error) | BoundedFailure::Io(error) => {
            routing_error(&format!("opencode models: {error}"))
        }
        BoundedFailure::Deadline { .. } => routing_error("OpenCode model listing timed out"),
    })?;
    if !output.status.success() {
        return Err(routing_error(&format!(
            "opencode models exited with {}",
            output.status
        )));
    }
    if output.stdout.len() > MAX_LISTING_BYTES {
        return Err(routing_error(
            "OpenCode model listing exceeded the read limit",
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(|_| routing_error("OpenCode model listing is not UTF-8"))
}

fn role_fragment(kind: &str, role: &str) -> Result<(&'static str, &'static str)> {
    const ROLES: &str = include_str!("../../assets/skills/cafleet-design-doc/managed-roles.md");
    let section = match (kind, role) {
        ("create", "drafter") => "Drafter",
        ("create" | "execute", "reviewer") => "Reviewer",
        ("execute", "programmer") => "Programmer",
        ("execute", "tester") => "Tester",
        ("execute", "verifier") => "Verifier",
        _ => {
            return Err(fail(
                "invalid_request",
                "role is unavailable in this workflow",
            ));
        }
    };
    let heading = format!("\n## {section}\n");
    let fragment = ROLES
        .split_once(&heading)
        .expect("each managed role has a shipped fragment")
        .1
        .split("\n## ")
        .next()
        .expect("role fragment has text")
        .trim();
    Ok((section, fragment))
}

fn verify_workflow(conn: &Connection, fleet: i64, workflow: i64, expected: i64) -> Result<String> {
    let (kind, revision, phase): (String, i64, String) = conn
        .query_row(
            "SELECT kind,revision,phase FROM agent_workflows WHERE workflow_id=?1 AND fleet_id=?2",
            params![workflow, fleet],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| fail("forbidden", "workflow is outside the current fleet"))?;
    if revision != expected {
        return Err(fail("conflict", "workflow revision changed"));
    }
    if matches!(phase.as_str(), "blocked" | "finalized") {
        return Err(fail("conflict", "workflow phase cannot admit a member"));
    }
    Ok(kind)
}

fn task_for_revision(
    conn: &Connection,
    workflow: i64,
    task_id: Option<i64>,
    revision: i64,
) -> Result<i64> {
    let mut statement = conn.prepare(
        "SELECT task_id FROM agent_tasks WHERE workflow_id=?1 AND revision=?2
           AND (?3 IS NULL OR task_id=?3) LIMIT 2",
    )?;
    let mut tasks = statement.query(params![workflow, revision, task_id])?;
    let task_id = tasks
        .next()?
        .ok_or_else(|| fail("conflict", "task revision is unavailable"))?
        .get(0)?;
    if tasks.next()?.is_some() {
        return Err(fail(
            "conflict",
            "task revision matches multiple workflow tasks; supply task_id",
        ));
    }
    Ok(task_id)
}

fn text_evidence(conn: &Connection, actor: &Actor, id: &str) -> Result<String> {
    let bytes = super::evidence::read(conn, actor, id)?;
    let text = String::from_utf8(bytes).map_err(|_| {
        fail(
            "invalid_request",
            "startup and assignment evidence must be UTF-8",
        )
    })?;
    if text.contains('\0') {
        return Err(fail(
            "invalid_request",
            "startup and assignment evidence must exclude NUL bytes",
        ));
    }
    Ok(text)
}

pub(crate) fn handle(
    conn: &Connection,
    actor: &Actor,
    operation: &str,
    params: &Value,
    _request_id: &str,
) -> Result<Value> {
    if operation == "reuse-plan" {
        return reuse_plan(conn, actor, params);
    }
    if operation != "spawn-plan" {
        return Err(fail("invalid_request", "unknown plan operation"));
    }
    if !actor.is_director() {
        return Err(fail(
            "forbidden",
            "the current Director prepares spawn plans",
        ));
    }
    let request: Request =
        serde_json::from_value(params.clone()).map_err(|error| fail("invalid_request", error))?;
    let kind = verify_workflow(
        conn,
        actor.fleet_id,
        request.workflow_id,
        request.expected_revision,
    )?;
    let (fragment, role_text) = role_fragment(&kind, &request.role)?;
    if request.task_id.is_some() && request.expected_task_revision.is_none() {
        return Err(fail(
            "invalid_request",
            "task_id requires expected_task_revision",
        ));
    }
    if request.approved_test_commit.is_some() && request.expected_task_revision.is_none() {
        return Err(fail(
            "invalid_request",
            "approved_test_commit requires a task revision",
        ));
    }
    let task_id = request
        .expected_task_revision
        .map(|revision| task_for_revision(conn, request.workflow_id, request.task_id, revision))
        .transpose()?;
    let prompt = text_evidence(conn, actor, &request.prompt_evidence_id)?;
    if let Some(id) = &request.assignment_evidence_id {
        text_evidence(conn, actor, id)?;
    }
    let director = crate::broker::director_placement(conn, actor.fleet_id)?;
    let inherited = coding_agent(&director.coding_agent)
        .ok_or_else(|| fail("integrity_error", "invalid stored Director backend"))?;
    let (backend, model, effort) = resolve_launch(
        inherited,
        &request.role,
        request.backend,
        request.model.as_deref(),
        request.effort.as_deref(),
        list_opencode_models,
    )?;
    let mode = backend.resolve_policy(None)?.resolved_mode().to_owned();
    let source = match (request.backend, &request.model) {
        (Some(_), _) => "backend_pin",
        (None, Some(model)) if model.contains('/') => "provider_pin",
        (None, Some(_)) => "model_inference",
        (None, None) => "inherited_backend",
    };
    let audit = Audit {
        version: MANIFEST_VERSION,
        fragments: vec![
            "authority".into(),
            "ready".into(),
            "references".into(),
            fragment.to_owned(),
        ],
        role: request.role,
        source: source.into(),
        backend: backend.name().into(),
        model_reference: request.model,
        model,
        effort,
        permission_mode: mode,
        prefix_digest: instruction_digest(&kind, role_text),
        prompt_digest: sha256_hex(prompt.as_bytes()),
        approved_test_commit: request.approved_test_commit,
    };
    let audit_json =
        serde_json::to_string(&audit).map_err(|error| fail("integrity_error", error))?;
    let audit_digest = sha256_hex(audit_json.as_bytes());
    conn.execute(
        "INSERT INTO agent_spawn_plans (fleet_id,director_id,owner_generation,capability_generation,workflow_id,
            workflow_revision,task_id,task_revision,prompt_evidence_id,assignment_evidence_id,audit,audit_digest)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![actor.fleet_id, actor.member_id, actor.generation,
            super::capability_generation(conn, actor.fleet_id, "spawn-plan")?, request.workflow_id,
            request.expected_revision, task_id, request.expected_task_revision,
            request.prompt_evidence_id, request.assignment_evidence_id, audit_json, audit_digest],
    )?;
    Ok(json!({
        "plan_id": conn.last_insert_rowid(), "backend": audit.backend, "model": audit.model,
        "effort": audit.effort, "audit_digest": audit_digest, "permission_mode": audit.permission_mode
    }))
}

fn reuse_plan(conn: &Connection, actor: &Actor, params: &Value) -> Result<Value> {
    if !actor.is_director() {
        return Err(fail(
            "forbidden",
            "the current Director selects reusable sessions",
        ));
    }
    super::handover::check_active(conn, actor)?;
    let request: ReuseRequest =
        serde_json::from_value(params.clone()).map_err(|error| fail("invalid_request", error))?;
    if request.required_input_tokens == 0 {
        return Err(fail(
            "invalid_request",
            "required_input_tokens must be positive",
        ));
    }
    let kind = verify_workflow(
        conn,
        actor.fleet_id,
        request.workflow_id,
        request.expected_revision,
    )?;
    let prefix_digest = reuse_prefix_digest(&kind, &request.role)?;
    let revision: Option<i64> = conn
        .query_row(
            "SELECT revision FROM agent_tasks WHERE task_id=?1 AND workflow_id=?2",
            params![request.task_id, request.workflow_id],
            |row| row.get(0),
        )
        .optional()?;
    if revision != Some(request.expected_task_revision) {
        return Err(fail("conflict", "task revision changed"));
    }
    if request.role == "reviewer" {
        return Ok(json!({"selection": "fresh", "reason": "independent_review"}));
    }
    let Some(observation) = request.observation else {
        return Ok(json!({"selection": "fresh", "reason": "no_context_observation"}));
    };
    if observation.remaining_tokens < request.required_input_tokens {
        return Ok(json!({"selection": "fresh", "reason": "insufficient_context"}));
    }
    let member = reusable_member(
        conn,
        actor,
        ReuseBinding {
            workflow_id: request.workflow_id,
            workflow_revision: request.expected_revision,
            task_id: Some(request.task_id),
            task_revision: Some(request.expected_task_revision),
            member_id: None,
            run_id: Some(observation.run_id),
            role: &request.role,
            backend: request.backend,
            prefix_digest: &prefix_digest,
        },
    )?;
    Ok(match member {
        Some(member_id) => json!({
            "selection": "reuse", "member_id": member_id, "run_id": observation.run_id,
            "workflow_revision": request.expected_revision, "task_revision": request.expected_task_revision,
            "remaining_tokens": observation.remaining_tokens
        }),
        None => json!({"selection": "fresh", "reason": "no_eligible_session"}),
    })
}

pub(super) fn reusable_member(
    conn: &Connection,
    actor: &Actor,
    binding: ReuseBinding<'_>,
) -> Result<Option<i64>> {
    let policy = binding.backend.resolve_policy(None)?;
    Ok(conn
        .query_row(
            "SELECT r.member_id FROM member_runs r
           JOIN agent_spawn_admissions a ON a.run_id=r.run_id AND a.member_id=r.member_id
           JOIN agent_spawn_plans p ON p.plan_id=a.plan_id AND p.fleet_id=r.fleet_id
           JOIN members m ON m.member_id=r.member_id AND m.fleet_id=r.fleet_id
           JOIN agent_workflows w ON w.workflow_id=p.workflow_id AND w.fleet_id=r.fleet_id
           JOIN agent_capabilities c ON c.fleet_id=r.fleet_id AND c.name='spawn-plan'
           LEFT JOIN agent_director_owners o ON o.fleet_id=r.fleet_id
          WHERE r.fleet_id=:fleet AND r.director_member_id=:director AND p.director_id=:director
            AND p.owner_generation=:owner AND o.drain_request IS NULL
            AND c.state='enabled' AND p.capability_generation=c.generation
            AND (:run IS NULL OR r.run_id=:run) AND (:member IS NULL OR r.member_id=:member)
            AND r.backend=:backend AND r.status='running' AND m.status='active'
            AND w.workflow_id=:workflow AND w.revision=:revision
            AND w.phase NOT IN ('blocked','finalized')
            AND (
                (:task IS NULL AND p.task_id IS NULL AND :role IN ('drafter','reviewer'))
                OR EXISTS (
                    SELECT 1 FROM agent_tasks t
                    WHERE t.workflow_id=w.workflow_id AND t.member_id=r.member_id
                      AND t.role=:role AND t.state='assigned'
                      AND (p.task_id IS NULL OR t.task_id=p.task_id)
                      AND (:task IS NULL OR t.task_id=:task)
                      AND (:task_revision IS NULL OR t.revision=:task_revision)
                )
            )
            AND json_extract(p.audit,'$.role')=:role
            AND json_extract(p.audit,'$.backend')=:backend
            AND json_extract(p.audit,'$.version')=:version
            AND json_extract(p.audit,'$.prefix_digest')=:prefix
            AND json_extract(p.audit,'$.permission_mode')=r.resolved_mode
            AND r.resolved_mode=:mode",
            named_params! {
                ":fleet": actor.fleet_id,
                ":director": actor.director_id,
                ":owner": actor.generation,
                ":run": binding.run_id,
                ":member": binding.member_id,
                ":backend": binding.backend.name(),
                ":workflow": binding.workflow_id,
                ":revision": binding.workflow_revision,
                ":task": binding.task_id,
                ":task_revision": binding.task_revision,
                ":role": binding.role,
                ":version": MANIFEST_VERSION,
                ":prefix": binding.prefix_digest,
                ":mode": policy.resolved_mode(),
            },
            |row| row.get(0),
        )
        .optional()?)
}

fn startup_prefix(role_text: &str) -> String {
    format!("{}\n\n{role_text}", STARTUP.trim_end())
}

pub(super) fn reuse_prefix_digest(kind: &str, role: &str) -> Result<String> {
    let (_, role_text) = role_fragment(kind, role)?;
    Ok(instruction_digest(kind, role_text))
}

fn instruction_digest(kind: &str, role_text: &str) -> String {
    let workflow_reference = if kind == "execute" {
        include_str!("../../assets/skills/cafleet-design-doc/execute.md")
    } else {
        include_str!("../../assets/skills/cafleet-design-doc/create.md")
    };
    sha256_hex(
        format!(
            "{}\n{CORE}\n{workflow_reference}",
            startup_prefix(role_text)
        )
        .as_bytes(),
    )
}

fn verify_instructions(kind: &str, audit: &Audit) -> Result<&'static str> {
    let (_, role_text) = role_fragment(kind, &audit.role)?;
    if audit.version != MANIFEST_VERSION
        || instruction_digest(kind, role_text) != audit.prefix_digest
    {
        return Err(fail(
            "conflict",
            "startup instructions changed; prepare a fresh plan",
        ));
    }
    Ok(role_text)
}

pub(crate) struct LaunchPlan {
    plan_id: i64,
    actor: Actor,
    capability_generation: i64,
    workflow_id: i64,
    workflow_revision: i64,
    task: Option<(i64, i64)>,
    prompt_id: String,
    assignment_id: Option<String>,
    audit: Audit,
    pub(crate) backend: CodingAgent,
}

impl LaunchPlan {
    pub(crate) fn model(&self) -> &str {
        &self.audit.model
    }

    pub(crate) fn effort(&self) -> Option<&str> {
        self.audit.effort.as_deref()
    }

    pub(crate) fn verify_mode(&self, actual: &str) -> Result<()> {
        if actual != self.audit.permission_mode {
            return Err(fail(
                "conflict",
                "backend permission policy changed since plan creation",
            ));
        }
        Ok(())
    }
}

pub(crate) fn load(conn: &Connection, fleet_id: i64, plan_id: i64) -> Result<LaunchPlan> {
    let actor = super::identity::authenticate(conn)?;
    load_for_director(conn, actor, fleet_id, plan_id)
}

fn load_for_director(
    conn: &Connection,
    actor: Actor,
    fleet_id: i64,
    plan_id: i64,
) -> Result<LaunchPlan> {
    if !actor.is_director() || actor.fleet_id != fleet_id {
        return Err(fail(
            "forbidden",
            "the current fleet Director consumes spawn plans",
        ));
    }
    super::handover::check_active(conn, &actor)?;
    if !super::enabled(conn, fleet_id, "spawn-plan")? {
        return Err(fail("unsupported", "spawn-plan capability is disabled"));
    }
    let capability_generation = super::capability_generation(conn, fleet_id, "spawn-plan")?;
    let (workflow_id, workflow_revision, task, prompt_id, assignment_id, audit, digest) = conn
        .query_row(
            "SELECT workflow_id,workflow_revision,task_id,task_revision,prompt_evidence_id,
                    assignment_evidence_id,audit,audit_digest
             FROM agent_spawn_plans p WHERE plan_id=?1 AND fleet_id=?2 AND director_id=?3
               AND owner_generation=?4 AND capability_generation=?5
               AND NOT EXISTS (SELECT 1 FROM agent_spawn_admissions a WHERE a.plan_id=p.plan_id)",
            params![
                plan_id,
                fleet_id,
                actor.member_id,
                actor.generation,
                capability_generation
            ],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get::<_, Option<i64>>(2)?
                        .zip(row.get::<_, Option<i64>>(3)?),
                    row.get(4)?,
                    row.get(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| {
            fail(
                "conflict",
                "no unused plan for the current Director generation",
            )
        })?;
    let kind = verify_workflow(conn, fleet_id, workflow_id, workflow_revision)?;
    if sha256_hex(audit.as_bytes()) != digest {
        return Err(fail("integrity_error", "spawn plan audit digest differs"));
    }
    let audit: Audit =
        serde_json::from_str(&audit).map_err(|error| fail("integrity_error", error))?;
    verify_instructions(&kind, &audit)?;
    if let Some((task_id, revision)) = task {
        task_for_revision(conn, workflow_id, Some(task_id), revision)?;
    }
    let backend = coding_agent(&audit.backend)
        .ok_or_else(|| fail("integrity_error", "unknown audited backend"))?;
    if backend == CodingAgent::Opencode
        && !audit
            .model_reference
            .as_deref()
            .is_some_and(|model| model.contains('/'))
    {
        let current = opencode_model(
            &audit.role,
            audit.model_reference.as_deref(),
            &audit
                .model_reference
                .as_deref()
                .map(key)
                .unwrap_or_default(),
            list_opencode_models,
        )?;
        if current != audit.model {
            return Err(fail(
                "conflict",
                "OpenCode model selection changed; prepare a fresh plan",
            ));
        }
    }
    Ok(LaunchPlan {
        plan_id,
        actor,
        capability_generation,
        workflow_id,
        workflow_revision,
        task,
        prompt_id,
        assignment_id,
        audit,
        backend,
    })
}

pub(crate) fn consume(
    conn: &Connection,
    plan: &LaunchPlan,
    run: &RunRecord,
    database_url: &str,
) -> Result<String> {
    let actor = &plan.actor;
    if run.fleet_id != actor.fleet_id
        || run.director_member_id != actor.member_id
        || run.backend != plan.audit.backend
    {
        return Err(fail(
            "forbidden",
            "pending run differs from the authorized plan",
        ));
    }
    plan.verify_mode(&run.resolved_mode)?;
    super::handover::check_active(conn, actor)?;
    if !super::enabled(conn, actor.fleet_id, "spawn-plan")? {
        return Err(fail(
            "unsupported",
            "spawn-plan capability was disabled before registration",
        ));
    }
    if super::capability_generation(conn, actor.fleet_id, "spawn-plan")?
        != plan.capability_generation
    {
        return Err(fail(
            "conflict",
            "spawn-plan capability changed before registration",
        ));
    }
    let kind = verify_workflow(
        conn,
        actor.fleet_id,
        plan.workflow_id,
        plan.workflow_revision,
    )?;
    let role_text = verify_instructions(&kind, &plan.audit)?;
    let prefix = startup_prefix(role_text);
    let body = text_evidence(conn, actor, &plan.prompt_id)?;
    if sha256_hex(body.as_bytes()) != plan.audit.prompt_digest {
        return Err(fail(
            "conflict",
            "prompt evidence changed since plan creation",
        ));
    }
    let (workflow_revision, task) = if let Some((id, revision)) = plan.task {
        (
            next_revision(plan.workflow_revision)?,
            Some((id, next_revision(revision)?)),
        )
    } else {
        (plan.workflow_revision, None)
    };
    let managed_ready = super::enabled(conn, run.fleet_id, "messaging")?;
    let mut ready_params = json!({"workflow_id": plan.workflow_id});
    let task_binding = if let Some((id, revision)) = task {
        ready_params["assignment_revision"] = json!(revision);
        format!("TASK ID: {id}\nTASK REVISION: {revision}\n")
    } else {
        String::new()
    };
    let ready_mode = if managed_ready {
        ""
    } else {
        "READY MODE: generic. Run the READY COMMAND above.\n"
    };
    let startup = format!(
        "ROLE: {}\nWORKFLOW ID: {}\nWORKFLOW REVISION: {}\n\
         PERMISSION MODE: {}\nDECISION SURFACE: Director-relayed operator message\n\
         {task_binding}{ready_mode}\n{body}",
        plan.audit.role, plan.workflow_id, workflow_revision, plan.audit.permission_mode,
    );
    let bindings = if managed_ready {
        let ready_key = format!("ready-{}", run.run_id);
        let database_option =
            crate::cli::database_option((database_url != "default").then_some(database_url));
        let ready = format!(
            "MANAGED READY COMMAND: cafleet agent ready --params '{ready_params}' \
             --request-id {ready_key}{database_option}"
        );
        crate::cli::member::spawn_prompt_with_ready(run, database_url, &ready, &startup)
    } else {
        crate::cli::member::spawn_prompt(run, database_url, &startup)
    };
    let prompt = format!("{prefix}\n\n{bindings}");
    let changed = conn.execute(
        "INSERT INTO agent_spawn_admissions (plan_id,member_id,run_id,startup_digest)
         VALUES (?1,?2,?3,?4) ON CONFLICT(plan_id) DO NOTHING",
        params![
            plan.plan_id,
            run.member_id,
            run.run_id,
            sha256_hex(prompt.as_bytes())
        ],
    )?;
    if changed != 1 {
        return Err(fail("conflict", "spawn plan has already been consumed"));
    }
    if let Some((task_id, expected_revision)) = plan.task {
        bind_task(
            conn,
            plan,
            run,
            task_id,
            expected_revision,
            workflow_revision,
        )?;
    }
    if let Some(id) = &plan.assignment_id {
        let text = text_evidence(conn, actor, id)?;
        let message_id = if managed_ready {
            super::messaging::preauthorize(
                conn,
                run.member_id,
                run.run_id,
                plan.workflow_id,
                workflow_revision,
                task,
                &text,
            )?;
            conn.query_row(
                "SELECT message_id FROM agent_assignments WHERE run_id=?1",
                [run.run_id],
                |row| row.get(0),
            )?
        } else {
            crate::broker::messaging::insert_message_validated(
                conn,
                run.director_member_id,
                run.member_id,
                &text,
            )?
            .message_id
        };
        conn.execute(
            "UPDATE agent_spawn_admissions SET assignment_message_id=?1 WHERE plan_id=?2",
            params![message_id, plan.plan_id],
        )?;
    }
    Ok(prompt)
}

fn next_revision(revision: i64) -> Result<i64> {
    revision
        .checked_add(1)
        .ok_or_else(|| fail("conflict", "assignment revision is exhausted"))
}

fn bind_task(
    conn: &Connection,
    plan: &LaunchPlan,
    run: &RunRecord,
    task_id: i64,
    prior_revision: i64,
    expected_workflow_revision: i64,
) -> Result<()> {
    let (dependencies, prior_test_commit): (String, Option<String>) = conn
        .query_row(
            "SELECT dependency_ids,approved_test_commit FROM agent_tasks
         WHERE task_id=?1 AND workflow_id=?2 AND revision=?3",
            params![task_id, plan.workflow_id, prior_revision],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| fail("conflict", "task revision changed"))?;
    let dependencies: Vec<i64> =
        serde_json::from_str(&dependencies).map_err(|error| fail("integrity_error", error))?;
    let result = super::workflow::handle(
        conn,
        &plan.actor,
        "workflow-transition",
        &json!({
            "action": "assign-task", "target_id": task_id, "workflow_id": plan.workflow_id,
            "expected_workflow_revision": plan.workflow_revision, "expected_task_revision": prior_revision,
            "payload": {"member_id": run.member_id, "role": plan.audit.role,
                "dependency_task_ids": dependencies,
                "approved_test_commit": plan.audit.approved_test_commit.as_ref().or(prior_test_commit.as_ref()),
                "assignment_evidence_id": plan.assignment_id}
        }),
        &format!("spawn-plan-{}-assign", plan.plan_id),
    )?;
    if result["revision"].as_i64() != Some(expected_workflow_revision) {
        return Err(fail(
            "integrity_error",
            "workflow assignment advanced to an unexpected revision",
        ));
    }
    let bound: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_tasks WHERE task_id=?1 AND workflow_id=?2 AND revision=?3 AND member_id=?4)",
        params![task_id, plan.workflow_id, next_revision(prior_revision)?, run.member_id],
        |row| row.get(0),
    )?;
    if !bound {
        return Err(fail(
            "integrity_error",
            "workflow assignment did not bind the announced task revision",
        ));
    }
    Ok(())
}

pub(crate) fn cancel_assignment(conn: &Connection, run: &RunRecord, failure: &str) -> Result<()> {
    let binding = conn
        .query_row(
            "SELECT p.plan_id,p.workflow_id,p.task_id,p.task_revision,p.owner_generation,w.revision
           FROM agent_spawn_admissions a JOIN agent_spawn_plans p USING(plan_id)
           JOIN agent_workflows w ON w.workflow_id=p.workflow_id
          WHERE a.run_id=?1 AND a.member_id=?2 AND p.fleet_id=?3 AND p.director_id=?4
            AND p.task_id IS NOT NULL",
            params![
                run.run_id,
                run.member_id,
                run.fleet_id,
                run.director_member_id
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((plan_id, workflow, task, prior_revision, generation, revision)) = binding else {
        return Ok(());
    };
    let actor = Actor {
        fleet_id: run.fleet_id,
        member_id: run.director_member_id,
        director_id: run.director_member_id,
        run_id: None,
        generation,
        operator: false,
    };
    super::handover::check_active(conn, &actor)?;
    super::workflow::handle(
        conn,
        &actor,
        "workflow-transition",
        &json!({
            "action": "cancel-assignment", "workflow_id": workflow, "target_id": task,
            "expected_workflow_revision": revision, "expected_task_revision": next_revision(prior_revision)?,
            "payload": {"member_id": run.member_id, "failure": failure}
        }),
        &format!("spawn-plan-{plan_id}-cancel"),
    )?;
    Ok(())
}

pub(crate) fn admission_receipt(conn: &Connection, plan_id: i64, run_id: i64) -> Result<Value> {
    Ok(conn.query_row(
        "SELECT startup_digest,assignment_message_id FROM agent_spawn_admissions
         WHERE plan_id=?1 AND run_id=?2",
        params![plan_id, run_id],
        |row| {
            Ok(json!({
                "plan_id": plan_id,
                "startup_digest": row.get::<_, String>(0)?,
                "assignment_message_id": row.get::<_, Option<i64>>(1)?,
            }))
        },
    )?)
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    pub(crate) fn load(conn: &Connection, actor: Actor, plan_id: i64) -> Result<LaunchPlan> {
        let fleet_id = actor.fleet_id;
        load_for_director(conn, actor, fleet_id, plan_id)
    }
}

#[cfg(test)]
mod tests {
    use super::{handle, resolve_launch};
    use crate::agent::{Actor, evidence, workflow};
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::coding_agent::CodingAgent::{self, Claude, Codex, Opencode};
    use crate::db::test_support::{initialized_file_conn, table_snapshot};
    use crate::digest::sha256_hex;
    use rusqlite::TransactionBehavior;
    use serde_json::json;
    use std::cell::Cell;

    const PROMPT: &str = "Review this literal: $(false) {member_id}\n日本語";
    const MODELS: &str = "opencode/glm-5.3\nopencode-go/glm-5.3\nopencode-go/kimi-k3.1-pro\n";

    struct RouteCase {
        name: &'static str,
        role: &'static str,
        inherited: CodingAgent,
        pin: Option<CodingAgent>,
        model: Option<&'static str>,
        effort: Option<&'static str>,
        listing: Option<&'static str>,
        backend: CodingAgent,
        native_suffix: &'static [&'static str],
    }

    #[test]
    fn managed_launch_routes_models_into_native_arguments() {
        let cases = [
            RouteCase {
                name: "inherited Codex reviewer",
                role: "reviewer",
                inherited: Codex,
                pin: None,
                model: None,
                effort: None,
                listing: None,
                backend: Codex,
                native_suffix: &[
                    "--model",
                    "gpt-6.3-astra",
                    "--config=model_reasoning_effort=high",
                    PROMPT,
                ],
            },
            RouteCase {
                name: "GPT family selects the ordinary Codex default",
                role: "tester",
                inherited: Opencode,
                pin: None,
                model: Some("gpt"),
                effort: None,
                listing: None,
                backend: Codex,
                native_suffix: &[
                    "--model",
                    "gpt-6.2-sol",
                    "--config=model_reasoning_effort=medium",
                    PROMPT,
                ],
            },
            RouteCase {
                name: "Claude family selects the reviewer default",
                role: "reviewer",
                inherited: Codex,
                pin: None,
                model: Some("claude"),
                effort: None,
                listing: None,
                backend: Claude,
                native_suffix: &["--model", "claude-opus-5-5", "--effort", "high", PROMPT],
            },
            RouteCase {
                name: "OpenCode reviewer default omits effort",
                role: "reviewer",
                inherited: Codex,
                pin: Some(Opencode),
                model: None,
                effort: None,
                listing: Some(MODELS),
                backend: Opencode,
                native_suffix: &["--model", "opencode-go/kimi-k3.1-pro", "--prompt", PROMPT],
            },
            RouteCase {
                name: "two eligible OpenCode providers prefer Go",
                role: "tester",
                inherited: Codex,
                pin: None,
                model: Some("glm-5.3"),
                effort: None,
                listing: Some(MODELS),
                backend: Opencode,
                native_suffix: &["--model", "opencode-go/glm-5.3", "--prompt", PROMPT],
            },
            RouteCase {
                name: "provider pin bypasses discovery and preserves the exact token",
                role: "tester",
                inherited: Claude,
                pin: None,
                model: Some("anthropic/claude-sonnet-4-6"),
                effort: None,
                listing: None,
                backend: Opencode,
                native_suffix: &["--model", "anthropic/claude-sonnet-4-6", "--prompt", PROMPT],
            },
            RouteCase {
                name: "native catalog normalization retains explicit effort",
                role: "tester",
                inherited: Opencode,
                pin: None,
                model: Some("GPT 6.1 Sol"),
                effort: Some("xhigh"),
                listing: None,
                backend: Codex,
                native_suffix: &[
                    "--model",
                    "gpt-6.1-sol",
                    "--config=model_reasoning_effort=xhigh",
                    PROMPT,
                ],
            },
            RouteCase {
                name: "spelling dictionary maps a Claude candidate to native Claude",
                role: "tester",
                inherited: Opencode,
                pin: None,
                model: Some("sonnet 4.6"),
                effort: None,
                listing: None,
                backend: Claude,
                native_suffix: &["--model", "claude-sonnet-4-6", "--effort", "high", PROMPT],
            },
            RouteCase {
                name: "custom exact native token passes through",
                role: "tester",
                inherited: Claude,
                pin: Some(Codex),
                model: Some("gpt-custom-preview"),
                effort: None,
                listing: None,
                backend: Codex,
                native_suffix: &[
                    "--model",
                    "gpt-custom-preview",
                    "--config=model_reasoning_effort=medium",
                    PROMPT,
                ],
            },
        ];

        for case in cases {
            let listed = Cell::new(false);
            let (backend, model, effort) = resolve_launch(
                case.inherited,
                case.role,
                case.pin,
                case.model,
                case.effort,
                || {
                    listed.set(true);
                    Ok(case
                        .listing
                        .unwrap_or_else(|| panic!("{}: unexpected listing", case.name))
                        .into())
                },
            )
            .unwrap_or_else(|error| panic!("{}: {error}", case.name));
            assert_eq!(backend, case.backend, "{}", case.name);
            assert_eq!(listed.get(), case.listing.is_some(), "{}", case.name);
            if backend == Opencode {
                assert_eq!(effort, None, "{}", case.name);
            }

            let policy = backend.resolve_policy(None).unwrap();
            let argv = backend
                .build_spawn_argv_with_policy(
                    PROMPT,
                    "worker",
                    Some(&model),
                    effort.as_deref(),
                    &policy,
                )
                .unwrap_or_else(|error| panic!("{}: {error}", case.name));
            assert_eq!(
                &argv[argv.len() - case.native_suffix.len()..],
                case.native_suffix,
                "{}: {argv:?}",
                case.name
            );
        }
    }

    #[test]
    fn managed_launch_rejects_unroutable_models_efforts_and_listings() {
        let cases = [
            (
                "pinned family mismatch",
                Some(Codex),
                Some("opus"),
                None,
                None,
            ),
            ("unknown family", None, Some("gemini"), None, None),
            (
                "unsupported native effort",
                Some(Codex),
                None,
                Some("max"),
                None,
            ),
            (
                "unsupported OpenCode effort",
                Some(Opencode),
                Some("private/custom"),
                Some("high"),
                None,
            ),
            (
                "missing exact OpenCode role default",
                Some(Opencode),
                None,
                None,
                Some("opencode/kimi-k3.1-pro\n"),
            ),
            (
                "listing must match whole catalog lines",
                None,
                Some("glm-5.3"),
                None,
                Some("available: opencode-go/glm-5.3\nopencode/glm-5.3-flash\ncustom/glm-5.3\n"),
            ),
        ];
        for (name, backend, model, effort, listing) in cases {
            let result = resolve_launch(Codex, "reviewer", backend, model, effort, || {
                Ok(listing
                    .unwrap_or_else(|| panic!("{name}: unexpected listing"))
                    .into())
            });
            assert!(result.is_err(), "{name}: {result:?}");
        }
    }

    #[test]
    fn spawn_plan_records_resolved_selection_only_for_current_authorized_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let (fleet_id, director_id) = create_fleet_fixture(&mut conn, "launch planner");
        let (other_fleet, other_director) = create_fleet_fixture(&mut conn, "other planner");
        let actor = Actor {
            fleet_id,
            member_id: director_id,
            director_id,
            run_id: None,
            generation: 1,
            operator: false,
        };
        let other_actor = Actor {
            fleet_id: other_fleet,
            member_id: other_director,
            director_id: other_director,
            ..actor.clone()
        };
        let document = b"# Launch planning\n\n**Status**: Approved\n\n**Progress**: 0/1 tasks complete\n\n## Implementation\n\n### Step 1: Plan launch\n\n- [ ] Plan launch. <!-- completed: -->\n";
        let path = dir.path().join("design-doc.md");
        std::fs::write(&path, document).unwrap();

        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let opened = workflow::handle(
            &tx,
            &actor,
            "workflow-open",
            &json!({
                "kind": "execute",
                "entry_mode": "execute",
                "path": path,
                "document_condition": {"digest": sha256_hex(document)},
                "review_base": "0123456789abcdef0123456789abcdef01234567",
            }),
            "open",
        )
        .unwrap();
        let workflow_id = opened["workflow_id"].as_i64().unwrap();
        let view = workflow::handle(
            &tx,
            &actor,
            "workflow-view",
            &json!({"workflow_id": workflow_id}),
            "view",
        )
        .unwrap();
        let revision = view["revision"].as_i64().unwrap();
        let prompt_id =
            evidence::publish(&tx, &actor, "prompt", "director", PROMPT.as_bytes()).unwrap();
        let foreign_prompt =
            evidence::publish(&tx, &other_actor, "prompt", "director", b"foreign prompt").unwrap();
        tx.commit().unwrap();

        let params = json!({
            "workflow_id": workflow_id,
            "expected_revision": revision,
            "role": "tester",
            "prompt_evidence_id": prompt_id,
            "model": "anthropic/claude-sonnet-4-6",
        });
        let initial = table_snapshot(&conn, |table| table.starts_with("agent_"));
        let invalid = [
            (
                "stale revision",
                "expected_revision",
                json!(revision + 1),
                "conflict",
            ),
            (
                "foreign prompt",
                "prompt_evidence_id",
                json!(foreign_prompt),
                "forbidden",
            ),
            (
                "unknown launch override",
                "member_id",
                json!(1),
                "invalid_request",
            ),
        ];
        for (name, field, value, code) in invalid {
            let mut request = params.clone();
            request[field] = value;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            let error = handle(&tx, &actor, "spawn-plan", &request, name).unwrap_err();
            assert!(error.message().starts_with(code), "{name}: {error}");
            assert_eq!(
                table_snapshot(&tx, |table| table.starts_with("agent_")),
                initial,
                "{name}"
            );
            tx.rollback().unwrap();
        }

        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let plan = handle(&tx, &actor, "spawn-plan", &params, "valid plan").unwrap();
        assert!(plan["plan_id"].as_i64().unwrap() > 0);
        assert_eq!(plan["backend"], "opencode");
        assert_eq!(plan["model"], "anthropic/claude-sonnet-4-6");
        assert!(plan["effort"].is_null());
        let digest = plan["audit_digest"].as_str().unwrap();
        assert_eq!(digest.len(), 64);
        assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
        tx.commit().unwrap();
        assert_ne!(
            table_snapshot(&conn, |table| table.starts_with("agent_")),
            initial
        );
    }
}
