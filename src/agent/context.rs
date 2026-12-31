use super::{Actor, capability_generation, evidence, fail};
use crate::digest::{canonical_json, sha256_hex};
use crate::error::Result;
use nix::fcntl::{AT_FDCWD, OFlag, openat, readlinkat};
use nix::sys::stat::Mode;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

pub(crate) const SCHEMA: &str = "
CREATE TABLE agent_context_snapshots (
    fleet_id INTEGER NOT NULL REFERENCES fleets(fleet_id) ON DELETE CASCADE,
    member_id INTEGER NOT NULL REFERENCES members(member_id),
    snapshot_id TEXT NOT NULL,
    evidence_id TEXT NOT NULL,
    PRIMARY KEY (fleet_id, member_id, snapshot_id)
);
CREATE TABLE agent_context_blobs (
    fleet_id INTEGER NOT NULL REFERENCES fleets(fleet_id) ON DELETE CASCADE,
    member_id INTEGER NOT NULL REFERENCES members(member_id),
    digest TEXT NOT NULL,
    evidence_id TEXT NOT NULL,
    PRIMARY KEY (fleet_id, member_id, digest)
);
CREATE TABLE agent_context_cursors (
    cursor TEXT PRIMARY KEY DEFAULT (lower(hex(randomblob(16)))),
    fleet_id INTEGER NOT NULL REFERENCES fleets(fleet_id) ON DELETE CASCADE,
    member_id INTEGER NOT NULL REFERENCES members(member_id),
    binding TEXT NOT NULL,
    position INTEGER NOT NULL CHECK(position >= 0),
    UNIQUE (fleet_id, member_id, binding, position)
);
CREATE TRIGGER retire_agent_context AFTER UPDATE OF deleted_at ON fleets
WHEN NEW.deleted_at IS NOT NULL BEGIN
    DELETE FROM agent_context_cursors WHERE fleet_id=NEW.fleet_id;
    DELETE FROM agent_context_snapshots WHERE fleet_id=NEW.fleet_id;
    DELETE FROM agent_context_blobs WHERE fleet_id=NEW.fleet_id;
END;
";

const FORMAT: u32 = 2;
const MAX_PAGE_BYTES: usize = 32 * 1024;
const MAX_PAGE_RECORDS: usize = 100;
const MAX_CAPTURE_BYTES: usize = 64 * 1024 * 1024;
const MAX_CAPTURE_ENTRIES: usize = 10_000;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum Query {
    Snapshot {
        repository: PathBuf,
        snapshot_id: Option<String>,
        base: Option<String>,
        path: Option<String>,
    },
    Read {
        repository: PathBuf,
        snapshot_id: Option<String>,
        path: String,
        offset: Option<usize>,
        length: Option<usize>,
    },
    Search {
        repository: PathBuf,
        snapshot_id: Option<String>,
        path: Option<String>,
        term: String,
        cursor: Option<String>,
    },
    Symbols {
        repository: PathBuf,
        snapshot_id: Option<String>,
        path: Option<String>,
        term: String,
        cursor: Option<String>,
    },
    ReviewScope {
        repository: PathBuf,
        snapshot_id: String,
        reviewer_id: i64,
        paths: Paths,
        dependencies: Dependencies,
        previous: Option<Review>,
    },
    CheckKey {
        repository: PathBuf,
        snapshot_id: String,
        command: Vec<String>,
        dependencies: Option<Fingerprints>,
        configuration: Option<Fingerprints>,
        toolchain: Option<Fingerprints>,
        external_inputs: Option<Fingerprints>,
        harness_version: Option<String>,
        previous_key: Option<String>,
    },
    Project {
        repository: PathBuf,
        evidence_id: String,
        format: Projection,
        fields: Option<Paths>,
        cursor: Option<String>,
    },
    CheckSummary {
        repository: PathBuf,
        evidence_id: String,
    },
    ReviewHandoff {
        repository: PathBuf,
        snapshot_id: String,
        review_record_id: String,
    },
}

type Paths = BTreeSet<String>;
type Dependencies = BTreeMap<String, Paths>;
type Fingerprints = BTreeMap<String, String>;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Projection {
    Json,
    JsonLines,
    Lines,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CheckObservation {
    command: Vec<String>,
    exit_code: Option<i32>,
    signal: Option<i32>,
    duration_ms: Option<u64>,
    covered_scope: Option<Paths>,
    missing_coverage: Option<Paths>,
    warnings: Option<u64>,
    failed: Option<Vec<Failure>>,
    skipped: Option<BTreeMap<String, String>>,
    stdout_evidence_id: Option<String>,
    stderr_evidence_id: Option<String>,
    output_truncated: Option<bool>,
    tool_versions: Option<Fingerprints>,
    environment_id: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Failure {
    case: String,
    group: String,
    path: Option<String>,
    line: Option<usize>,
    context_evidence_id: Option<String>,
    baseline_evidence_id: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HandoffRecord {
    task_id: i64,
    task_revision: i64,
    snapshot_id: String,
    reviewer_id: i64,
    paths: Paths,
    requirements_evidence_id: String,
    markers_evidence_id: String,
    check_evidence_ids: Vec<String>,
    dependencies: Dependencies,
    previous: Option<Review>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Review {
    snapshot_id: String,
    reviewer_id: i64,
    paths: Paths,
    dependencies: Dependencies,
    complete: bool,
    open_finding_paths: Paths,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Snapshot {
    version: u32,
    repository: PathBuf,
    repository_device: u64,
    repository_inode: u64,
    selection: Option<String>,
    head: String,
    base: Option<String>,
    refs: String,
    status: String,
    index_flags: String,
    committed_changes: String,
    entries: BTreeMap<String, Entry>,
}

#[derive(Default, Serialize, Deserialize, PartialEq, Eq)]
struct Entry {
    base: Option<GitObject>,
    head: Option<GitObject>,
    index: BTreeMap<u8, GitObject>,
    worktree: Option<Worktree>,
    untracked: bool,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct GitObject {
    mode: String,
    oid: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Worktree {
    mode: String,
    digest: Option<String>,
}

fn invalid(reason: impl AsRef<str>) -> crate::error::CafleetError {
    fail("invalid_request", reason.as_ref())
}

fn storage(error: impl std::fmt::Display) -> crate::error::CafleetError {
    fail("unavailable", error)
}

fn utf8(raw: Vec<u8>) -> Result<String> {
    String::from_utf8(raw).map_err(|_| fail("unsupported", "Git output contains non-UTF-8 names"))
}

fn git_command(repository: &Path) -> Command {
    let mut command = Command::new("git");
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_EXTERNAL_DIFF",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
    ] {
        command.env_remove(key);
    }
    command
        .current_dir(repository)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ]);
    command
}

fn git_output(command: &mut Command, args: &[&str]) -> Result<Vec<u8>> {
    let output = command.args(args).output().map_err(storage)?;
    if !output.status.success() {
        return Err(storage(format!(
            "git {}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(output.stdout)
}

fn git(repository: &Path, args: &[&str]) -> Result<Vec<u8>> {
    git_output(&mut git_command(repository), args)
}

fn git_selection(command: &mut Command, args: &[&str], selection: Option<&str>) -> Result<Vec<u8>> {
    match selection {
        Some(path) => git_output(command, &[args, &["--", path]].concat()),
        None => git_output(command, args),
    }
}

fn status(repository: &Path, selection: Option<&str>) -> Result<String> {
    let keys = utf8(git(
        repository,
        &["config", "--null", "--list", "--name-only"],
    )?)?;
    let mut command = git_command(repository);
    // Refreshing a tracked file can invoke its configured clean filter.
    for key in git_records(&keys) {
        if key.starts_with("filter.")
            && [".clean", ".process", ".required"]
                .iter()
                .any(|suffix| key.ends_with(suffix))
        {
            let value = if key.ends_with(".required") {
                "false"
            } else {
                ""
            };
            command.args(["-c", &format!("{key}={value}")]);
        }
    }
    utf8(git_selection(
        &mut command,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=all",
            "--ignore-submodules=dirty",
        ],
        selection,
    )?)
}

fn validate_repository(repository: &Path) -> Result<()> {
    if !repository.is_absolute() || repository.canonicalize().map_err(storage)? != repository {
        return Err(invalid(
            "repository must be the canonical absolute checkout root",
        ));
    }
    let output = utf8(git(repository, &["rev-parse", "--show-toplevel"])?)?;
    if output.strip_suffix('\n').map(Path::new) != Some(repository) {
        return Err(invalid("repository must be the Git checkout root"));
    }
    Ok(())
}

fn components(path: &str) -> Result<Vec<&std::ffi::OsStr>> {
    let mut names = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(name) if name != ".git" => names.push(name),
            _ => return Err(invalid("path must stay inside the repository")),
        }
    }
    if names.is_empty() || path.as_bytes().contains(&0) {
        return Err(invalid("path must name an entry in the repository"));
    }
    Ok(names)
}

fn read_worktree(root: &File, path: &str, budget: usize) -> Result<Option<(String, Vec<u8>)>> {
    let names = components(path)?;
    let (leaf, directories) = names.split_last().expect("validated path has a leaf");
    let mut parent = root.try_clone().map_err(storage)?;
    let directory_flags =
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
    for name in directories {
        match openat(&parent, *name, directory_flags, Mode::empty()) {
            Ok(fd) => parent = File::from(fd),
            Err(
                nix::errno::Errno::ENOENT | nix::errno::Errno::ENOTDIR | nix::errno::Errno::ELOOP,
            ) => return Ok(None),
            Err(error) => return Err(storage(error)),
        }
    }

    let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC;
    let file = match openat(&parent, *leaf, flags, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(nix::errno::Errno::ENOENT) => return Ok(None),
        Err(nix::errno::Errno::ELOOP) => {
            let target = readlinkat(&parent, *leaf).map_err(storage)?;
            return Ok(Some((
                "120000".to_owned(),
                target.as_os_str().as_bytes().to_vec(),
            )));
        }
        Err(error) => return Err(storage(error)),
    };
    let metadata = file.metadata().map_err(storage)?;
    if metadata.is_dir() {
        return Ok(None);
    }
    if !metadata.is_file() {
        return Err(fail(
            "unsupported",
            "checkout entry is neither a file nor a symbolic link",
        ));
    }
    let mode = if metadata.mode() & 0o100 == 0 {
        "100644"
    } else {
        "100755"
    };
    let mut bytes = Vec::new();
    file.take(u64::try_from(budget).map_err(storage)? + 1)
        .read_to_end(&mut bytes)
        .map_err(storage)?;
    if bytes.len() > budget {
        return Err(fail(
            "incomplete",
            "snapshot exceeds its source byte budget; select a narrower path",
        ));
    }
    Ok(Some((mode.to_owned(), bytes)))
}

fn git_records(raw: &str) -> impl Iterator<Item = &str> {
    raw.split_terminator('\0')
}

fn git_entries(raw: &str) -> Result<impl Iterator<Item = Result<(&str, GitObject, &str)>>> {
    if !raw.is_empty() && !raw.ends_with('\0') {
        return Err(storage("Git returned an incomplete entry list"));
    }
    Ok(git_records(raw).map(|record| {
        let (header, path) = record
            .split_once('\t')
            .ok_or_else(|| storage("invalid Git entry"))?;
        let fields: Vec<_> = header.split(' ').collect();
        let [mode, middle, last] = fields.as_slice() else {
            return Err(storage("invalid Git entry header"));
        };
        let (oid, stage) = if matches!(*middle, "blob" | "commit") {
            (*last, "0")
        } else {
            (*middle, *last)
        };
        Ok((
            path,
            GitObject {
                mode: (*mode).into(),
                oid: oid.into(),
            },
            stage,
        ))
    }))
}

fn capture(
    repository: &Path,
    base: Option<&str>,
    selection: Option<&str>,
    mut file_bytes: impl FnMut(&str, &[u8]) -> Result<()>,
) -> Result<Snapshot> {
    let directory_flags =
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
    let root =
        File::from(openat(AT_FDCWD, repository, directory_flags, Mode::empty()).map_err(storage)?);
    let root_metadata = root.metadata().map_err(storage)?;
    let head = utf8(git(repository, &["rev-parse", "--verify", "HEAD"])?)?
        .trim_end()
        .to_owned();
    let refs = utf8(git(
        repository,
        &["for-each-ref", "--format=%(objectname) %(refname)"],
    )?)?;
    let status = status(repository, selection)?;
    let mut entries = BTreeMap::<String, Entry>::new();

    let head_tree = utf8(git_selection(
        &mut git_command(repository),
        &["ls-tree", "-rz", &head],
        selection,
    )?)?;
    for record in git_entries(&head_tree)? {
        let (path, object, _) = record?;
        entries.entry(path.into()).or_default().head = Some(object);
    }

    let mut committed_changes = String::new();
    if let Some(base) = base {
        if !matches!(base.len(), 40 | 64) || !base.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(invalid("base must be a full commit object ID"));
        }
        git(
            repository,
            &["cat-file", "-e", &format!("{base}^{{commit}}")],
        )?;
        let tree = utf8(git_selection(
            &mut git_command(repository),
            &["ls-tree", "-rz", base],
            selection,
        )?)?;
        for record in git_entries(&tree)? {
            let (path, object, _) = record?;
            entries.entry(path.into()).or_default().base = Some(object);
        }
        committed_changes = utf8(git_selection(
            &mut git_command(repository),
            &[
                "diff-tree",
                "-r",
                "-z",
                "--raw",
                "--no-ext-diff",
                "--no-textconv",
                "--find-renames",
                base,
                &head,
            ],
            selection,
        )?)?;
    }

    let index = utf8(git_selection(
        &mut git_command(repository),
        &["ls-files", "--stage", "-z"],
        selection,
    )?)?;
    let index_flags = utf8(git_selection(
        &mut git_command(repository),
        &["ls-files", "-v", "-z"],
        selection,
    )?)?;
    for record in git_entries(&index)? {
        let (path, object, stage) = record?;
        let stage = stage.parse().map_err(storage)?;
        entries
            .entry(path.into())
            .or_default()
            .index
            .insert(stage, object);
    }
    let untracked = utf8(git_selection(
        &mut git_command(repository),
        &["ls-files", "--others", "--exclude-standard", "-z"],
        selection,
    )?)?;
    for path in git_records(&untracked) {
        entries.entry(path.into()).or_default().untracked = true;
    }

    if let Some(path) = selection {
        entries.retain(|candidate, _| Path::new(candidate).starts_with(path));
    }
    if entries.len() > MAX_CAPTURE_ENTRIES {
        return Err(fail(
            "incomplete",
            "snapshot exceeds its entry budget; select a narrower path",
        ));
    }
    let mut budget = MAX_CAPTURE_BYTES;
    for (path, entry) in &mut entries {
        if entry.index.values().any(|object| object.mode == "160000") {
            entry.worktree = Some(Worktree {
                mode: "160000".into(),
                digest: None,
            });
        } else if (!entry.index.is_empty() || entry.untracked)
            && let Some((mode, bytes)) = read_worktree(&root, path, budget)?
        {
            budget = budget
                .checked_sub(bytes.len())
                .ok_or_else(|| fail("incomplete", "snapshot exceeds its source byte budget"))?;
            let digest = sha256_hex(&bytes);
            file_bytes(&digest, &bytes)?;
            entry.worktree = Some(Worktree {
                mode,
                digest: Some(digest),
            });
        }
    }
    Ok(Snapshot {
        version: FORMAT,
        repository: repository.into(),
        repository_device: root_metadata.dev(),
        repository_inode: root_metadata.ino(),
        selection: selection.map(str::to_owned),
        head,
        base: base.map(str::to_owned),
        refs,
        status,
        index_flags,
        committed_changes,
        entries,
    })
}

fn stored_blob(conn: &Connection, actor: &Actor, digest: &str) -> Result<Option<String>> {
    Ok(conn.query_row(
        "SELECT evidence_id FROM agent_context_blobs WHERE fleet_id=?1 AND (member_id=?2 OR ?4) AND digest=?3
         ORDER BY member_id=?2 DESC, member_id LIMIT 1",
        params![actor.fleet_id, actor.member_id, digest, actor.is_director()], |row| row.get(0),
    ).optional()?)
}

fn publish_blob(conn: &Connection, actor: &Actor, digest: &str, bytes: &[u8]) -> Result<String> {
    if let Some(id) = stored_blob(conn, actor, digest)? {
        return Ok(id);
    }
    let id = evidence::publish(conn, actor, "repository", "director", bytes)?;
    conn.execute(
        "INSERT INTO agent_context_blobs (fleet_id, member_id, digest, evidence_id) VALUES (?1, ?2, ?3, ?4)",
        params![actor.fleet_id, actor.member_id, digest, id],
    )?;
    Ok(id)
}

fn snapshot(
    conn: &Connection,
    actor: &Actor,
    repository: &Path,
    base: Option<&str>,
    selection: Option<&str>,
) -> Result<(String, Snapshot)> {
    if let Some(path) = selection {
        components(path)?;
    }
    let first = capture(repository, base, selection, |_, _| Ok(()))?;
    let second = capture(repository, base, selection, |digest, bytes| {
        publish_blob(conn, actor, digest, bytes).map(drop)
    })?;
    if first != second {
        return Err(fail(
            "stale_revision",
            "repository changed during snapshot capture",
        ));
    }
    let manifest = serde_json::to_vec(&second).map_err(storage)?;
    let id = sha256_hex(&manifest);
    let manifest_id = publish_blob(conn, actor, &id, &manifest)?;
    conn.execute(
        "INSERT INTO agent_context_snapshots (fleet_id, member_id, snapshot_id, evidence_id) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (fleet_id, member_id, snapshot_id) DO NOTHING",
        params![actor.fleet_id, actor.member_id, id, manifest_id],
    )?;
    Ok((id, second))
}

fn load(conn: &Connection, actor: &Actor, repository: &Path, id: &str) -> Result<Snapshot> {
    let evidence_id: String = conn.query_row(
        "SELECT evidence_id FROM agent_context_snapshots WHERE fleet_id=?1 AND (member_id=?2 OR ?4) AND snapshot_id=?3
         ORDER BY member_id=?2 DESC, member_id LIMIT 1",
        params![actor.fleet_id, actor.member_id, id, actor.is_director()], |row| row.get(0),
    ).optional()?.ok_or_else(|| fail("unavailable", "snapshot is outside the current evidence scope"))?;
    let manifest = evidence::read(conn, actor, &evidence_id)?;
    if sha256_hex(&manifest) != id {
        return Err(storage(
            "stored repository manifest does not match its digest",
        ));
    }
    let snapshot: Snapshot = serde_json::from_slice(&manifest).map_err(storage)?;
    if snapshot.repository != repository || snapshot.version != FORMAT {
        return Err(fail(
            "conflict",
            "snapshot belongs to a different repository or format",
        ));
    }
    Ok(snapshot)
}

fn selected_snapshot(
    conn: &Connection,
    actor: &Actor,
    repository: &Path,
    id: Option<String>,
    selection: Option<&str>,
) -> Result<(String, Snapshot)> {
    match id {
        Some(id) => Ok((id.clone(), load(conn, actor, repository, &id)?)),
        None => snapshot(conn, actor, repository, None, selection),
    }
}

fn entry_evidence(conn: &Connection, actor: &Actor, entry: &Entry) -> Result<String> {
    let digest = entry
        .worktree
        .as_ref()
        .and_then(|entry| entry.digest.as_deref())
        .ok_or_else(|| fail("unavailable", "snapshot entry has no captured file bytes"))?;
    stored_blob(conn, actor, digest)?
        .ok_or_else(|| storage("snapshot references a missing repository blob"))
}

fn snapshot_changes(current: &Snapshot, previous: &Snapshot) -> Paths {
    current
        .entries
        .keys()
        .chain(previous.entries.keys())
        .filter(|path| current.entries.get(*path) != previous.entries.get(*path))
        .cloned()
        .collect()
}

fn has_submodules(snapshot: &Snapshot) -> bool {
    snapshot.entries.values().any(|entry| {
        entry
            .worktree
            .as_ref()
            .is_some_and(|file| file.mode == "160000")
    })
}

fn manifest_evidence(conn: &Connection, actor: &Actor, snapshot: &Snapshot) -> Result<String> {
    let mut files = BTreeMap::new();
    for (path, entry) in &snapshot.entries {
        if let Some(digest) = entry
            .worktree
            .as_ref()
            .and_then(|entry| entry.digest.as_deref())
        {
            let id = stored_blob(conn, actor, digest)?
                .ok_or_else(|| storage("snapshot references a missing repository blob"))?;
            files.insert(path, id);
        }
    }
    let bytes = serde_json::to_vec(&json!({"snapshot": snapshot, "file_evidence_ids": files}))
        .map_err(storage)?;
    publish_blob(conn, actor, &sha256_hex(&bytes), &bytes)
}

fn base_changes(current: &Snapshot) -> Result<Paths> {
    let mut changed: Paths = current
        .entries
        .iter()
        .filter(|(_, entry)| current.base.is_some() && entry.base != entry.head)
        .map(|(path, _)| path.clone())
        .collect();
    let mut records = git_records(&current.status);
    while let Some(record) = records.next() {
        let fields = match record.as_bytes().first() {
            Some(b'1') => 9,
            Some(b'2') => 10,
            Some(b'u') => 11,
            Some(b'?') => 2,
            Some(b'#' | b'!') => continue,
            _ => return Err(storage("invalid Git status record")),
        };
        let path = record
            .splitn(fields, ' ')
            .nth(fields - 1)
            .ok_or_else(|| storage("Git status record omitted a path"))?;
        changed.insert(path.into());
        if record.starts_with('2') {
            let source = records
                .next()
                .ok_or_else(|| storage("Git rename omitted its source"))?;
            changed.insert(source.into());
        }
    }
    Ok(changed)
}

fn summary(
    conn: &Connection,
    actor: &Actor,
    repository: &Path,
    expected: Option<String>,
    base: Option<&str>,
    selection: Option<&str>,
) -> Result<Value> {
    let previous = expected
        .as_deref()
        .map(|id| load(conn, actor, repository, id))
        .transpose()?;
    let base = base.or_else(|| {
        previous
            .as_ref()
            .and_then(|snapshot| snapshot.base.as_deref())
    });
    let selection = selection.or_else(|| {
        previous
            .as_ref()
            .and_then(|snapshot| snapshot.selection.as_deref())
    });
    if let Some(previous) = &previous
        && previous.selection.as_deref() != selection
    {
        return Err(fail(
            "conflict",
            "snapshot comparison requires the same path selection",
        ));
    }
    let (id, current) = snapshot(conn, actor, repository, base, selection)?;
    let changed = match previous.as_ref() {
        Some(previous) => snapshot_changes(&current, previous),
        None => base_changes(&current)?,
    };
    let evidence_id = manifest_evidence(conn, actor, &current)?;
    let mut result = json!({"snapshot_id": id, "unchanged": expected.as_deref() == Some(&id),
        "head": current.head, "base": current.base, "selection": current.selection, "coverage": "git-objects-and-worktree-files",
        "submodule_coverage": if has_submodules(&current) { "gitlinks-and-status" } else { "absent" },
        "evidence_id": evidence_id, "changed_path_count": changed.len(), "changed_paths": changed});
    if changed.len() > MAX_PAGE_RECORDS
        || serde_json::to_vec(&result).map_err(storage)?.len() > MAX_PAGE_BYTES
    {
        let bytes = serde_json::to_vec(&changed).map_err(storage)?;
        result["changed_paths"] = Value::Null;
        result["changed_paths_evidence_id"] =
            json!(publish_blob(conn, actor, &sha256_hex(&bytes), &bytes)?);
    }
    Ok(result)
}

fn read_entry(
    conn: &Connection,
    actor: &Actor,
    id: &str,
    snapshot: &Snapshot,
    path: &str,
    offset: Option<usize>,
    length: Option<usize>,
) -> Result<Value> {
    components(path)?;
    let entry = snapshot
        .entries
        .get(path)
        .ok_or_else(|| fail("unavailable", "path is absent from the snapshot"))?;
    let original_id = entry_evidence(conn, actor, entry)?;
    if offset.is_none() && length.is_none() {
        return Ok(json!({"snapshot_id": id, "evidence_id": original_id, "path": path}));
    }
    let bytes = evidence::read(conn, actor, &original_id)?;
    let offset = offset.unwrap_or(0);
    if offset > bytes.len() {
        return Err(invalid("offset is outside the file"));
    }
    let length = length
        .unwrap_or(bytes.len() - offset)
        .min(bytes.len() - offset);
    let range = &bytes[offset..offset + length];
    let evidence_id = publish_blob(conn, actor, &sha256_hex(range), range)?;
    Ok(
        json!({"snapshot_id": id, "evidence_id": evidence_id, "original_evidence_id": original_id,
        "path": path, "offset": offset, "length": length}),
    )
}

fn page_start(
    conn: &Connection,
    actor: &Actor,
    binding: &str,
    cursor: Option<&str>,
) -> Result<usize> {
    let Some(cursor) = cursor else { return Ok(0) };
    let position: i64 = conn.query_row(
        "SELECT position FROM agent_context_cursors WHERE cursor=?1 AND fleet_id=?2 AND member_id=?3 AND binding=?4",
        params![cursor, actor.fleet_id, actor.member_id, binding], |row| row.get(0),
    ).optional()?.ok_or_else(|| fail("stale_cursor", "cursor does not match the reader and query snapshot"))?;
    usize::try_from(position).map_err(storage)
}

fn next_cursor(conn: &Connection, actor: &Actor, binding: &str, position: usize) -> Result<String> {
    let position = i64::try_from(position).map_err(storage)?;
    Ok(conn.query_row(
        "INSERT INTO agent_context_cursors (fleet_id, member_id, binding, position) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (fleet_id, member_id, binding, position) DO UPDATE SET position=excluded.position RETURNING cursor",
        params![actor.fleet_id, actor.member_id, binding, position], |row| row.get(0),
    )?)
}

struct Search<'a> {
    snapshot_id: &'a str,
    snapshot: &'a Snapshot,
    path: Option<&'a str>,
    term: &'a str,
    cursor: Option<&'a str>,
    symbols: bool,
}

struct Definition {
    name: String,
    kind: &'static str,
    span: proc_macro2::Span,
}

#[derive(Default)]
struct RustDefinitions(Vec<Definition>);

impl RustDefinitions {
    fn push(&mut self, name: &syn::Ident, kind: &'static str, item: &impl Spanned) {
        self.0.push(Definition {
            name: name.to_string(),
            kind,
            span: item.span(),
        });
    }
}

impl<'ast> Visit<'ast> for RustDefinitions {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        use syn::Item;
        match item {
            Item::Const(node) => self.push(&node.ident, "constant", node),
            Item::Enum(node) => self.push(&node.ident, "enum", node),
            Item::Fn(node) => self.push(&node.sig.ident, "function", node),
            Item::Macro(node) => {
                if let Some(name) = &node.ident {
                    self.push(name, "macro", node);
                }
            }
            Item::Mod(node) => self.push(&node.ident, "module", node),
            Item::Static(node) => self.push(&node.ident, "static", node),
            Item::Struct(node) => self.push(&node.ident, "struct", node),
            Item::Trait(node) => self.push(&node.ident, "trait", node),
            Item::TraitAlias(node) => self.push(&node.ident, "trait_alias", node),
            Item::Type(node) => self.push(&node.ident, "type", node),
            Item::Union(node) => self.push(&node.ident, "union", node),
            _ => {}
        }
        visit::visit_item(self, item);
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        use syn::ImplItem;
        match item {
            ImplItem::Const(node) => self.push(&node.ident, "constant", node),
            ImplItem::Fn(node) => self.push(&node.sig.ident, "method", node),
            ImplItem::Type(node) => self.push(&node.ident, "type", node),
            _ => {}
        }
        visit::visit_impl_item(self, item);
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        use syn::TraitItem;
        match item {
            TraitItem::Const(node) => self.push(&node.ident, "constant", node),
            TraitItem::Fn(node) => self.push(&node.sig.ident, "method", node),
            TraitItem::Type(node) => self.push(&node.ident, "type", node),
            _ => {}
        }
        visit::visit_trait_item(self, item);
    }

    fn visit_foreign_item(&mut self, item: &'ast syn::ForeignItem) {
        use syn::ForeignItem;
        match item {
            ForeignItem::Fn(node) => self.push(&node.sig.ident, "function", node),
            ForeignItem::Static(node) => self.push(&node.ident, "static", node),
            ForeignItem::Type(node) => self.push(&node.ident, "type", node),
            _ => {}
        }
        visit::visit_foreign_item(self, item);
    }

    fn visit_variant(&mut self, variant: &'ast syn::Variant) {
        self.push(&variant.ident, "variant", variant);
        visit::visit_variant(self, variant);
    }
}

fn syntax_matches(path: &str, text: &str, term: &str) -> Option<Vec<Value>> {
    if Path::new(path).extension()? != "rs"
        || text.starts_with('\u{feff}')
        || text.starts_with("#!") && !text.starts_with("#![")
    {
        return None;
    }
    let file = syn::parse_file(text).ok()?;
    let mut definitions = RustDefinitions::default();
    definitions.visit_file(&file);
    let mut ranges = Vec::new();
    for definition in definitions
        .0
        .into_iter()
        .filter(|definition| definition.name.contains(term))
    {
        let range = definition.span.byte_range();
        if range.is_empty() || text.get(range.clone()).is_none() {
            return None;
        }
        ranges.push((range.start, json!({"line": definition.span.start().line, "end_line": definition.span.end().line,
            "offset": range.start, "length": range.len(), "name": definition.name, "kind": definition.kind,
            "coverage": "rust-syntax", "oversized": range.len() > MAX_PAGE_BYTES})));
    }
    ranges.sort_by_key(|(offset, _)| *offset);
    Some(ranges.into_iter().map(|(_, record)| record).collect())
}

fn lexical_matches<'a>(text: &'a str, term: &'a str) -> impl Iterator<Item = Value> + 'a {
    let mut offset = 0;
    text.split_inclusive('\n')
        .enumerate()
        .filter_map(move |(index, line)| {
            let start = offset;
            offset += line.len();
            line.contains(term).then(|| {
                json!({"line": index + 1, "offset": start, "length": line.len(),
            "coverage": "lexical", "oversized": line.len() > MAX_PAGE_BYTES})
            })
        })
}

fn search(conn: &Connection, actor: &Actor, query: Search<'_>) -> Result<Value> {
    if let Some(path) = query.path {
        components(path)?;
        if let Some(selection) = &query.snapshot.selection
            && !Path::new(path).starts_with(selection)
        {
            return Err(fail(
                "incomplete",
                "query path is outside the snapshot selection",
            ));
        }
    }
    if query.term.is_empty() {
        return Err(invalid("search term must be nonempty"));
    }
    let capability = capability_generation(conn, actor.fleet_id, "repo-query")?;
    let binding = sha256_hex(
        canonical_json(&json!([
            FORMAT,
            actor.generation,
            capability,
            query.snapshot_id,
            query.path,
            query.term,
            query.symbols
        ]))
        .as_bytes(),
    );
    let start = page_start(conn, actor, &binding, query.cursor)?;
    let mut position = 0;
    let mut records = Vec::new();
    let mut byte_count = 512;
    let mut binary_paths = 0;
    let mut parsed_paths = 0;
    let mut lexical_paths = 0;
    let mut cursor = None;
    'files: for (path, entry) in &query.snapshot.entries {
        if query
            .path
            .is_some_and(|filter| !Path::new(path).starts_with(filter))
            || entry
                .worktree
                .as_ref()
                .is_none_or(|file| !matches!(file.mode.as_str(), "100644" | "100755"))
        {
            continue;
        }
        let evidence_id = entry_evidence(conn, actor, entry)?;
        let bytes = evidence::read(conn, actor, &evidence_id)?;
        let text = match std::str::from_utf8(&bytes) {
            Ok(text) if !bytes.contains(&0) => text,
            _ => {
                binary_paths += 1;
                continue;
            }
        };
        let syntax = query
            .symbols
            .then(|| syntax_matches(path, text, query.term))
            .flatten();
        let matches: Box<dyn Iterator<Item = Value>> = if let Some(syntax) = syntax {
            parsed_paths += 1;
            Box::new(syntax.into_iter())
        } else {
            lexical_paths += 1;
            Box::new(lexical_matches(text, query.term))
        };
        for mut record in matches {
            if position < start {
                position += 1;
                continue;
            }
            record["path"] = json!(path);
            record["evidence_id"] = json!(evidence_id);
            let mut size = serde_json::to_vec(&record).map_err(storage)?.len() + 1;
            if size + 512 > MAX_PAGE_BYTES {
                let location = serde_json::to_vec(&record).map_err(storage)?;
                let location_id = publish_blob(conn, actor, &sha256_hex(&location), &location)?;
                record
                    .as_object_mut()
                    .expect("match is an object")
                    .remove("path");
                record["location_evidence_id"] = json!(location_id);
                size = serde_json::to_vec(&record).map_err(storage)?.len() + 1;
            }
            if records.len() == MAX_PAGE_RECORDS || byte_count + size > MAX_PAGE_BYTES {
                cursor = Some(next_cursor(conn, actor, &binding, position)?);
                break 'files;
            }
            records.push(record);
            byte_count += size;
            position += 1;
        }
    }
    let coverage = match (query.symbols, parsed_paths, lexical_paths, binary_paths) {
        (false, _, _, _) => "utf8-text",
        (true, 0, 0, _) => "unsupported",
        (true, 0, _, _) => "lexical",
        (true, _, 0, 0) => "rust-syntax",
        (true, _, _, _) => "mixed",
    };
    Ok(
        json!({"snapshot_id": query.snapshot_id, "coverage": coverage, "binary_paths_seen": binary_paths,
        "matches": records, "cursor": cursor}),
    )
}

fn review_scope(
    current: &Snapshot,
    previous: Option<(&Review, Snapshot)>,
    reviewer: i64,
    mut paths: Paths,
    dependencies: &Dependencies,
) -> Value {
    let Some((prior, before)) = previous else {
        return json!({"mode": "full", "paths": paths});
    };
    let changed = snapshot_changes(current, &before);
    paths.extend(changed.iter().cloned());
    paths.extend(prior.open_finding_paths.iter().cloned());
    let all_dependencies = dependencies.iter().chain(&prior.dependencies);
    let applicable = |path: &String| prior.paths.contains(path) || paths.contains(path);
    let ambiguous = all_dependencies
        .clone()
        .any(|(path, inputs)| !applicable(path) || inputs.iter().any(|input| !applicable(input)));
    if reviewer <= 0
        || reviewer != prior.reviewer_id
        || !prior.complete
        || ambiguous
        || before.base != current.base
        || before.repository_device != current.repository_device
        || before.repository_inode != current.repository_inode
        || before.selection.is_some()
        || has_submodules(&before)
        || has_submodules(current)
        || before.index_flags != current.index_flags && changed.is_empty()
        || before.status != current.status && changed.is_empty()
        || before.refs != current.refs && before.head == current.head
    {
        return json!({"mode": "full", "paths": paths});
    }
    let mut impacted = changed;
    impacted.extend(paths.symmetric_difference(&prior.paths).cloned());
    impacted.extend(prior.open_finding_paths.iter().cloned());
    for path in dependencies.keys().chain(prior.dependencies.keys()) {
        if let (Some(current), Some(previous)) =
            (dependencies.get(path), prior.dependencies.get(path))
            && current != previous
        {
            impacted.insert(path.clone());
        }
    }
    loop {
        let added: Paths = all_dependencies
            .clone()
            .filter(|(_, inputs)| !inputs.is_disjoint(&impacted))
            .map(|(path, _)| path.clone())
            .collect();
        if added.is_subset(&impacted) {
            break;
        }
        impacted.extend(added);
    }
    json!({"mode": "delta", "paths": impacted})
}

fn projected_record(mut location: Value, selected: Value) -> Result<Value> {
    let length = serde_json::to_vec(&selected).map_err(storage)?.len();
    if length > 2048 {
        location["selected_bytes"] = json!(length);
        location["oversized"] = json!(true);
    } else {
        location["selected"] = selected;
    }
    Ok(location)
}

fn select_fields(value: Value, fields: Option<&Paths>) -> Value {
    match (value, fields) {
        (Value::Object(mut object), Some(fields)) => {
            object.retain(|key, _| fields.contains(key));
            Value::Object(object)
        }
        (value, _) => value,
    }
}

fn projection_records(
    bytes: &[u8],
    format: &Projection,
    fields: Option<&Paths>,
) -> Result<Vec<Value>> {
    match format {
        Projection::Json => {
            let document: Value =
                serde_json::from_slice(bytes).map_err(|error| invalid(error.to_string()))?;
            let project = |pointer: String, value| {
                projected_record(json!({"pointer": pointer}), select_fields(value, fields))
            };
            match document {
                Value::Object(object) => object
                    .into_iter()
                    .map(|(key, value)| {
                        project(
                            format!("/{}", key.replace('~', "~0").replace('/', "~1")),
                            value,
                        )
                    })
                    .collect(),
                Value::Array(items) => items
                    .into_iter()
                    .enumerate()
                    .map(|(index, value)| project(format!("/{index}"), value))
                    .collect(),
                scalar => Ok(vec![project(String::new(), scalar)?]),
            }
        }
        Projection::Lines | Projection::JsonLines => {
            let mut offset = 0;
            bytes
                .split_inclusive(|byte| *byte == b'\n')
                .enumerate()
                .map(|(index, line)| {
                    let location =
                        json!({"line": index + 1, "offset": offset, "length": line.len()});
                    offset += line.len();
                    match format {
                        Projection::Lines if line.len() > 2048 => Ok(json!({"line": index + 1,
                        "offset": offset - line.len(), "length": line.len(), "oversized": true})),
                        Projection::Lines => match std::str::from_utf8(line) {
                            Ok(text) => projected_record(location, json!(text)),
                            Err(_) => Ok(json!({"line": index + 1, "offset": offset - line.len(),
                            "length": line.len(), "encoding": "binary"})),
                        },
                        Projection::JsonLines => {
                            let value = serde_json::from_slice(line)
                                .map_err(|error| invalid(error.to_string()))?;
                            projected_record(location, select_fields(value, fields))
                        }
                        Projection::Json => unreachable!("JSON projections use complete documents"),
                    }
                })
                .collect()
        }
    }
}

fn project(
    conn: &Connection,
    actor: &Actor,
    repository: &Path,
    id: &str,
    format: &Projection,
    fields: Option<&Paths>,
    cursor: Option<&str>,
) -> Result<Value> {
    let source = evidence::read(conn, actor, id)?;
    let records = projection_records(&source, format, fields)?;
    let capability = capability_generation(conn, actor.fleet_id, "repo-query")?;
    let binding = sha256_hex(
        canonical_json(&json!([
            FORMAT,
            actor.generation,
            capability,
            repository,
            id,
            format,
            fields
        ]))
        .as_bytes(),
    );
    let start = page_start(conn, actor, &binding, cursor)?;
    let mut page = Vec::new();
    let mut bytes = 512;
    let mut next = None;
    for (index, mut record) in records.iter().cloned().enumerate().skip(start) {
        let serialized = serde_json::to_vec(&record).map_err(storage)?;
        if serialized.len() + 512 > MAX_PAGE_BYTES {
            let pointer = publish_blob(conn, actor, &sha256_hex(&serialized), &serialized)?;
            record = json!({"position": index, "location_evidence_id": pointer, "oversized": true});
        }
        let size = serde_json::to_vec(&record).map_err(storage)?.len() + 1;
        if page.len() == MAX_PAGE_RECORDS || bytes + size > MAX_PAGE_BYTES {
            next = Some(next_cursor(conn, actor, &binding, index)?);
            break;
        }
        page.push(record);
        bytes += size;
    }
    Ok(json!({"evidence_id": id, "count": records.len(), "records": page, "cursor": next}))
}

fn observed<T: serde::de::DeserializeOwned>(
    conn: &Connection,
    actor: &Actor,
    id: &str,
) -> Result<T> {
    serde_json::from_slice(&evidence::read(conn, actor, id)?)
        .map_err(|error| invalid(error.to_string()))
}

fn bounded_evidence(
    conn: &Connection,
    actor: &Actor,
    mut result: Value,
    original: &str,
) -> Result<Value> {
    let bytes = serde_json::to_vec(&result).map_err(storage)?;
    if bytes.len() > MAX_PAGE_BYTES {
        let id = publish_blob(conn, actor, &sha256_hex(&bytes), &bytes)?;
        result = json!({"evidence_id": original, "summary_evidence_id": id, "oversized": true});
    }
    Ok(result)
}

fn check_summary(conn: &Connection, actor: &Actor, id: &str) -> Result<Value> {
    let check: CheckObservation = observed(conn, actor, id)?;
    if check.command.first().is_none_or(String::is_empty)
        || check.exit_code.is_some() && check.signal.is_some()
    {
        return Err(invalid(
            "check observation requires a command and at most one process outcome",
        ));
    }
    let mut diagnostic_groups = BTreeMap::new();
    let mut first_failures = None;
    for original in [&check.stdout_evidence_id, &check.stderr_evidence_id]
        .into_iter()
        .flatten()
    {
        evidence::read(conn, actor, original)?;
    }
    if let Some(failures) = &check.failed {
        for failure in failures {
            *diagnostic_groups.entry(&failure.group).or_insert(0usize) += 1;
            for original in [&failure.context_evidence_id, &failure.baseline_evidence_id]
                .into_iter()
                .flatten()
            {
                evidence::read(conn, actor, original)?;
            }
        }
        first_failures = Some(failures.iter().take(10).collect::<Vec<_>>());
    }
    let mut summary = serde_json::to_value(&check).map_err(storage)?;
    summary["failed"] = json!(first_failures);
    summary["failure_groups"] = json!(check.failed.as_ref().map(|_| diagnostic_groups));
    summary["failed_count"] = json!(check.failed.as_ref().map(Vec::len));
    summary["evidence_id"] = json!(id);
    summary["provenance"] = json!("reported_observation");
    bounded_evidence(conn, actor, summary, id)
}

fn review_handoff(
    conn: &Connection,
    actor: &Actor,
    repository: &Path,
    snapshot_id: &str,
    id: &str,
) -> Result<Value> {
    let record: HandoffRecord = observed(conn, actor, id)?;
    if record.snapshot_id != snapshot_id
        || record.task_id <= 0
        || record.task_revision <= 0
        || record.reviewer_id <= 0
    {
        return Err(fail(
            "conflict",
            "review record does not bind this snapshot and a task revision",
        ));
    }
    let current = load(conn, actor, repository, snapshot_id)?;
    if current.selection.is_some() {
        return Err(fail(
            "incomplete",
            "review handoff requires a repository-wide snapshot",
        ));
    }
    let prior = record
        .previous
        .as_ref()
        .map(|review| load(conn, actor, repository, &review.snapshot_id))
        .transpose()?;
    let scope = review_scope(
        &current,
        record.previous.as_ref().zip(prior),
        record.reviewer_id,
        record.paths.clone(),
        &record.dependencies,
    );
    for pointer in [
        &record.requirements_evidence_id,
        &record.markers_evidence_id,
    ]
    .into_iter()
    .chain(&record.check_evidence_ids)
    {
        evidence::read(conn, actor, pointer)?;
    }
    let snapshot_evidence_id = manifest_evidence(conn, actor, &current)?;
    bounded_evidence(
        conn,
        actor,
        json!({"task_id": record.task_id, "task_revision": record.task_revision,
        "snapshot_id": snapshot_id, "snapshot_evidence_id": snapshot_evidence_id, "evidence_id": id,
        "scope": scope, "requirements_evidence_id": record.requirements_evidence_id,
        "markers_evidence_id": record.markers_evidence_id, "check_evidence_ids": record.check_evidence_ids,
        "reviewer_id": record.reviewer_id, "provenance": "reported_observation"}),
        id,
    )
}

pub(crate) fn handle(
    conn: &Connection,
    actor: &Actor,
    operation: &str,
    params: &Value,
    _request_id: &str,
) -> Result<Value> {
    if operation != "repo-query" {
        return Err(invalid("expected repo-query operation"));
    }
    let query: Query =
        serde_json::from_value(params.clone()).map_err(|error| invalid(error.to_string()))?;
    let repository = match &query {
        Query::Snapshot { repository, .. }
        | Query::Read { repository, .. }
        | Query::Search { repository, .. }
        | Query::Symbols { repository, .. }
        | Query::ReviewScope { repository, .. }
        | Query::CheckKey { repository, .. }
        | Query::Project { repository, .. }
        | Query::CheckSummary { repository, .. }
        | Query::ReviewHandoff { repository, .. } => repository,
    };
    validate_repository(repository)?;
    let symbols = matches!(query, Query::Symbols { .. });
    match query {
        Query::Project {
            repository,
            evidence_id,
            format,
            fields,
            cursor,
        } => project(
            conn,
            actor,
            &repository,
            &evidence_id,
            &format,
            fields.as_ref(),
            cursor.as_deref(),
        ),
        Query::CheckSummary { evidence_id, .. } => check_summary(conn, actor, &evidence_id),
        Query::ReviewHandoff {
            repository,
            snapshot_id,
            review_record_id,
        } => review_handoff(conn, actor, &repository, &snapshot_id, &review_record_id),
        Query::Snapshot {
            repository,
            snapshot_id,
            base,
            path,
        } => summary(
            conn,
            actor,
            &repository,
            snapshot_id,
            base.as_deref(),
            path.as_deref(),
        ),
        Query::Read {
            repository,
            snapshot_id,
            path,
            offset,
            length,
        } => {
            let (id, snapshot) =
                selected_snapshot(conn, actor, &repository, snapshot_id, Some(&path))?;
            read_entry(conn, actor, &id, &snapshot, &path, offset, length)
        }
        Query::Search {
            repository,
            snapshot_id,
            path,
            term,
            cursor,
        }
        | Query::Symbols {
            repository,
            snapshot_id,
            path,
            term,
            cursor,
        } => {
            let (id, snapshot) =
                selected_snapshot(conn, actor, &repository, snapshot_id, path.as_deref())?;
            search(
                conn,
                actor,
                Search {
                    snapshot_id: &id,
                    snapshot: &snapshot,
                    path: path.as_deref(),
                    term: &term,
                    cursor: cursor.as_deref(),
                    symbols,
                },
            )
        }
        Query::ReviewScope {
            repository,
            snapshot_id,
            reviewer_id,
            paths,
            dependencies,
            previous,
        } => {
            let current = load(conn, actor, &repository, &snapshot_id)?;
            if current.selection.is_some() {
                return Err(fail(
                    "incomplete",
                    "review scope requires a repository-wide snapshot",
                ));
            }
            let previous_snapshot = previous
                .as_ref()
                .map(|prior| load(conn, actor, &repository, &prior.snapshot_id))
                .transpose()?;
            Ok(review_scope(
                &current,
                previous.as_ref().zip(previous_snapshot),
                reviewer_id,
                paths,
                &dependencies,
            ))
        }
        Query::CheckKey {
            repository,
            snapshot_id,
            command,
            dependencies,
            configuration,
            toolchain,
            external_inputs,
            harness_version,
            previous_key,
        } => {
            let source = load(conn, actor, &repository, &snapshot_id)?;
            let (live, _) = snapshot(
                conn,
                actor,
                &repository,
                source.base.as_deref(),
                source.selection.as_deref(),
            )?;
            let complete = command.first().is_some_and(|name| !name.is_empty())
                && harness_version
                    .as_ref()
                    .is_some_and(|version| !version.is_empty())
                && [&dependencies, &configuration, &toolchain, &external_inputs]
                    .iter()
                    .all(|field| {
                        field.as_ref().is_some_and(|map| {
                            map.iter().all(|(name, fingerprint)| {
                                !name.is_empty() && !fingerprint.is_empty()
                            })
                        })
                    });
            let key = sha256_hex(
                canonical_json(&json!([
                    FORMAT,
                    snapshot_id,
                    command,
                    dependencies,
                    configuration,
                    toolchain,
                    external_inputs,
                    harness_version
                ]))
                .as_bytes(),
            );
            let source_coverage_complete = source.selection.is_none() && !has_submodules(&source);
            let reusable = complete
                && source_coverage_complete
                && live == snapshot_id
                && previous_key.as_deref() == Some(&key);
            Ok(
                json!({"key": key, "reusable": reusable, "input_coverage_complete": complete,
                    "source_coverage_complete": source_coverage_complete, "snapshot_current": live == snapshot_id}),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::handle;
    use crate::agent::{Actor, evidence};
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::db::test_support::initialized_file_conn;
    use crate::error::Result;
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use std::cell::Cell;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use tempfile::TempDir;

    struct Fixture {
        _temp: TempDir,
        repository: PathBuf,
        conn: Connection,
        actor: Actor,
        next_request: Cell<u64>,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let repository = temp.path().canonicalize().unwrap().join("repository");
            fs::create_dir(&repository).unwrap();
            let mut conn = initialized_file_conn(&temp);
            let (fleet_id, director_id) = create_fleet_fixture(&mut conn, "context");
            let fixture = Self {
                _temp: temp,
                repository,
                conn,
                actor: Actor {
                    fleet_id,
                    director_id,
                    member_id: director_id,
                    run_id: None,
                    generation: 1,
                    operator: false,
                },
                next_request: Cell::new(1),
            };
            fixture.git(&["init", "--quiet"]);
            fixture.write("tracked.txt", b"base\n");
            fixture.git(&["add", "tracked.txt"]);
            fixture.git(&["commit", "--quiet", "-m", "Create base fixture"]);
            fixture
        }

        fn git(&self, args: &[&str]) -> String {
            let output = Command::new("git")
                .current_dir(&self.repository)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args([
                    "-c",
                    "user.name=Context Fixture",
                    "-c",
                    "user.email=fixture@example.test",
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

        fn write(&self, path: &str, bytes: &[u8]) {
            fs::write(self.repository.join(path), bytes).unwrap();
        }

        fn query(&self, params: Value) -> Value {
            self.try_query(params.clone())
                .unwrap_or_else(|error| panic!("{params}: {error}"))
        }

        fn try_query(&self, mut params: Value) -> Result<Value> {
            params["repository"] = json!(self.repository);
            let request = self.next_request.get();
            self.next_request.set(request + 1);
            let tx = self.conn.unchecked_transaction().unwrap();
            let result = handle(
                &tx,
                &self.actor,
                "repo-query",
                &params,
                &format!("context-{request}"),
            )?;
            tx.commit().unwrap();
            Ok(result)
        }

        fn snapshot(&self) -> Value {
            self.query(json!({"kind": "snapshot"}))["snapshot_id"].clone()
        }

        fn evidence(&self, result: &Value) -> Vec<u8> {
            let id = result["evidence_id"].as_str().unwrap();
            evidence::read(&self.conn, &self.actor, id).unwrap()
        }

        fn publish(&self, bytes: &[u8]) -> String {
            evidence::publish(&self.conn, &self.actor, "report", "director", bytes).unwrap()
        }
    }

    #[test]
    fn snapshot_identity_covers_head_index_worktree_and_untracked_bytes() {
        let fixture = Fixture::new();
        let base = fixture.git(&["rev-parse", "HEAD"]);
        let mut previous = fixture.snapshot();
        type Mutation = fn(&Fixture);
        let mutations: [(&str, Mutation); 4] = [
            ("worktree edit", |f| f.write("tracked.txt", b"staged\n")),
            ("index edit", |f| {
                f.git(&["add", "tracked.txt"]);
            }),
            ("new head", |f| {
                f.git(&["commit", "--quiet", "-m", "Commit staged fixture"]);
            }),
            ("untracked input", |f| f.write("untracked.txt", b"new\r\n")),
        ];
        for (case, mutate) in mutations {
            mutate(&fixture);
            let result = fixture.query(json!({
                "kind": "snapshot",
                "snapshot_id": previous
            }));
            let current = result["snapshot_id"].as_str().unwrap();
            assert_ne!(result["snapshot_id"], previous, "{case}");
            assert_eq!(result["unchanged"], false, "{case}");
            let repeated = fixture.query(json!({"kind": "snapshot", "snapshot_id": current}));
            assert_eq!(repeated["snapshot_id"], current, "{case}");
            assert_eq!(repeated["unchanged"], true, "{case}");
            previous = result["snapshot_id"].clone();
        }

        let cumulative = fixture.query(json!({"kind": "snapshot", "base": base.trim()}));
        assert_eq!(
            cumulative["changed_paths"],
            json!(["tracked.txt", "untracked.txt"])
        );
    }

    #[test]
    fn snapshot_rejects_an_external_edit_during_capture() {
        let mut fixture = Fixture::new();
        fixture.write("before.txt", b"published before tracked.txt\n");
        let tracked = fixture.repository.join("tracked.txt");
        let (send, receive) = std::sync::mpsc::channel();
        let mut send = Some(send);
        // The first blob insertion occurs between the two reads of tracked.txt.
        fixture
            .conn
            .update_hook(Some(move |_, _: &str, table: &str, _| {
                if table == "agent_context_blobs"
                    && let Some(send) = send.take()
                {
                    let _ = send.send(fs::write(&tracked, b"edited during capture\n"));
                }
            }))
            .unwrap();

        let result = fixture.try_query(json!({"kind": "snapshot"}));
        fixture
            .conn
            .update_hook(None::<fn(rusqlite::hooks::Action, &str, &str, i64)>)
            .unwrap();
        receive.try_recv().unwrap().unwrap();
        let error = result.unwrap_err();
        assert!(error.to_string().contains("stale_revision"), "{error}");
        let snapshots: i64 = fixture
            .conn
            .query_row("SELECT count(*) FROM agent_context_snapshots", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(snapshots, 0);

        let retry = fixture.query(json!({"kind": "read", "path": "tracked.txt"}));
        assert_eq!(fixture.evidence(&retry), b"edited during capture\n");
    }

    #[test]
    fn unsupported_symbol_queries_preserve_exact_historical_source() {
        let fixture = Fixture::new();
        let original = "def β = 1\r\n";
        fixture.write("source.unknown", original.as_bytes());
        let result = fixture.query(json!({
            "kind": "symbols",
            "path": "source.unknown",
            "term": "β"
        }));
        assert!(
            matches!(
                result["coverage"].as_str(),
                Some("unsupported" | "lexical" | "incomplete")
            ),
            "{result}"
        );
        let snapshot = result["snapshot_id"].as_str().unwrap();
        fixture.write("source.unknown", b"now different\n");
        let historical = fixture.query(json!({
            "kind": "read", "path": "source.unknown", "snapshot_id": snapshot
        }));
        let current = fixture.query(json!({"kind": "read", "path": "source.unknown"}));
        assert_eq!(fixture.evidence(&historical), original.as_bytes());
        assert_eq!(fixture.evidence(&current), b"now different\n");
    }

    #[test]
    fn rust_symbol_span_contains_attributes_signature_and_body() {
        let fixture = Fixture::new();
        let prefix = "// 見出し: target\n\n";
        let definition = concat!(
            "#[inline]\n",
            "pub fn target(\n",
            "    value: Option<u32>,\n",
            ") -> u32 {\n",
            "    match value {\n",
            "        Some(value) => value,\n",
            "        None => 0,\n",
            "    }\n",
            "}",
        );
        let original = format!("{prefix}{definition}\n\nfn neighbor() {{}}\n");
        fixture.write("source.rs", original.as_bytes());

        let result = fixture.query(json!({
            "kind": "symbols",
            "path": "source.rs",
            "term": "target"
        }));
        assert_eq!(result["coverage"], "rust-syntax", "{result}");
        let matches = result["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 1, "{result}");
        let hit = &matches[0];
        assert_eq!(hit["path"], "source.rs");
        assert_eq!(hit["line"], 3);
        assert_eq!(hit["offset"], prefix.len());
        assert_eq!(hit["length"], definition.len());
        let bytes = fixture.evidence(hit);
        let offset: usize = hit["offset"].as_u64().unwrap().try_into().unwrap();
        let length: usize = hit["length"].as_u64().unwrap().try_into().unwrap();
        assert_eq!(&bytes[offset..offset + length], definition.as_bytes());
    }

    #[test]
    fn search_pages_preserve_order_and_keep_oversized_original_retrievable() {
        let fixture = Fixture::new();
        let mut original = "needle ".repeat(5_000);
        original.push('\n');
        original.push_str(&"needle\n".repeat(120));
        fixture.write("results.txt", original.as_bytes());
        let mut request = json!({"kind": "search", "path": "results.txt", "term": "needle"});
        let mut lines = Vec::new();
        for _ in 0..121 {
            let page = fixture.query(request.clone());
            let matches = page["matches"].as_array().unwrap();
            assert!(!matches.is_empty(), "{page}");
            assert!(matches.len() <= 100, "{page}");
            assert!(serde_json::to_vec(&page).unwrap().len() <= 32 * 1024);
            lines.extend(matches.iter().map(|entry| entry["line"].as_u64().unwrap()));
            if page["cursor"].is_null() {
                break;
            }
            request["cursor"] = json!(page["cursor"].as_str().unwrap());
        }
        assert!(request["cursor"].is_string());
        assert_eq!(lines, (1..=121).collect::<Vec<_>>());
        let read = fixture.query(json!({"kind": "read", "path": "results.txt"}));
        assert_eq!(fixture.evidence(&read), original.as_bytes());
    }

    #[test]
    fn review_requires_full_coverage_or_expands_the_same_reviewers_prior_scope() {
        let fixture = Fixture::new();
        let paths = json!([
            "caller.rs",
            "finding.rs",
            "implementation.rs",
            "policy.md",
            "test.rs"
        ]);
        for path in paths.as_array().unwrap() {
            fixture.write(path.as_str().unwrap(), b"initial\n");
        }
        let previous_snapshot = fixture.snapshot();
        fixture.write("implementation.rs", b"changed\n");
        let mut request = json!({
            "kind": "review-scope",
            "snapshot_id": fixture.snapshot(),
            "reviewer_id": fixture.actor.member_id,
            "paths": paths,
            "dependencies": {"test.rs": ["caller.rs"]}
        });
        let previous = json!({
            "snapshot_id": previous_snapshot,
            "reviewer_id": fixture.actor.member_id,
            "paths": paths,
            "dependencies": {"caller.rs": ["implementation.rs"]},
            "complete": true,
            "open_finding_paths": ["finding.rs"]
        });
        let mut incomplete = previous.clone();
        incomplete["complete"] = json!(false);
        for (case, prior) in [
            ("first review", None),
            ("incomplete prior review", Some(incomplete)),
        ] {
            if let Some(prior) = prior {
                request["previous"] = prior;
            }
            let result = fixture.query(request.clone());
            assert_eq!(result["mode"], "full", "{case}");
            assert_eq!(result["paths"], paths, "{case}");
        }
        request["previous"] = previous;
        let delta = fixture.query(request);
        assert_eq!(delta["mode"], "delta");
        assert_eq!(
            delta["paths"],
            json!(["caller.rs", "finding.rs", "implementation.rs", "test.rs"])
        );
    }

    #[test]
    fn check_reuse_requires_complete_matching_input_fingerprints() {
        let fixture = Fixture::new();
        let request = json!({
            "kind": "check-key",
            "snapshot_id": fixture.snapshot(),
            "command": ["mise", "//:test", "context"],
            "dependencies": {"Cargo.lock": "locked"},
            "configuration": {"profile": "test"},
            "toolchain": {"rustc": "pinned"},
            "external_inputs": {"fixture": "current"},
            "harness_version": "1"
        });
        let first = fixture.query(request.clone());
        assert_eq!(first["reusable"], false);
        let key = first["key"].as_str().unwrap();
        let mut repeat = request;
        repeat["previous_key"] = json!(key);
        let result = fixture.query(repeat.clone());
        assert_eq!(result["key"], key);
        assert_eq!(result["reusable"], true);

        let mut changed = repeat.clone();
        changed["external_inputs"]["fixture"] = json!("changed");
        let result = fixture.query(changed);
        assert_ne!(result["key"].as_str().unwrap(), key);
        assert_eq!(result["reusable"], false);

        let mut incomplete = repeat.clone();
        incomplete
            .as_object_mut()
            .unwrap()
            .remove("external_inputs");
        assert_eq!(fixture.query(incomplete)["reusable"], false);

        fixture.write("tracked.txt", b"edited outside the captured snapshot\n");
        let stale = fixture.query(repeat);
        assert_eq!(stale["key"], key);
        assert_eq!(stale["snapshot_current"], false);
        assert_eq!(stale["reusable"], false);
    }

    #[test]
    fn check_summary_bounds_diagnostics_and_retains_exact_report_and_output() {
        let fixture = Fixture::new();
        let stderr = b"first failure\r\nsecond failure\n";
        let stderr_id = fixture.publish(stderr);
        let failures: Vec<_> = (0..12)
            .map(|index| {
                json!({
                    "case": format!("case-{index}"),
                    "group": if index < 11 { "assertion" } else { "setup" },
                    "path": "src/lib.rs",
                    "line": index + 1,
                    "context_evidence_id": stderr_id,
                    "baseline_evidence_id": null
                })
            })
            .collect();
        let command = json!(["mise", "//:test", "context"]);
        let report = serde_json::to_vec(&json!({
            "command": command,
            "exit_code": 101,
            "duration_ms": 124,
            "covered_scope": ["src/lib.rs"],
            "missing_coverage": ["integration"],
            "warnings": 2,
            "failed": failures,
            "skipped": {"network": "offline fixture"},
            "stderr_evidence_id": stderr_id,
            "output_truncated": true
        }))
        .unwrap();
        let report_id = fixture.publish(&report);

        let summary = fixture.query(json!({"kind": "check-summary", "evidence_id": report_id}));
        assert_eq!(summary["command"], command);
        assert_eq!(summary["exit_code"], 101);
        assert_eq!(summary["duration_ms"], 124);
        assert_eq!(summary["missing_coverage"], json!(["integration"]));
        assert_eq!(summary["warnings"], 2);
        assert_eq!(summary["skipped"], json!({"network": "offline fixture"}));
        assert_eq!(summary["output_truncated"], true);
        assert!(
            summary
                .as_object()
                .unwrap()
                .contains_key("stdout_evidence_id")
        );
        assert!(summary["stdout_evidence_id"].is_null());
        assert_eq!(summary["failed_count"], 12);
        assert_eq!(
            summary["failure_groups"],
            json!({"assertion": 11, "setup": 1})
        );
        assert_eq!(
            summary["failed"].as_array().unwrap().as_slice(),
            &failures[..10]
        );
        assert_eq!(fixture.evidence(&summary), report);
        assert_eq!(
            fixture.evidence(&json!({"evidence_id": summary["stderr_evidence_id"]})),
            stderr
        );
    }

    #[test]
    fn structured_projection_marks_large_records_and_preserves_original_byte_ranges() {
        let fixture = Fixture::new();
        let lines = [
            "{\"label\":\"β\",\"omit\":1}\r\n".to_owned(),
            format!("{{\"label\":\"{}\"}}\n", "x".repeat(3_000)),
            "{\"label\":\"last\",\"omit\":2}".to_owned(),
        ];
        let original = lines.concat();
        let id = fixture.publish(original.as_bytes());
        let result = fixture.query(json!({
            "kind": "project",
            "format": "json_lines",
            "fields": ["label"],
            "evidence_id": id
        }));
        assert_eq!(result["count"], lines.len());
        let bytes = fixture.evidence(&result);
        assert_eq!(bytes, original.as_bytes());
        let records = result["records"].as_array().unwrap();
        assert_eq!(records.len(), lines.len());
        let mut expected_offset = 0;
        for (index, (record, line)) in records.iter().zip(&lines).enumerate() {
            let offset = record["offset"].as_u64().unwrap() as usize;
            let length = record["length"].as_u64().unwrap() as usize;
            assert_eq!(record["line"], index + 1);
            assert_eq!(offset, expected_offset);
            assert_eq!(&bytes[offset..offset + length], line.as_bytes());
            expected_offset += line.len();
        }
        assert_eq!(records[0]["selected"], json!({"label": "β"}));
        assert_eq!(records[1]["oversized"], true);
        assert!(records[1].get("selected").is_none());
        assert_eq!(records[2]["selected"], json!({"label": "last"}));
    }

    #[test]
    fn review_handoff_retains_report_evidence_and_rejects_a_different_snapshot() {
        let fixture = Fixture::new();
        let snapshot = fixture.query(json!({"kind": "snapshot"}));
        let requirements_id = fixture.publish(b"Review tracked file");
        let markers_id = fixture.publish(b"[]");
        let check_id = fixture.publish(b"{\"command\":[\"mise\",\"//:test\"],\"exit_code\":0}");
        let record = serde_json::to_vec(&json!({
            "task_id": 3,
            "task_revision": 2,
            "snapshot_id": snapshot["snapshot_id"],
            "reviewer_id": fixture.actor.member_id,
            "paths": ["tracked.txt"],
            "requirements_evidence_id": requirements_id,
            "markers_evidence_id": markers_id,
            "check_evidence_ids": [check_id],
            "dependencies": {}
        }))
        .unwrap();
        let record_id = fixture.publish(&record);
        let mut request = json!({
            "kind": "review-handoff",
            "snapshot_id": snapshot["snapshot_id"],
            "review_record_id": record_id
        });

        let handoff = fixture.query(request.clone());
        assert_eq!(handoff["task_id"], 3);
        assert_eq!(handoff["task_revision"], 2);
        assert_eq!(handoff["snapshot_id"], snapshot["snapshot_id"]);
        assert_eq!(handoff["snapshot_evidence_id"], snapshot["evidence_id"]);
        assert_eq!(handoff["scope"]["mode"], "full");
        assert_eq!(handoff["scope"]["paths"], json!(["tracked.txt"]));
        assert_eq!(handoff["requirements_evidence_id"], requirements_id);
        assert_eq!(handoff["markers_evidence_id"], markers_id);
        assert_eq!(handoff["check_evidence_ids"], json!([check_id]));
        assert_eq!(fixture.evidence(&handoff), record);

        fixture.write("tracked.txt", b"external edit\n");
        request["snapshot_id"] = fixture.snapshot();
        assert_ne!(request["snapshot_id"], handoff["snapshot_id"]);
        let error = fixture.try_query(request).unwrap_err();
        assert!(error.to_string().contains("conflict"), "{error}");
    }
}
