use super::{Actor, fail};
use crate::digest::sha256_hex;
use crate::error::{CafleetError, Result};
use crate::runtime::RuntimeNamespace;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::time::Duration;

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE agent_evidence (
    evidence_id TEXT PRIMARY KEY CHECK(length(evidence_id)=32 AND evidence_id NOT GLOB '*[^0-9a-f]*'),
    fleet_id INTEGER NOT NULL REFERENCES fleets(fleet_id),
    producer_id INTEGER NOT NULL REFERENCES members(member_id),
    kind TEXT NOT NULL CHECK(length(kind)>0),
    scope TEXT NOT NULL CHECK(scope IN ('director','assignment')),
    length INTEGER NOT NULL CHECK(length>=0),
    digest TEXT NOT NULL CHECK(length(digest)=64),
    source_revision TEXT,
    format_version INTEGER NOT NULL CHECK(format_version=1)
) STRICT;
CREATE INDEX agent_evidence_by_fleet ON agent_evidence(fleet_id);
CREATE TABLE agent_evidence_grants (
    evidence_id TEXT NOT NULL REFERENCES agent_evidence(evidence_id) ON DELETE CASCADE,
    task_id INTEGER NOT NULL REFERENCES agent_tasks(task_id),
    task_revision INTEGER NOT NULL CHECK(task_revision>0),
    PRIMARY KEY(evidence_id,task_id,task_revision)
) STRICT;
CREATE TABLE agent_evidence_exports (
    export_id INTEGER PRIMARY KEY,
    fleet_id INTEGER NOT NULL REFERENCES fleets(fleet_id),
    operator_member_id INTEGER NOT NULL REFERENCES members(member_id),
    operator_generation INTEGER NOT NULL,
    request_id TEXT NOT NULL,
    evidence_ids TEXT NOT NULL CHECK(json_valid(evidence_ids)),
    destination TEXT NOT NULL,
    operator_authorization TEXT NOT NULL
) STRICT;
CREATE TABLE agent_evidence_tombstones (
    fleet_id INTEGER PRIMARY KEY REFERENCES fleets(fleet_id)
) STRICT;
"#;

const PAGE_BYTES: usize = 64 * 1024;
const STRUCTURED_BYTES: usize = 1024 * 1024;
const ORPHAN_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const PREPARATION_PREFIX: &str = ".preparing-";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishParams {
    kind: String,
    scope: String,
    text: Option<String>,
    base64: Option<String>,
    source_revision: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    Utf8,
    Base64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadParams {
    evidence_id: String,
    offset: Option<usize>,
    length: Option<usize>,
    format: Option<Format>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportParams {
    evidence_ids: Vec<String>,
    destination: PathBuf,
    operator_authorization: String,
}

#[derive(Serialize)]
struct Original {
    evidence_id: String,
    fleet_id: i64,
    producer_id: i64,
    kind: String,
    scope: String,
    length: i64,
    digest: String,
    source_revision: Option<String>,
    format_version: i64,
}

pub(crate) fn handle(
    conn: &Connection,
    actor: &Actor,
    operation: &str,
    params: &Value,
    request_id: &str,
) -> Result<Value> {
    match operation {
        "evidence-publish" => {
            let params: PublishParams = decode(params)?;
            let bytes = match (params.text, params.base64) {
                (Some(text), None) => text.into_bytes(),
                (None, Some(encoded)) if encoded.len() <= STRUCTURED_BYTES.div_ceil(3) * 4 => {
                    STANDARD
                        .decode(encoded)
                        .map_err(|error| fail("invalid_request", error))?
                }
                (None, Some(_)) => {
                    return Err(fail("invalid_request", "structured evidence exceeds 1 MiB"));
                }
                _ => {
                    return Err(fail(
                        "invalid_request",
                        "provide exactly one of text or base64",
                    ));
                }
            };
            if bytes.len() > STRUCTURED_BYTES {
                return Err(fail("invalid_request", "structured evidence exceeds 1 MiB"));
            }
            let original = with_lease(conn, |conn| {
                publish_original(
                    conn,
                    actor,
                    &params.kind,
                    &params.scope,
                    params.source_revision,
                    &bytes,
                )
            })?;
            Ok(json!({
                "evidence_id": original.evidence_id,
                "digest": original.digest,
                "length": original.length
            }))
        }
        "evidence-read" => {
            let params: ReadParams = decode(params)?;
            with_lease(conn, |conn| {
                let original = lookup(conn, actor, &params.evidence_id)?;
                page(&original, &verified_bytes(conn, &original)?, params)
            })
        }
        "evidence-export" => with_lease(conn, |conn| {
            export(conn, actor, decode(params)?, request_id)
        }),
        _ => Err(fail("unsupported", "unknown evidence operation")),
    }
}

fn decode<T: serde::de::DeserializeOwned>(params: &Value) -> Result<T> {
    serde_json::from_value(params.clone()).map_err(|error| fail("invalid_request", error))
}

// The IMMEDIATE transaction leases the namespace until publication or reading finishes.
fn with_lease<T>(conn: &Connection, action: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    if !conn.is_autocommit() {
        return action(conn);
    }
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let result = action(&tx)?;
    tx.commit()?;
    Ok(result)
}

fn namespace(conn: &Connection) -> Result<(Value, RuntimeNamespace)> {
    let identity = crate::broker::runtime::database_identity(conn)?;
    let runtime = RuntimeNamespace::for_database(&identity)?;
    Ok((identity, runtime))
}

fn fleet_dir(runtime: &RuntimeNamespace, fleet_id: i64) -> PathBuf {
    runtime
        .namespace_dir
        .join(format!("fleet-evidence-{fleet_id}"))
}

fn storage(error: io::Error) -> CafleetError {
    fail("integrity_error", error)
}

fn validate_private(metadata: &fs::Metadata, directory: bool) -> Result<()> {
    let expected_mode = if directory { 0o700 } else { 0o600 };
    if metadata.is_dir() != directory
        || (!directory && !metadata.is_file())
        || metadata.uid() != nix::unistd::geteuid().as_raw()
        || metadata.mode() & 0o7777 != expected_mode
    {
        return Err(fail(
            "integrity_error",
            "invalid evidence storage ownership, type or permissions",
        ));
    }
    Ok(())
}

fn evidence_dir(conn: &Connection, fleet_id: i64, create: bool) -> Result<PathBuf> {
    let (identity, runtime) = namespace(conn)?;
    if create {
        runtime.initialize(&identity)?;
    } else {
        runtime.validate(&identity)?;
    }
    let path = fleet_dir(&runtime, fleet_id);
    if create {
        match DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => File::open(&runtime.namespace_dir)
                .and_then(|dir| dir.sync_all())
                .map_err(storage)?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(storage(error)),
        }
    }
    validate_private(&fs::symlink_metadata(&path).map_err(storage)?, true)?;
    Ok(path)
}

fn live_fleet(conn: &Connection, fleet_id: i64) -> Result<()> {
    let live: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM fleets WHERE fleet_id=?1 AND deleted_at IS NULL)",
        [fleet_id],
        |row| row.get(0),
    )?;
    if !live {
        return Err(fail("not_found", "evidence namespace expired or missing"));
    }
    Ok(())
}

fn opaque_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn publish(
    conn: &Connection,
    actor: &Actor,
    kind: &str,
    scope: &str,
    bytes: &[u8],
) -> Result<String> {
    with_lease(conn, |conn| {
        Ok(publish_original(conn, actor, kind, scope, None, bytes)?.evidence_id)
    })
}

fn publish_original(
    conn: &Connection,
    actor: &Actor,
    kind: &str,
    scope: &str,
    source_revision: Option<String>,
    bytes: &[u8],
) -> Result<Original> {
    live_fleet(conn, actor.fleet_id)?;
    if kind.trim().is_empty() || !matches!(scope, "director" | "assignment") {
        return Err(fail(
            "invalid_request",
            "evidence requires a kind and a supported scope",
        ));
    }
    let directory = evidence_dir(conn, actor.fleet_id, true)?;
    let id: String = conn.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
    let original = Original {
        evidence_id: id,
        fleet_id: actor.fleet_id,
        producer_id: actor.member_id,
        kind: kind.into(),
        scope: scope.into(),
        length: i64::try_from(bytes.len()).map_err(|_| {
            fail(
                "invalid_request",
                "evidence length exceeds SQLite integer range",
            )
        })?,
        digest: sha256_hex(bytes),
        source_revision,
        format_version: 1,
    };
    let mut preparation = tempfile::Builder::new()
        .prefix(PREPARATION_PREFIX)
        .tempfile_in(&directory)
        .map_err(storage)?;
    preparation.write_all(bytes).map_err(storage)?;
    preparation.as_file().sync_all().map_err(storage)?;
    preparation
        .persist_noclobber(directory.join(&original.evidence_id))
        .map_err(|error| storage(error.error))?;
    File::open(directory)
        .and_then(|dir| dir.sync_all())
        .map_err(storage)?;
    conn.execute(
        "INSERT INTO agent_evidence VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            original.evidence_id,
            original.fleet_id,
            original.producer_id,
            original.kind,
            original.scope,
            original.length,
            original.digest,
            original.source_revision,
            original.format_version
        ],
    )?;
    Ok(original)
}

pub(crate) fn grant_assignment(
    conn: &Connection,
    director: &Actor,
    id: &str,
    task_id: i64,
    revision: i64,
) -> Result<()> {
    if !director.is_director() {
        return Err(fail("forbidden", "evidence grants require the Director"));
    }
    with_lease(conn, |conn| {
        lookup(conn, director, id)?;
        let changed = conn.execute(
            "INSERT INTO agent_evidence_grants
             SELECT ?1,t.task_id,t.revision FROM agent_tasks t
             JOIN agent_workflows w ON w.workflow_id=t.workflow_id
             JOIN members m ON m.member_id=t.member_id AND m.fleet_id=w.fleet_id
             WHERE t.task_id=?2 AND t.revision=?3 AND w.fleet_id=?4 AND m.status='active'
             ON CONFLICT(evidence_id,task_id,task_revision) DO UPDATE SET evidence_id=excluded.evidence_id",
            params![id, task_id, revision, director.fleet_id],
        )?;
        if changed == 0 {
            return Err(fail(
                "conflict",
                "evidence grant requires a current same-fleet assignee",
            ));
        }
        Ok(())
    })
}

fn lookup(conn: &Connection, actor: &Actor, id: &str) -> Result<Original> {
    live_fleet(conn, actor.fleet_id)?;
    if !opaque_id(id) {
        return Err(fail("invalid_request", "invalid evidence ID"));
    }
    let original = conn.query_row(
        "SELECT evidence_id,fleet_id,producer_id,kind,scope,length,digest,source_revision,format_version
         FROM agent_evidence WHERE evidence_id=?1",
        [id],
        |row| Ok(Original {
            evidence_id: row.get(0)?,
            fleet_id: row.get(1)?,
            producer_id: row.get(2)?,
            kind: row.get(3)?,
            scope: row.get(4)?,
            length: row.get(5)?,
            digest: row.get(6)?,
            source_revision: row.get(7)?,
            format_version: row.get(8)?,
        }),
    ).optional()?.ok_or_else(|| fail("not_found", "evidence expired or missing"))?;
    if original.fleet_id != actor.fleet_id {
        return Err(fail("forbidden", "evidence belongs to another fleet"));
    }
    if actor.member_id == original.producer_id || actor.is_director() {
        return Ok(original);
    }
    if conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_evidence_grants g
         JOIN agent_tasks t ON t.task_id=g.task_id AND t.revision=g.task_revision
         JOIN agent_workflows w ON w.workflow_id=t.workflow_id
         JOIN members m ON m.member_id=t.member_id AND m.fleet_id=w.fleet_id
         WHERE g.evidence_id=?1 AND w.fleet_id=?2 AND t.member_id=?3 AND m.status='active')",
        params![id, actor.fleet_id, actor.member_id],
        |row| row.get::<_, bool>(0),
    )? || super::workflow::correction_grants_finding(conn, actor, id)?
    {
        return Ok(original);
    }
    Err(fail(
        "forbidden",
        "evidence requires a current assignment grant",
    ))
}

#[cfg(test)]
fn path(conn: &Connection, actor: &Actor, id: &str) -> Result<PathBuf> {
    let original = lookup(conn, actor, id)?;
    Ok(evidence_dir(conn, original.fleet_id, false)?.join(original.evidence_id))
}

fn verified_bytes(conn: &Connection, original: &Original) -> Result<Vec<u8>> {
    let path = evidence_dir(conn, original.fleet_id, false)?.join(&original.evidence_id);
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits() | nix::fcntl::OFlag::O_NONBLOCK.bits())
        .open(path)
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => fail("not_found", "evidence original missing"),
            _ => storage(error),
        })?;
    let metadata = file.metadata().map_err(storage)?;
    validate_private(&metadata, false)?;
    let length = u64::try_from(original.length)
        .map_err(|_| fail("integrity_error", "stored evidence length is negative"))?;
    if metadata.len() != length {
        return Err(fail("integrity_error", "evidence length mismatch"));
    }
    let mut bytes = Vec::new();
    file.take(length + 1)
        .read_to_end(&mut bytes)
        .map_err(storage)?;
    if bytes.len() as u64 != length || sha256_hex(&bytes) != original.digest {
        return Err(fail(
            "integrity_error",
            "evidence bytes do not match the stored original",
        ));
    }
    Ok(bytes)
}

pub(crate) fn read(conn: &Connection, actor: &Actor, id: &str) -> Result<Vec<u8>> {
    with_lease(conn, |conn| verified_bytes(conn, &lookup(conn, actor, id)?))
}

fn page(original: &Original, bytes: &[u8], params: ReadParams) -> Result<Value> {
    let offset = params.offset.unwrap_or(0);
    let limit = params.length.unwrap_or(PAGE_BYTES);
    if offset > bytes.len() || limit > PAGE_BYTES {
        return Err(fail(
            "invalid_request",
            "invalid evidence range or page exceeds 64 KiB",
        ));
    }
    let mut end = offset + limit.min(bytes.len() - offset);
    let mut page = json!({"original":original, "offset":offset});
    match params.format.unwrap_or(Format::Utf8) {
        Format::Utf8 => {
            let text = std::str::from_utf8(bytes)
                .map_err(|_| fail("invalid_request", "binary evidence requires base64 format"))?;
            if !text.is_char_boundary(offset) {
                return Err(fail("invalid_request", "offset splits a UTF-8 code point"));
            }
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            page["text"] = json!(&text[offset..end]);
        }
        Format::Base64 => page["base64"] = json!(STANDARD.encode(&bytes[offset..end])),
    }
    page["length"] = json!(end - offset);
    Ok(page)
}

fn export(
    conn: &Connection,
    actor: &Actor,
    params: ExportParams,
    request_id: &str,
) -> Result<Value> {
    if !actor.operator || !actor.is_director() {
        return Err(fail(
            "forbidden",
            "verified operator authority required for evidence export",
        ));
    }
    let ids = &params.evidence_ids;
    if params.operator_authorization.trim().is_empty()
        || ids.is_empty()
        || ids.iter().collect::<HashSet<_>>().len() != ids.len()
        || !params.destination.is_absolute()
    {
        return Err(fail(
            "invalid_request",
            "export requires distinct IDs, an absolute destination and authorization",
        ));
    }
    let parent = params
        .destination
        .parent()
        .zip(params.destination.file_name())
        .ok_or_else(|| {
            fail(
                "invalid_request",
                "export destination requires a directory name",
            )
        })?;
    let parent_dir = parent.0.canonicalize().map_err(storage)?;
    let destination = parent_dir.join(parent.1);
    let (_, runtime) = namespace(conn)?;
    if destination.starts_with(
        runtime
            .namespace_dir
            .parent()
            .expect("runtime namespace parent"),
    ) {
        return Err(fail(
            "invalid_request",
            "export destination must be outside runtime storage",
        ));
    }
    let destination_text = destination.to_str().ok_or_else(|| {
        fail(
            "invalid_request",
            "export destination requires a UTF-8 path",
        )
    })?;
    let mut originals = Vec::with_capacity(ids.len());
    for id in ids {
        let original = lookup(conn, actor, id)?;
        let bytes = verified_bytes(conn, &original)?;
        originals.push((original, bytes));
    }
    match DirBuilder::new().mode(0o700).create(&destination) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Err(fail("conflict", "export destination already exists"));
        }
        Err(error) => return Err(storage(error)),
    }
    let result = (|| {
        for (original, bytes) in &originals {
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(destination.join(&original.evidence_id))
                .map_err(storage)?;
            file.write_all(bytes)
                .and_then(|()| file.sync_all())
                .map_err(storage)?;
        }
        File::open(&destination)
            .and_then(|dir| dir.sync_all())
            .map_err(storage)?;
        File::open(&parent_dir)
            .and_then(|dir| dir.sync_all())
            .map_err(storage)?;
        conn.execute(
            "INSERT INTO agent_evidence_exports
             (fleet_id,operator_member_id,operator_generation,request_id,evidence_ids,destination,operator_authorization)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                actor.fleet_id, actor.member_id, actor.generation, request_id,
                json!(ids).to_string(), destination_text, params.operator_authorization
            ],
        )?;
        Ok(json!({
            "export_id":conn.last_insert_rowid(), "destination":destination_text, "evidence_ids":ids
        }))
    })();
    if result.is_err() {
        return CafleetError::merge_cleanup(
            result,
            fs::remove_dir_all(&destination).map_err(storage),
        );
    }
    result
}

pub(crate) fn tombstone(conn: &Connection, fleet_id: i64) -> Result<()> {
    if conn.path().is_some_and(|path| !path.is_empty()) {
        conn.execute(
            "INSERT OR IGNORE INTO agent_evidence_tombstones VALUES (?1)",
            [fleet_id],
        )?;
    }
    Ok(())
}

pub(crate) fn finish_retirement(conn: &Connection, fleet_id: i64) -> Result<()> {
    with_lease(conn, |conn| {
        let pending: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_evidence_tombstones WHERE fleet_id=?1)",
            [fleet_id],
            |row| row.get(0),
        )?;
        if pending {
            let (identity, runtime) = namespace(conn)?;
            let directory = fleet_dir(&runtime, fleet_id);
            match fs::symlink_metadata(&directory) {
                Ok(metadata) => {
                    runtime.validate(&identity)?;
                    validate_private(&metadata, true)?;
                    fs::remove_dir_all(directory).map_err(storage)?;
                    File::open(&runtime.namespace_dir)
                        .and_then(|dir| dir.sync_all())
                        .map_err(storage)?;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(storage(error)),
            }
            conn.execute("DELETE FROM agent_evidence WHERE fleet_id=?1", [fleet_id])?;
            conn.execute(
                "DELETE FROM agent_evidence_tombstones WHERE fleet_id=?1",
                [fleet_id],
            )?;
        }
        Ok(())
    })
}

pub(crate) fn recover(conn: &Connection) -> Result<()> {
    assert!(
        conn.is_autocommit(),
        "evidence recovery starts outside request transactions"
    );
    let retired = fleet_ids(conn, "SELECT fleet_id FROM agent_evidence_tombstones")?;
    for fleet_id in retired {
        finish_retirement(conn, fleet_id)?;
    }
    let active = fleet_ids(conn, "SELECT fleet_id FROM fleets WHERE deleted_at IS NULL")?;
    for fleet_id in active {
        with_lease(conn, |conn| collect_orphans(conn, fleet_id))?;
    }
    Ok(())
}

fn fleet_ids(conn: &Connection, sql: &str) -> Result<Vec<i64>> {
    let mut query = conn.prepare(sql)?;
    Ok(query
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn collect_orphans(conn: &Connection, fleet_id: i64) -> Result<()> {
    let (identity, runtime) = namespace(conn)?;
    let directory = fleet_dir(&runtime, fleet_id);
    match fs::symlink_metadata(&directory) {
        Ok(metadata) => {
            runtime.validate(&identity)?;
            validate_private(&metadata, true)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(storage(error)),
    }
    for entry in fs::read_dir(&directory).map_err(storage)? {
        let entry = entry.map_err(storage)?;
        let metadata = fs::symlink_metadata(entry.path()).map_err(storage)?;
        if !metadata.is_file()
            || !metadata
                .modified()
                .map_err(storage)?
                .elapsed()
                .is_ok_and(|age| age >= ORPHAN_AGE)
        {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if name.starts_with(PREPARATION_PREFIX) || (opaque_id(name) && !conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_evidence WHERE evidence_id=?1 AND fleet_id=?2)",
            params![name, fleet_id], |row| row.get::<_, bool>(0),
        )?) {
            fs::remove_file(entry.path()).map_err(storage)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::broker::members::test_support::{placement, register_member};
    use crate::db::test_support::initialized_file_conn;
    use rusqlite::Connection;
    use serde_json::json;
    use tempfile::tempdir;

    fn director(conn: &mut Connection, name: &str) -> Actor {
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

    #[test]
    fn recovery_collects_only_old_unreferenced_publications() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let actor = director(&mut conn, "producer");
        let committed = publish(&conn, &actor, "report", "director", b"committed").unwrap();
        let abandoned = {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            let id = publish(&tx, &actor, "report", "director", b"abandoned").unwrap();
            tx.rollback().unwrap();
            id
        };
        let directory = evidence_dir(&conn, actor.fleet_id, false).unwrap();
        fs::write(directory.join(".preparing-stale"), b"stale preparation").unwrap();
        fs::write(directory.join(".preparing-recent"), b"recent preparation").unwrap();
        let cases = [
            ("committed original", committed.as_str(), true, true),
            ("abandoned original", abandoned.as_str(), true, false),
            ("old preparation", ".preparing-stale", true, false),
            ("recent preparation", ".preparing-recent", false, true),
        ];
        let past = std::time::SystemTime::now() - ORPHAN_AGE - Duration::from_secs(60);
        for (name, file, old, _) in cases {
            let file =
                File::open(directory.join(file)).unwrap_or_else(|error| panic!("{name}: {error}"));
            if old {
                file.set_times(fs::FileTimes::new().set_modified(past))
                    .unwrap();
            }
        }
        recover(&conn).unwrap();
        for (name, file, _, survives) in cases {
            assert_eq!(directory.join(file).exists(), survives, "{name}");
        }
        assert_eq!(read(&conn, &actor, &committed).unwrap(), b"committed");
        let expired = read(&conn, &actor, &abandoned).unwrap_err();
        assert!(expired.message().starts_with("not_found"), "{expired}");
    }

    #[test]
    fn an_open_evidence_read_fences_retirement_and_new_reads_expire_after_commit() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let actor = director(&mut conn, "producer");
        let bytes = b"Original evidence\n";
        let id = publish(&conn, &actor, "report", "director", bytes).unwrap();
        let original_path = path(&conn, &actor, &id).unwrap();
        let url = format!("sqlite:///{}", conn.path().unwrap());
        let retirement = crate::db::connect(&url).unwrap();
        retirement.busy_timeout(Duration::ZERO).unwrap();
        let retire = || -> Result<()> {
            let tx = Transaction::new_unchecked(&retirement, TransactionBehavior::Immediate)?;
            crate::broker::fleets::delete_fleet_rows(&tx, actor.fleet_id)?;
            tx.commit()?;
            Ok(())
        };

        with_lease(&conn, |leased| {
            let original = lookup(leased, &actor, &id)?;
            let error = retire().expect_err("retirement must wait for the open read");
            assert!(matches!(error, CafleetError::DatabaseBusy(_)), "{error}");
            assert_eq!(verified_bytes(leased, &original)?, bytes);
            Ok(())
        })
        .unwrap();

        retire().unwrap();
        assert!(original_path.exists());
        let expired = read(&conn, &actor, &id).unwrap_err();
        assert!(expired.message().starts_with("not_found"), "{expired}");
        recover(&conn).unwrap();
        assert!(!original_path.exists());
    }

    #[test]
    fn utf8_reads_preserve_text_and_page_on_byte_boundaries() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let actor = director(&mut conn, "producer");
        let text = "Aé界🙂\n ";
        let result = handle(
            &conn,
            &actor,
            "evidence-publish",
            &json!({"kind": "report", "scope": "director", "text": text}),
            "publish",
        )
        .unwrap();
        let id = result["evidence_id"].as_str().unwrap();
        assert_eq!(result["length"], text.len());
        let cases = [
            ("exact original", json!({"evidence_id": id}), text, 0),
            (
                "page before a split code point",
                json!({"evidence_id": id, "offset": 1, "length": 4, "format": "utf8"}),
                "é",
                1,
            ),
        ];
        for (name, params, expected, offset) in cases {
            let page = handle(&conn, &actor, "evidence-read", &params, "read").unwrap();
            assert_eq!(page["text"], expected, "{name}");
            assert_eq!(page["offset"], offset, "{name}");
            assert_eq!(page["length"], expected.len(), "{name}");
        }

        let error = handle(
            &conn,
            &actor,
            "evidence-read",
            &json!({"evidence_id": id, "offset": 2}),
            "split-offset",
        )
        .unwrap_err();
        assert!(error.message().starts_with("invalid_request"), "{error}");
    }

    #[test]
    fn private_evidence_is_readable_by_its_producer_and_director() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let owner = director(&mut conn, "owner");
        let foreign = director(&mut conn, "other fleet");
        let member = register_member(
            &mut conn,
            owner.fleet_id,
            "producer",
            &placement(Some("%1")),
        )
        .unwrap();
        let peer = register_member(
            &mut conn,
            owner.fleet_id,
            "unassigned",
            &placement(Some("%2")),
        )
        .unwrap();
        let producer = Actor {
            member_id: member.member_id,
            ..owner.clone()
        };
        let unassigned = Actor {
            member_id: peer.member_id,
            ..owner.clone()
        };
        let bytes = b"Private report";
        let id = publish(&conn, &producer, "report", "director", bytes).unwrap();
        for (name, reader) in [("producer", &producer), ("director", &owner)] {
            assert_eq!(read(&conn, reader, &id).unwrap(), bytes, "{name}");
        }
        for (name, reader) in [("unassigned", &unassigned), ("cross-fleet", &foreign)] {
            let error = read(&conn, reader, &id).unwrap_err();
            assert!(error.message().starts_with("forbidden"), "{name}: {error}");
        }
    }

    #[test]
    fn partial_reads_fail_when_bytes_outside_the_requested_range_are_corrupt() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let actor = director(&mut conn, "producer");
        let id = publish(&conn, &actor, "report", "director", b"original").unwrap();
        std::fs::write(path(&conn, &actor, &id).unwrap(), b"originam").unwrap();
        let error = handle(
            &conn,
            &actor,
            "evidence-read",
            &json!({"evidence_id": id, "offset": 0, "length": 1}),
            "read-corrupt",
        )
        .unwrap_err();
        assert!(error.message().starts_with("integrity_error"), "{error}");
    }

    #[test]
    fn native_director_cannot_export_without_operator_authority() {
        let dir = tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let actor = director(&mut conn, "producer");
        let id = publish(&conn, &actor, "report", "director", b"private").unwrap();
        let destination = dir.path().join("export");
        let error = handle(
            &conn,
            &actor,
            "evidence-export",
            &json!({
                "evidence_ids": [id],
                "destination": destination,
                "operator_authorization": "unverified approval"
            }),
            "export",
        )
        .unwrap_err();
        assert!(error.message().starts_with("forbidden"), "{error}");
        assert!(!destination.exists());
    }
}
