use super::{Actor, fail};
use crate::broker::runtime::database_identity;
use crate::error::{CafleetError, Result};
use crate::runtime::{ProcessIdentity, RuntimeNamespace, ensure_same_database, io_error};
use nix::errno::Errno;
use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::socket::{self, AddressFamily, SockFlag, SockType, UnixAddr, getsockopt, sockopt};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub(crate) const SCHEMA: &str = "
CREATE TABLE agent_launch_operators (
    session_id TEXT PRIMARY KEY REFERENCES director_sessions(session_id) ON DELETE CASCADE,
    pid INTEGER NOT NULL CHECK(pid > 1),
    started_at TEXT NOT NULL CHECK(length(started_at) > 0)
);
CREATE TABLE agent_fleet_operators (
    fleet_id INTEGER PRIMARY KEY REFERENCES fleets(fleet_id),
    pid INTEGER NOT NULL CHECK(pid > 1),
    started_at TEXT NOT NULL CHECK(length(started_at) > 0)
);";

pub(crate) fn launch_operator() -> Result<Option<ProcessIdentity>> {
    let process = ProcessIdentity::current()?;
    let Some(pid) = process.parent_pid()?.filter(|pid| *pid > 1) else {
        return Ok(None);
    };
    let parent = nix::unistd::Pid::from_raw(i32::try_from(pid).map_err(io_error)?);
    if nix::unistd::getsid(Some(parent)).map_err(io_error)?
        != nix::unistd::getsid(None).map_err(io_error)?
    {
        return Ok(None);
    }
    ProcessIdentity::read(pid)
}

pub(crate) fn register_launch_operator(
    conn: &Connection,
    session_id: &str,
    operator: &ProcessIdentity,
) -> Result<()> {
    conn.execute(
        "INSERT INTO agent_launch_operators(session_id,pid,started_at) VALUES(?1,?2,?3)",
        params![session_id, operator.pid, operator.start_identity],
    )?;
    Ok(())
}

pub(crate) fn bind_operator(conn: &Connection, session_id: &str, fleet_id: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO agent_fleet_operators(fleet_id,pid,started_at)
         SELECT ?2,pid,started_at FROM agent_launch_operators WHERE session_id=?1",
        params![session_id, fleet_id],
    )?;
    Ok(())
}

fn peer_pid(stream: &UnixStream) -> Result<i64> {
    #[cfg(target_os = "macos")]
    let (uid, pid) = (
        getsockopt(stream, sockopt::LocalPeerCred)
            .map_err(io_error)?
            .uid(),
        getsockopt(stream, sockopt::LocalPeerPid).map_err(io_error)?,
    );
    #[cfg(target_os = "linux")]
    let (uid, pid) = {
        let credentials = getsockopt(stream, sockopt::PeerCredentials).map_err(io_error)?;
        (credentials.uid(), credentials.pid())
    };
    if uid != nix::unistd::geteuid().as_raw() || pid <= 0 {
        return Err(fail(
            "forbidden",
            "peer credentials do not identify a local account process",
        ));
    }
    Ok(i64::from(pid))
}

fn process_at(row: &Row<'_>, column: usize) -> rusqlite::Result<ProcessIdentity> {
    Ok(ProcessIdentity {
        pid: row.get(column)?,
        start_identity: row.get(column + 1)?,
    })
}

struct Owner {
    actor: Actor,
    process: ProcessIdentity,
    database: String,
}

fn owner_for_process(conn: &Connection, pid: i64) -> Result<Option<(Owner, ProcessIdentity)>> {
    let mut statement = conn.prepare_cached(
        "SELECT r.fleet_id,r.member_id,r.director_member_id,r.run_id,r.owner_pid,r.owner_start_identity,
                r.database_identity_json,r.child_pid,r.child_start_identity
         FROM member_runs r JOIN fleets f USING(fleet_id) JOIN members m USING(member_id)
         WHERE r.child_pid=?1 AND r.status IN ('running','degraded') AND r.owner_kind='runner'
           AND r.owner_pid=r.runner_pid AND r.owner_start_identity=r.runner_start_identity
           AND f.deleted_at IS NULL AND f.director_member_id=r.director_member_id
           AND m.fleet_id=r.fleet_id AND m.status='active'
         UNION ALL
         SELECT s.fleet_id,f.director_member_id,f.director_member_id,NULL,s.runner_pid,s.runner_started_at,
                s.database_identity,s.native_pid,s.native_started_at
         FROM director_sessions s JOIN fleets f USING(fleet_id)
         JOIN members m ON m.member_id=f.director_member_id AND m.fleet_id=f.fleet_id
         WHERE s.native_pid=?1 AND f.deleted_at IS NULL AND m.status='active'",
    )?;
    let mut rows = statement.query([pid])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let fleet_id = row.get(0)?;
    let native = process_at(row, 7)?;
    let owner = Owner {
        actor: Actor {
            fleet_id,
            member_id: row.get(1)?,
            director_id: row.get(2)?,
            run_id: row.get(3)?,
            generation: super::handover::generation(conn, fleet_id)?,
            operator: false,
        },
        process: process_at(row, 4)?,
        database: row.get(6)?,
    };
    if rows.next()?.is_some() {
        return Err(fail("forbidden", "ambiguous registered native process"));
    }
    Ok(Some((owner, native)))
}

impl Owner {
    fn validate(&self, conn: &Connection) -> Result<()> {
        let database = serde_json::from_str(&self.database).map_err(io_error)?;
        ensure_same_database(conn, &database)?;
        if !self.process.is_alive()? {
            return Err(fail("forbidden", "registered owner is no longer live"));
        }
        Ok(())
    }
}

fn resolve_peer(conn: &Connection, peer: ProcessIdentity) -> Result<Owner> {
    let mut current = peer.clone();
    for _ in 0..64 {
        if let Some((owner, registered)) = owner_for_process(conn, current.pid)? {
            if current != registered || !registered.is_alive()? || !peer.is_alive()? {
                return Err(fail(
                    "forbidden",
                    "registered native process identity changed",
                ));
            }
            owner.validate(conn)?;
            if registered != owner.process && registered.parent_pid()? != Some(owner.process.pid) {
                return Err(fail(
                    "forbidden",
                    "native process is outside the registered owner",
                ));
            }
            return Ok(owner);
        }
        let Some(parent) = current.parent_pid()?.filter(|pid| *pid > 1) else {
            break;
        };
        let Some(parent) = ProcessIdentity::read(parent)? else {
            break;
        };
        current = parent;
    }
    Err(fail(
        "forbidden",
        "peer is outside the selected database's registered native sessions",
    ))
}

fn socket_peer(stream: &UnixStream) -> Result<ProcessIdentity> {
    ProcessIdentity::read(peer_pid(stream)?)?.ok_or_else(|| fail("forbidden", "socket peer exited"))
}

pub(crate) fn authenticate_peer(conn: &Connection, stream: &UnixStream) -> Result<Actor> {
    Ok(resolve_peer(conn, socket_peer(stream)?)?.actor)
}

pub(crate) fn authenticate(conn: &Connection) -> Result<Actor> {
    Ok(resolve_peer(conn, ProcessIdentity::current()?)?.actor)
}

fn resolve_operator(
    conn: &Connection,
    peer: &ProcessIdentity,
    fleet_id: i64,
    generation: i64,
    allow_handover_replay: bool,
) -> Result<Owner> {
    let (owner, operator, native) = conn
        .query_row(
            "SELECT f.director_member_id,s.runner_pid,s.runner_started_at,s.database_identity,
                o.pid,o.started_at,s.native_pid,s.native_started_at
         FROM agent_fleet_operators o JOIN director_sessions s USING(fleet_id)
         JOIN fleets f USING(fleet_id) JOIN members m ON m.member_id=f.director_member_id
         WHERE f.fleet_id=?1 AND f.deleted_at IS NULL AND m.fleet_id=?1 AND m.status='active'",
            [fleet_id],
            |row| {
                let director_id = row.get(0)?;
                Ok((
                    Owner {
                        actor: Actor {
                            fleet_id,
                            member_id: director_id,
                            director_id,
                            run_id: None,
                            generation,
                            operator: true,
                        },
                        process: process_at(row, 1)?,
                        database: row.get(3)?,
                    },
                    process_at(row, 4)?,
                    process_at(row, 6)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| fail("forbidden", "fleet has no live operator binding"))?;
    if peer.parent_pid()? != Some(operator.pid) || !operator.is_alive()? || *peer == native {
        return Err(fail(
            "forbidden",
            "invoke operator control directly from the original launch shell",
        ));
    }
    if owner_for_process(conn, peer.pid)?.is_some()
        || !native.is_alive()?
        || native.parent_pid()? != Some(owner.process.pid)
    {
        return Err(fail(
            "forbidden",
            "operator control requires a live, separate Director session",
        ));
    }
    owner.validate(conn)?;
    let current_generation = super::handover::generation(conn, fleet_id)?;
    let handover_replay = allow_handover_replay && (1..current_generation).contains(&generation);
    if generation != current_generation && !handover_replay {
        return Err(fail(
            "conflict",
            "operator control uses a stale owner generation",
        ));
    }
    Ok(owner)
}

pub(crate) fn authenticate_operator(
    conn: &Connection,
    fleet_id: i64,
    generation: i64,
) -> Result<Actor> {
    Ok(resolve_operator(
        conn,
        &ProcessIdentity::current()?,
        fleet_id,
        generation,
        false,
    )?
    .actor)
}

const SERVER_BUDGET: Duration = Duration::from_secs(3);
const CLIENT_BUDGET: Duration = Duration::from_secs(5);
const FRAME_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    operation: String,
    request: Value,
    short: bool,
    expected_generation: i64,
    operator: Option<(i64, i64)>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Response {
    Ok(Value),
    Error(String),
}

fn remaining(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or(CafleetError::DeadlineExceeded)
}

fn wait_for_socket(stream: &UnixStream, interest: PollFlags, deadline: Instant) -> Result<()> {
    let mut descriptors = [PollFd::new(stream.as_fd(), interest)];
    loop {
        let millis = remaining(deadline)?.as_nanos().div_ceil(1_000_000);
        let timeout = PollTimeout::try_from(millis).expect("RPC budget fits poll timeout");
        match poll(&mut descriptors, timeout) {
            Ok(0) | Err(Errno::EINTR) => continue,
            Ok(_) => return Ok(()),
            Err(cause) => return Err(io_error(cause)),
        }
    }
}

fn read_exact(stream: &mut UnixStream, mut bytes: &mut [u8], deadline: Instant) -> Result<()> {
    while !bytes.is_empty() {
        remaining(deadline)?;
        match stream.read(bytes) {
            Ok(0) => return Err(io_error(io::ErrorKind::UnexpectedEof)),
            Ok(count) => bytes = &mut bytes[count..],
            Err(cause) if cause.kind() == io::ErrorKind::Interrupted => continue,
            Err(cause) if cause.kind() == io::ErrorKind::WouldBlock => {
                wait_for_socket(stream, PollFlags::POLLIN, deadline)?;
            }
            Err(cause) => return Err(io_error(cause)),
        }
    }
    Ok(())
}

fn read_frame<T: serde::de::DeserializeOwned>(
    stream: &mut UnixStream,
    deadline: Instant,
) -> Result<T> {
    stream.set_nonblocking(true).map_err(io_error)?;
    let mut size = [0; 4];
    read_exact(stream, &mut size, deadline)?;
    let size = u32::from_be_bytes(size) as usize;
    if size == 0 || size > FRAME_LIMIT {
        return Err(fail("invalid_request", "invalid private RPC frame length"));
    }
    let mut bytes = vec![0; size];
    read_exact(stream, &mut bytes, deadline)?;
    serde_json::from_slice(&bytes).map_err(|cause| fail("invalid_request", cause))
}

fn write_frame<T: Serialize>(stream: &mut UnixStream, frame: &T, deadline: Instant) -> Result<()> {
    let payload = serde_json::to_vec(frame).map_err(io_error)?;
    if payload.len() > FRAME_LIMIT {
        return Err(fail(
            "invalid_request",
            "private RPC frame exceeds size limit",
        ));
    }
    let size = u32::try_from(payload.len()).expect("RPC frame limit fits u32");
    stream.set_nonblocking(true).map_err(io_error)?;
    for mut bytes in [&size.to_be_bytes()[..], &payload] {
        while !bytes.is_empty() {
            remaining(deadline)?;
            match stream.write(bytes) {
                Ok(0) => return Err(io_error(io::ErrorKind::WriteZero)),
                Ok(count) => bytes = &bytes[count..],
                Err(cause) if cause.kind() == io::ErrorKind::Interrupted => continue,
                Err(cause) if cause.kind() == io::ErrorKind::WouldBlock => {
                    wait_for_socket(stream, PollFlags::POLLOUT, deadline)?;
                }
                Err(cause) => return Err(io_error(cause)),
            }
        }
    }
    Ok(())
}

fn socket_path(namespace: &RuntimeNamespace, owner: &ProcessIdentity) -> PathBuf {
    let hash = crate::digest::sha256_hex(owner.start_identity.as_bytes());
    namespace
        .namespace_dir
        .join(format!("a{:x}-{}", owner.pid, &hash[..8]))
}

fn connect(path: &Path) -> Result<UnixStream> {
    let address = UnixAddr::new(path).map_err(io_error)?;
    let fd = socket::socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::empty(),
        None,
    )
    .map_err(io_error)?;
    fcntl(&fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).map_err(io_error)?;
    fcntl(&fd, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).map_err(io_error)?;
    match socket::connect(fd.as_raw_fd(), &address) {
        Ok(()) => {}
        Err(Errno::EAGAIN | Errno::EINPROGRESS) => {
            return Err(fail("busy", "private owner endpoint is busy"));
        }
        Err(cause) => {
            return Err(fail(
                "unsupported",
                format!("private owner endpoint unavailable: {cause}"),
            ));
        }
    }
    Ok(UnixStream::from(fd))
}

fn request_owner(
    conn: &Connection,
    peer: &ProcessIdentity,
    operator: Option<(i64, i64)>,
    operation: &str,
) -> Result<Owner> {
    match operator {
        Some((fleet_id, generation)) => {
            resolve_operator(conn, peer, fleet_id, generation, operation == "handover")
        }
        None => resolve_peer(conn, peer.clone()),
    }
}

pub(crate) fn request(
    conn: &Connection,
    operation: &str,
    request: &Value,
    short: bool,
    operator: Option<(i64, i64)>,
) -> Result<(Actor, Value)> {
    let identity = database_identity(conn)?;
    let namespace = RuntimeNamespace::for_database(&identity)?;
    let owner = request_owner(conn, &ProcessIdentity::current()?, operator, operation)?;
    namespace.validate(&identity)?;
    let path = socket_path(&namespace, &owner.process);
    let metadata = std::fs::symlink_metadata(&path).map_err(|cause| {
        fail(
            "unsupported",
            format!("private owner endpoint unavailable: {cause}"),
        )
    })?;
    if !metadata.file_type().is_socket()
        || metadata.uid() != nix::unistd::geteuid().as_raw()
        || metadata.mode() & 0o777 != 0o600
    {
        return Err(fail("forbidden", "unsafe private owner endpoint metadata"));
    }
    let mut stream = connect(&path)?;
    if socket_peer(&stream)? != owner.process {
        return Err(fail(
            "forbidden",
            "private endpoint does not belong to the registered owner",
        ));
    }
    let deadline = Instant::now()
        + if operation == super::lookup::OPERATION {
            Duration::from_millis(1700)
        } else {
            CLIENT_BUDGET
        };
    write_frame(
        &mut stream,
        &Request {
            operation: operation.to_owned(),
            request: request.clone(),
            short,
            expected_generation: owner.actor.generation,
            operator,
        },
        deadline,
    )
    .map_err(|cause| {
        fail(
            "uncertain",
            format!("private request could not be sent completely: {cause}"),
        )
    })?;
    match read_frame(&mut stream, deadline).map_err(|cause| {
        fail(
            "uncertain",
            format!("private request reply unavailable: {cause}"),
        )
    })? {
        Response::Ok(data) => Ok((owner.actor, data)),
        Response::Error(error) => Err(CafleetError::App(error)),
    }
}

fn dispatch(
    conn: &mut Connection,
    lookup: Option<&super::lookup::Channel>,
    owner: &ProcessIdentity,
    stream: &mut UnixStream,
    deadline: Instant,
) -> Result<Value> {
    let peer = socket_peer(stream)?;
    let Request {
        operation,
        mut request,
        short,
        expected_generation,
        operator,
    } = read_frame(stream, deadline)?;
    if operator.is_some() && !matches!(operation.as_str(), "handover" | "evidence-export") {
        return Err(fail(
            "invalid_request",
            "operation does not use the separate operator invocation",
        ));
    }
    let authorize = |conn: &Connection| {
        let authority = request_owner(conn, &peer, operator, &operation)?;
        if authority.process != *owner {
            return Err(fail(
                "forbidden",
                "request reached a different runtime owner",
            ));
        }
        if authority.actor.generation != expected_generation {
            return Err(fail("conflict", "owner generation changed before dispatch"));
        }
        Ok(authority.actor)
    };
    crate::db::with_database_deadline(conn, deadline, |conn| {
        if operation == super::lookup::OPERATION {
            return match lookup {
                Some(lookup) => lookup.attach(conn, &request, authorize),
                None => Ok(serde_json::json!({})),
            };
        }
        if short {
            if matches!(operation.as_str(), "handover" | "evidence-export") {
                return Err(fail(
                    "invalid_request",
                    "operator requests require a complete file",
                ));
            }
            super::route(&operation)?;
            let actor = authenticate_peer(conn, stream)?;
            let fields = request
                .as_object_mut()
                .ok_or_else(|| fail("invalid_request", "short request must be an object"))?;
            fields
                .entry("fleet_id")
                .or_insert(Value::from(actor.fleet_id));
        }
        super::execute_authenticated(conn, &operation, &request, authorize)
    })
}

pub(crate) struct Endpoint {
    path: PathBuf,
    stopping: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Endpoint {
    pub(crate) fn start(
        database_url: &str,
        database: &Value,
        lookup: Option<super::lookup::Channel>,
    ) -> Result<Self> {
        let owner = ProcessIdentity::current()?;
        let mut conn = crate::db::connect(database_url)?;
        ensure_same_database(&conn, database)?;
        crate::agent::evidence::recover(&conn)?;
        if let Err(cause) = crate::agent::workflow::recover_pending(&conn) {
            eprintln!("Pending workflow publication needs attention: {cause}");
        }
        let namespace = RuntimeNamespace::for_database(database)?;
        namespace.initialize(database)?;
        let path = socket_path(&namespace, &owner);
        let listener = UnixListener::bind(&path).map_err(io_error)?;
        let mut endpoint = Self {
            path,
            stopping: Arc::default(),
            worker: None,
        };
        std::fs::set_permissions(&endpoint.path, std::fs::Permissions::from_mode(0o600))
            .map_err(io_error)?;
        listener.set_nonblocking(true).map_err(io_error)?;
        let stopping = Arc::clone(&endpoint.stopping);
        endpoint.worker = Some(
            thread::Builder::new()
                .name("cafleet-agent-rpc".into())
                .spawn(move || {
                    while !stopping.load(Ordering::Acquire) {
                        match listener.accept() {
                            Ok((mut stream, _)) => {
                                let deadline = Instant::now() + SERVER_BUDGET;
                                let reply = match dispatch(
                                    &mut conn,
                                    lookup.as_ref(),
                                    &owner,
                                    &mut stream,
                                    deadline,
                                ) {
                                    Ok(data) => Response::Ok(data),
                                    Err(CafleetError::DatabaseBusy(_)) => Response::Error(
                                        "busy: retry the original request ID".into(),
                                    ),
                                    Err(CafleetError::DeadlineExceeded) => Response::Error(
                                        "uncertain: private request exceeded its deadline".into(),
                                    ),
                                    Err(cause) => Response::Error(cause.to_string()),
                                };
                                let _ = write_frame(
                                    &mut stream,
                                    &reply,
                                    Instant::now() + Duration::from_millis(500),
                                );
                            }
                            Err(cause) if cause.kind() == io::ErrorKind::WouldBlock => {
                                thread::park_timeout(Duration::from_millis(20))
                            }
                            Err(cause) if cause.kind() == io::ErrorKind::Interrupted => continue,
                            Err(cause) => {
                                eprintln!("Private agent endpoint stopped: {cause}");
                                break;
                            }
                        }
                    }
                })
                .map_err(io_error)?,
        );
        Ok(endpoint)
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            if worker.join().is_err() {
                eprintln!("Private agent endpoint worker panicked");
            }
        }
        if let Err(cause) = std::fs::remove_file(&self.path) {
            eprintln!("Private agent endpoint cleanup failed: {cause}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::ProcessIdentity;
    use crate::runtime::test_support::Fixture;
    use std::os::unix::net::UnixStream;

    #[test]
    fn reads_complete_reply_after_peer_closes() {
        let (mut peer, mut client) = UnixStream::pair().unwrap();
        let expected = serde_json::json!({"capability": "enabled"});
        let deadline = Instant::now() + CLIENT_BUDGET;
        write_frame(&mut peer, &Response::Ok(expected.clone()), deadline).unwrap();
        drop(peer);

        match read_frame(&mut client, deadline).unwrap() {
            Response::Ok(actual) => assert_eq!(actual, expected),
            Response::Error(error) => panic!("expected a successful RPC reply, got {error}"),
        }
    }

    #[test]
    fn authenticates_only_the_current_registered_peer_in_the_selected_database() {
        let mut fixture = Fixture::new();
        let (_artifacts, _lock, _owner) = fixture.running_owner();
        let child = ProcessIdentity::current().unwrap();
        let run = &fixture.run;
        assert_eq!(
            fixture
                .conn
                .execute(
                    "UPDATE member_runs SET child_pid=?1, child_start_identity=?2 WHERE run_id=?3",
                    rusqlite::params![child.pid, child.start_identity, run.run_id],
                )
                .unwrap(),
            1
        );
        let (peer, _client) = UnixStream::pair().unwrap();

        let actor = authenticate_peer(&fixture.conn, &peer).unwrap();
        assert_eq!(actor.run_id, Some(run.run_id));
        assert_eq!(actor.member_id, run.member_id);
        assert_eq!(actor.fleet_id, run.fleet_id);
        assert_eq!(actor.director_id, run.director_member_id);
        assert!(!actor.is_director());
        assert!(!actor.operator);

        let other = Fixture::new();
        assert_eq!(other.run.run_id, run.run_id);
        assert!(
            authenticate_peer(&other.conn, &peer).is_err(),
            "matching numeric IDs in a separate database must grant no authority"
        );

        for (case, child_start, owner_start) in [
            ("stale child", "previous-child", &*run.owner_start_identity),
            ("stale owner", &*child.start_identity, "previous-owner"),
        ] {
            assert_eq!(
                fixture
                    .conn
                    .execute(
                        "UPDATE member_runs SET child_start_identity=?1, owner_start_identity=?2 WHERE run_id=?3",
                        rusqlite::params![child_start, owner_start, run.run_id],
                    )
                    .unwrap(),
                1,
                "{case}"
            );
            assert!(authenticate_peer(&fixture.conn, &peer).is_err(), "{case}");
        }
    }
}
