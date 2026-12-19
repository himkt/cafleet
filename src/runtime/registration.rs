use super::director_session;
use super::process::{ProcessIdentity, ProcessTable};
use crate::broker::{CreatedFleet, runtime};
use crate::coding_agent::CodingAgent;
use crate::config::Settings;
use crate::db::{
    database_file_moved, database_path, invocation_connection, with_database_deadline,
};
use crate::error::{CafleetError, Result};
use crate::time::{Clock, Deadline, SystemClock};
use nix::errno::Errno;
use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::socket::{
    AddressFamily, SockFlag, SockType, UnixAddr, connect, getsockopt, socket, sockopt,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs::{self, DirBuilder, Metadata, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

const VERSION: u64 = 1;
const MAX_BODY: usize = 65_536;
const MAX_BUDGET: Duration = Duration::from_secs(5);

fn error(message: impl std::fmt::Display) -> CafleetError {
    CafleetError::App(format!("Director registration: {message}"))
}

#[derive(Debug)]
pub(crate) struct Request {
    pub(crate) name: String,
    pub(crate) coding_agent: CodingAgent,
    pub(crate) database_identity: Value,
    pub(crate) deadline_monotonic_ns: u64,
}

impl Request {
    pub(crate) fn deadline(&self) -> Result<Deadline> {
        let sample = SystemClock.monotonic_sample()?;
        let remaining = self
            .deadline_monotonic_ns
            .checked_sub(sample.monotonic_ns)
            .ok_or(CafleetError::DeadlineExceeded)?;
        let remaining = Duration::from_nanos(remaining);
        if remaining > MAX_BUDGET {
            return Err(error("request deadline exceeds the five-second budget"));
        }
        // Use the early edge of the clock bracket so conversion never extends the budget.
        let deadline = Deadline::until(sample.before + remaining);
        deadline.remaining()?;
        Ok(deadline)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireRequest {
    version: u64,
    name: String,
    coding_agent: CodingAgent,
    database_identity: WireDatabaseIdentity,
    deadline_monotonic_ns: u64,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct WireDatabaseIdentity {
    canonical_path: String,
    device: u64,
    inode: u64,
    instance_id: String,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "lowercase", deny_unknown_fields)]
enum Reply {
    Created {
        version: u64,
        fleet_id: i64,
        created_at: String,
        director: Value,
    },
    Refused {
        version: u64,
        error: String,
        diagnostics: Vec<String>,
    },
}

pub(crate) struct Created {
    pub(crate) fleet_id: i64,
    pub(crate) created_at: String,
    pub(crate) director: Value,
    pub(crate) director_member_id: i64,
}

fn registration_dir(uid: u32) -> PathBuf {
    PathBuf::from(format!("/tmp/cafleet-director-{uid}"))
}

fn socket_path(directory: &Path, pid: i64) -> PathBuf {
    directory.join(format!("{pid}.sock"))
}

fn check_directory(directory: &Path, uid: u32) -> Result<()> {
    let metadata = super::artifacts::private_metadata(directory, uid, 0o700, true)
        .map_err(|cause| error(format_args!("cannot use {} ({cause})", directory.display())))?;
    if metadata.mode() & 0o7000 != 0 {
        return Err(error(format_args!(
            "{} must have mode 0700",
            directory.display()
        )));
    }
    Ok(())
}

fn check_socket(metadata: &Metadata, path: &Path, uid: u32) -> Result<()> {
    if !metadata.file_type().is_socket() || metadata.uid() != uid {
        return Err(error(format_args!(
            "{} must be a Unix socket owned by the effective user",
            path.display()
        )));
    }
    Ok(())
}

fn same_socket(first: &Metadata, second: &Metadata) -> bool {
    second.file_type().is_socket()
        && first.uid() == second.uid()
        && first.dev() == second.dev()
        && first.ino() == second.ino()
}

fn connect_socket(path: &Path) -> std::result::Result<(UnixStream, bool), Errno> {
    let fd = socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::empty(),
        None,
    )?;
    fcntl(&fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
    fcntl(&fd, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
    let connected = match connect(fd.as_raw_fd(), &UnixAddr::new(path)?) {
        Ok(()) => true,
        Err(Errno::EINPROGRESS) => false,
        Err(cause) => return Err(cause),
    };
    Ok((UnixStream::from(fd), connected))
}

#[derive(Debug)]
pub(crate) struct Endpoint {
    listener: UnixListener,
    path: PathBuf,
    identity: Metadata,
}

impl Endpoint {
    pub(crate) fn bind() -> Result<Self> {
        let uid = nix::unistd::geteuid().as_raw();
        let directory = registration_dir(uid);
        match DirBuilder::new().mode(0o700).create(&directory) {
            Ok(()) => {}
            Err(cause) if cause.kind() == ErrorKind::AlreadyExists => {}
            Err(cause) => return Err(error(cause)),
        }
        check_directory(&directory, uid)?;
        let path = socket_path(&directory, i64::from(std::process::id()));
        match fs::symlink_metadata(&path) {
            Ok(stale) => {
                check_socket(&stale, &path, uid)?;
                if !matches!(connect_socket(&path), Err(Errno::ECONNREFUSED)) {
                    return Err(error(format_args!(
                        "cannot establish that {} is stale",
                        path.display()
                    )));
                }
                let current = fs::symlink_metadata(&path).map_err(error)?;
                if !same_socket(&stale, &current) {
                    return Err(error("socket changed during stale-entry validation"));
                }
                fs::remove_file(&path).map_err(error)?;
            }
            Err(cause) if cause.kind() == ErrorKind::NotFound => {}
            Err(cause) => return Err(error(cause)),
        }

        let listener = UnixListener::bind(&path).map_err(error)?;
        let identity = fs::symlink_metadata(&path).map_err(error)?;
        check_socket(&identity, &path, uid)?;
        let endpoint = Self {
            listener,
            path,
            identity,
        };
        fs::set_permissions(&endpoint.path, Permissions::from_mode(0o600)).map_err(error)?;
        endpoint.listener.set_nonblocking(true).map_err(error)?;
        Ok(endpoint)
    }

    pub(crate) fn accept(&self) -> Result<Option<UnixStream>> {
        match self.listener.accept() {
            Ok((stream, _)) => Ok(Some(stream)),
            Err(cause)
                if matches!(cause.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
            {
                Ok(None)
            }
            Err(cause) => Err(error(cause)),
        }
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let result = fs::symlink_metadata(&self.path).and_then(|current| {
            if same_socket(&self.identity, &current) {
                fs::remove_file(&self.path)
            } else {
                Ok(())
            }
        });
        if let Err(cause) = result
            && cause.kind() != ErrorKind::NotFound
        {
            eprintln!(
                "{}",
                error(format_args!(
                    "cannot remove {}: {cause}",
                    self.path.display()
                ))
            );
        }
    }
}

#[cfg(target_os = "linux")]
fn credentials(stream: &UnixStream) -> Result<(i64, u32)> {
    let peer = getsockopt(stream, sockopt::PeerCredentials).map_err(error)?;
    Ok((i64::from(peer.pid()), peer.uid()))
}

#[cfg(target_os = "macos")]
fn credentials(stream: &UnixStream) -> Result<(i64, u32)> {
    let peer = getsockopt(stream, sockopt::LocalPeerCred).map_err(error)?;
    let pid = getsockopt(stream, sockopt::LocalPeerPid).map_err(error)?;
    Ok((i64::from(pid), peer.uid()))
}

fn peer_pid(stream: &UnixStream) -> Result<i64> {
    let (pid, uid) = credentials(stream)?;
    if uid != nix::unistd::geteuid().as_raw() || pid <= 0 {
        return Err(error(
            "socket peer requires a live PID and the same effective UID",
        ));
    }
    Ok(pid)
}

fn wait_ready(stream: &UnixStream, flags: PollFlags, deadline: Deadline) -> Result<()> {
    let mut fds = [PollFd::new(stream.as_fd(), flags)];
    loop {
        let left = deadline.remaining()?;
        let milliseconds = left.as_nanos().div_ceil(1_000_000);
        let timeout = PollTimeout::try_from(milliseconds).unwrap_or(PollTimeout::MAX);
        match poll(&mut fds, timeout) {
            Ok(0) | Err(Errno::EINTR) => {}
            Ok(_) => return Ok(()),
            Err(cause) => return Err(error(cause)),
        }
    }
}

fn transfer(
    stream: &UnixStream,
    length: usize,
    direction: PollFlags,
    deadline: Deadline,
    mut op: impl FnMut(usize) -> io::Result<usize>,
) -> Result<()> {
    let mut offset = 0;
    while offset < length {
        deadline.remaining()?;
        match op(offset) {
            Ok(0) => return Err(error("socket closed before completing the frame")),
            Ok(count) => offset += count,
            Err(cause) if cause.kind() == ErrorKind::Interrupted => {}
            Err(cause) if cause.kind() == ErrorKind::WouldBlock => {
                wait_ready(stream, direction, deadline)?;
            }
            Err(cause) => return Err(error(cause)),
        }
    }
    Ok(())
}

fn read_frame(mut stream: &UnixStream, deadline: Deadline) -> Result<Vec<u8>> {
    let mut prefix = [0; 4];
    transfer(
        stream,
        prefix.len(),
        PollFlags::POLLIN,
        deadline,
        |offset| stream.read(&mut prefix[offset..]),
    )?;
    let length = u32::from_be_bytes(prefix) as usize;
    if !(1..=MAX_BODY).contains(&length) {
        return Err(error("frame payload must contain 1 through 65536 bytes"));
    }
    let mut body = vec![0; length];
    transfer(stream, length, PollFlags::POLLIN, deadline, |offset| {
        stream.read(&mut body[offset..])
    })?;
    deadline.remaining()?;
    Ok(body)
}

pub(crate) fn send(stream: &mut UnixStream, bytes: &[u8], deadline: Deadline) -> Result<()> {
    deadline.remaining()?;
    stream.set_nonblocking(true).map_err(error)?;
    let mut writer = &*stream;
    transfer(
        stream,
        bytes.len(),
        PollFlags::POLLOUT,
        deadline,
        |offset| writer.write(&bytes[offset..]),
    )
}

fn check_version(version: u64) -> Result<()> {
    if version == VERSION {
        Ok(())
    } else {
        Err(error(format_args!(
            "unsupported protocol version {version}"
        )))
    }
}

#[cfg(test)]
pub(crate) fn receive(stream: &mut UnixStream) -> Result<(Request, ProcessIdentity)> {
    receive_until(stream, Deadline::new())
}

pub(crate) fn receive_until(
    stream: &mut UnixStream,
    initial: Deadline,
) -> Result<(Request, ProcessIdentity)> {
    initial.remaining()?;
    stream.set_nonblocking(true).map_err(error)?;
    let pid = peer_pid(stream)?;
    initial.remaining()?;
    let peer = ProcessIdentity::read(pid)?.ok_or_else(|| error("caller process is unavailable"))?;
    let payload = read_frame(stream, initial)?;
    let wire: WireRequest = serde_json::from_slice(&payload)
        .map_err(|cause| error(format_args!("invalid request: {cause}")))?;
    check_version(wire.version)?;
    let database_identity = serde_json::to_value(wire.database_identity)
        .expect("the database identity always serializes");
    runtime::validate_identity(&database_identity)?;
    let request = Request {
        name: wire.name,
        coding_agent: wire.coding_agent,
        database_identity,
        deadline_monotonic_ns: wire.deadline_monotonic_ns,
    };
    initial.remaining()?;
    let deadline = request.deadline()?;
    if !peer.is_alive()? {
        return Err(error("caller process changed or exited during admission"));
    }
    deadline.remaining()?;
    Ok((request, peer))
}

fn encode_frame(value: &Value) -> Result<Vec<u8>> {
    let body = serde_json::to_vec(value).expect("JSON values always serialize");
    if !(1..=MAX_BODY).contains(&body.len()) {
        return Err(error("frame payload must contain 1 through 65536 bytes"));
    }
    let mut framed = Vec::with_capacity(4 + body.len());
    framed.extend_from_slice(&(body.len() as u32).to_be_bytes());
    framed.extend(body);
    Ok(framed)
}

pub(crate) fn success(fleet: &CreatedFleet) -> Result<Vec<u8>> {
    encode_frame(&json!({
        "version": VERSION,
        "status": "created",
        "fleet_id": fleet.fleet_id,
        "created_at": fleet.created_at,
        "director": crate::output::json::member(&fleet.director),
    }))
}

const USAGE_PREFIX: &str = "Usage: ";
const ESCAPED_ERROR_PREFIX: &str = "Error: ";

pub(crate) fn refusal(mut cause: &CafleetError) -> Vec<u8> {
    let mut layers = Vec::new();
    while let CafleetError::WithDiagnostics {
        cause: inner,
        diagnostics,
    } = cause
    {
        layers.push(diagnostics);
        cause = inner;
    }
    let message = cause.message();
    // Carry the CLI's usage exit category in the version 1 error string.
    let message = if matches!(cause, CafleetError::Usage(_)) {
        format!("{USAGE_PREFIX}{message}").into()
    } else if message.starts_with(USAGE_PREFIX) || message.starts_with(ESCAPED_ERROR_PREFIX) {
        format!("{ESCAPED_ERROR_PREFIX}{message}").into()
    } else {
        message
    };
    let mut diagnostics: Vec<_> = layers.into_iter().rev().flatten().collect();
    let mut cap = MAX_BODY;
    loop {
        let clip = |text: &str| text.floor_char_boundary(cap);
        let value = json!({
            "version": VERSION,
            "status": "refused",
            "error": &message[..clip(&message)],
            "diagnostics": diagnostics.iter().map(|text| &text[..clip(text)]).collect::<Vec<_>>(),
        });
        if let Ok(frame) = encode_frame(&value) {
            return frame;
        }
        if cap >= 2 * USAGE_PREFIX.len() {
            cap /= 2;
        } else {
            assert!(!diagnostics.is_empty(), "a refusal with minimal text fits");
            diagnostics.truncate(diagnostics.len() / 2);
        }
    }
}

fn connect_relay(relay: &ProcessIdentity, deadline: Deadline) -> Result<UnixStream> {
    let uid = nix::unistd::geteuid().as_raw();
    let directory = registration_dir(uid);
    let path = socket_path(&directory, relay.pid);
    deadline.remaining()?;
    check_directory(&directory, uid)?;
    deadline.remaining()?;
    let metadata = fs::symlink_metadata(&path).map_err(|cause| {
        error(format_args!(
            "cannot find the relay socket {}: {cause}",
            path.display()
        ))
    })?;
    check_socket(&metadata, &path, uid)?;
    deadline.remaining()?;
    let (stream, connected) = connect_socket(&path).map_err(error)?;
    if !connected {
        wait_ready(&stream, PollFlags::POLLOUT, deadline)?;
        deadline.remaining()?;
        if let Some(cause) = stream.take_error().map_err(error)? {
            return Err(error(cause));
        }
    }
    deadline.remaining()?;
    if peer_pid(&stream)? != relay.pid {
        return Err(error(
            "socket peer does not match the verified cafleet launch process",
        ));
    }
    deadline.remaining()?;
    if !relay.is_alive()? {
        return Err(error("verified cafleet launch process changed or exited"));
    }
    Ok(stream)
}

fn decode_reply(stream: &UnixStream, deadline: Deadline) -> Result<Reply> {
    let body = read_frame(stream, deadline)?;
    let reply: Reply = serde_json::from_slice(&body)
        .map_err(|cause| error(format_args!("invalid reply: {cause}")))?;
    match &reply {
        Reply::Created {
            version, director, ..
        } => {
            check_version(*version)?;
            if director["member_id"].as_i64().is_none() {
                return Err(error("invalid Director member ID in reply"));
            }
        }
        Reply::Refused { version, .. } => check_version(*version)?,
    }
    Ok(reply)
}

pub(crate) fn register(
    database_url: Option<String>,
    name: &str,
    coding_agent: CodingAgent,
    table: &dyn ProcessTable,
    deadline: Deadline,
) -> Result<Created> {
    let relay = director_session::launch_parent(table, deadline)?;
    deadline.remaining()?;
    let settings = Settings::new(database_url)?;
    deadline.remaining()?;
    let mut conn = invocation_connection(&settings.database_url, deadline)?;
    let database_identity = with_database_deadline(&mut conn, deadline.instant(), |conn| {
        let identity = runtime::database_identity(conn)?;
        deadline.remaining()?;
        let selected = fs::canonicalize(database_path(&settings.database_url)?).map_err(error)?;
        let opened = identity["canonical_path"]
            .as_str()
            .expect("database identity supplies a canonical path");
        deadline.remaining()?;
        if selected != Path::new(opened) || database_file_moved(conn)? {
            return Err(error(format_args!(
                "fleet create database changed while opening {opened:?}; current selection is {selected:?}"
            )));
        }
        Ok(identity)
    })?;
    drop(conn);
    let mut stream = connect_relay(&relay, deadline)?;
    let sample = SystemClock.monotonic_sample()?;
    let remaining = u64::try_from(deadline.remaining_at(sample.after)?.as_nanos())
        .expect("the CLI registration budget fits in u64 nanoseconds");
    let deadline_monotonic_ns = sample
        .monotonic_ns
        .checked_add(remaining)
        .ok_or_else(|| error("monotonic deadline overflows"))?;
    let request = encode_frame(&json!({
        "version": VERSION,
        "name": name,
        "coding_agent": coding_agent.name(),
        "database_identity": database_identity,
        "deadline_monotonic_ns": deadline_monotonic_ns,
    }))?;
    send(&mut stream, &request, deadline)?;
    let reply = decode_reply(&stream, deadline).map_err(|cause| cause.with_diagnostic(
        "Registration outcome is uncertain. Inspect 'cafleet fleet list' in the selected database before retrying.",
    ))?;
    match reply {
        Reply::Created {
            fleet_id,
            created_at,
            director,
            ..
        } => {
            let director_member_id = director["member_id"]
                .as_i64()
                .expect("a decoded success has a Director member ID");
            Ok(Created {
                fleet_id,
                created_at,
                director,
                director_member_id,
            })
        }
        Reply::Refused {
            error, diagnostics, ..
        } => {
            let cause = if let Some(message) = error.strip_prefix(USAGE_PREFIX) {
                CafleetError::Usage(message.into())
            } else if let Some(message) = error.strip_prefix(ESCAPED_ERROR_PREFIX) {
                CafleetError::App(message.into())
            } else {
                CafleetError::App(error)
            };
            if diagnostics.is_empty() {
                Err(cause)
            } else {
                Err(CafleetError::WithDiagnostics {
                    cause: Box::new(cause),
                    diagnostics,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Endpoint, Request, receive, refusal, success};
    use crate::broker::{CreatedFleet, MemberKind, MemberRecord, MemberStatus, Placement};
    use crate::error::{CafleetError, Result};
    use crate::multiplexer::layout::ColumnSide;
    use crate::runtime::process::ProcessIdentity;
    use crate::time::{Clock, SystemClock};
    use serde_json::{Value, json};
    use std::io::Write;
    use std::net::Shutdown;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::time::Duration;

    const MAX_PAYLOAD: u32 = 65_536;

    fn request() -> Value {
        let now = SystemClock.monotonic_sample().unwrap().monotonic_ns;
        json!({
            "version": 1,
            "name": "relay 雪 fixture",
            "coding_agent": "claude",
            "database_identity": {
                "canonical_path": "/fixture/fleet.db",
                "device": 5,
                "inode": 23,
                "instance_id": "0123456789abcdef0123456789abcdef"
            },
            "deadline_monotonic_ns": now + 3_000_000_000_u64
        })
    }

    fn frame(bytes: &[u8]) -> Vec<u8> {
        let mut framed = u32::try_from(bytes.len()).unwrap().to_be_bytes().to_vec();
        framed.extend_from_slice(bytes);
        framed
    }

    fn read_request(bytes: Vec<u8>) -> Result<(Request, ProcessIdentity)> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("relay.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let mut client = UnixStream::connect(&path).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        std::thread::scope(|scope| {
            let writer = scope.spawn(move || {
                client.write_all(&bytes).unwrap();
                client.shutdown(Shutdown::Write).unwrap();
            });
            let result = receive(&mut server);
            writer.join().unwrap();
            result
        })
    }

    fn reply(frame: &[u8]) -> Value {
        let (prefix, bytes) = frame.split_at(4);
        let length = u32::from_be_bytes(prefix.try_into().unwrap());
        assert!((1..=MAX_PAYLOAD).contains(&length), "{length}");
        assert_eq!(length as usize, bytes.len());
        serde_json::from_slice(bytes).unwrap()
    }

    #[test]
    fn accepts_a_maximum_size_request_and_pins_the_socket_peer_generation() {
        let input = request();
        let mut payload = serde_json::to_vec(&input).unwrap();
        payload.resize(MAX_PAYLOAD as usize, b' ');
        let (stored, peer) = read_request(frame(&payload)).unwrap();
        assert_eq!(stored.name, input["name"].as_str().unwrap());
        assert_eq!(
            stored.coding_agent,
            crate::coding_agent::CodingAgent::Claude
        );
        assert_eq!(stored.database_identity, input["database_identity"]);
        assert_eq!(
            stored.deadline_monotonic_ns,
            input["deadline_monotonic_ns"].as_u64().unwrap()
        );
        assert_eq!(peer, ProcessIdentity::current().unwrap());
    }

    #[test]
    fn rejects_invalid_request_lengths_and_payloads() {
        let mut version = request();
        version["version"] = json!(2);
        let mut missing = request();
        missing.as_object_mut().unwrap().remove("coding_agent");
        let cases = [
            ("zero payload length", 0_u32.to_be_bytes().to_vec()),
            (
                "oversized payload length",
                (MAX_PAYLOAD + 1).to_be_bytes().to_vec(),
            ),
            ("truncated length prefix", vec![0, 0, 0]),
            ("truncated payload", vec![0, 0, 0, 2, b'{']),
            ("invalid UTF-8", frame(&[0xff])),
            ("malformed JSON", frame(b"{")),
            (
                "missing coding agent",
                frame(&serde_json::to_vec(&missing).unwrap()),
            ),
            (
                "unsupported version",
                frame(&serde_json::to_vec(&version).unwrap()),
            ),
        ];
        for (name, bytes) in cases {
            assert!(read_request(bytes).is_err(), "{name}");
        }
    }

    #[test]
    fn rejects_expired_and_overlong_registration_budgets() {
        let now = SystemClock.monotonic_sample().unwrap().monotonic_ns;
        for (name, claimed_deadline) in [
            ("expired", now),
            ("more than five seconds", now + 30_000_000_000),
        ] {
            let mut input = request();
            input["deadline_monotonic_ns"] = json!(claimed_deadline);
            let bytes = frame(&serde_json::to_vec(&input).unwrap());
            assert!(read_request(bytes).is_err(), "{name}");
        }
    }

    #[test]
    fn endpoint_reserves_a_private_socket_until_it_is_dropped() {
        let uid = nix::unistd::geteuid().as_raw();
        let root = std::path::PathBuf::from(format!("/tmp/cafleet-director-{uid}"));
        let path = root.join(format!("{}.sock", std::process::id()));
        let endpoint = Endpoint::bind().unwrap();

        let directory = std::fs::symlink_metadata(&root).unwrap();
        assert!(directory.is_dir());
        assert_eq!(directory.uid(), uid);
        assert_eq!(directory.mode() & 0o777, 0o700);
        let socket = std::fs::symlink_metadata(&path).unwrap();
        assert!(socket.file_type().is_socket());
        assert_eq!(socket.uid(), uid);
        assert!(endpoint.accept().unwrap().is_none());
        assert!(Endpoint::bind().is_err());
        assert_eq!(
            std::fs::symlink_metadata(&path).unwrap().ino(),
            socket.ino()
        );

        let _client = UnixStream::connect(&path).unwrap();
        assert!(endpoint.accept().unwrap().is_some());
        drop(endpoint);
        assert!(!path.exists(), "dropping the endpoint removes its socket");
    }

    fn created_fleet() -> CreatedFleet {
        let stamp = "2026-12-19T01:02:03.000000+00:00";
        CreatedFleet {
            fleet_id: 7,
            name: "relay fixture".into(),
            created_at: stamp.into(),
            director: MemberRecord {
                member_id: 41,
                fleet_id: 7,
                name: "Director".into(),
                description: String::new(),
                registered_at: stamp.into(),
                status: MemberStatus::Active,
                kind: MemberKind::Director,
                placement: Placement {
                    backend: "tmux".into(),
                    mux_session: "work".into(),
                    mux_window_id: Some("@4".into()),
                    mux_window_name: Some("relay fixture".into()),
                    window_ordinal: 1,
                    column_side: ColumnSide::Left,
                    mux_pane_id: Some("%2".into()),
                    coding_agent: "claude".into(),
                    created_at: stamp.into(),
                    mux_server: "/tmp/tmux-fixture".into(),
                },
                runtime: None,
            },
        }
    }

    #[test]
    fn success_reply_uses_existing_director_shape_and_rejects_oversized_placement() {
        let mut fleet = created_fleet();
        let frame = success(&fleet).unwrap();
        assert_eq!(
            reply(&frame),
            json!({
                "version": 1,
                "status": "created",
                "fleet_id": fleet.fleet_id,
                "created_at": fleet.created_at,
                "director": crate::output::json::member(&fleet.director)
            })
        );
        let mut window = fleet.director.placement.mux_window_name.take().unwrap();
        window.push_str(&"x".repeat(MAX_PAYLOAD as usize + 4 - frame.len()));
        fleet.director.placement.mux_window_name = Some(window);
        let maximum = success(&fleet).unwrap();
        assert_eq!(maximum.len(), MAX_PAYLOAD as usize + 4);
        fleet
            .director
            .placement
            .mux_window_name
            .as_mut()
            .unwrap()
            .push('x');
        assert!(success(&fleet).is_err());
    }

    #[test]
    fn refusal_reply_preserves_the_error_and_truncates_multibyte_diagnostics() {
        let error = "registration refused";
        let advice = "Run fleet list before retrying.";
        let short = CafleetError::App(error.into()).with_diagnostic(advice);
        assert_eq!(
            reply(&refusal(&short)),
            json!({
                "version": 1,
                "status": "refused",
                "error": error,
                "diagnostics": [advice]
            })
        );

        let diagnostic = format!("{advice} {}", "雪".repeat(MAX_PAYLOAD as usize));
        let long = CafleetError::App(error.into()).with_diagnostic(&diagnostic);
        let truncated = reply(&refusal(&long));
        assert_eq!(truncated["version"], 1);
        assert_eq!(truncated["status"], "refused");
        assert_eq!(truncated["error"], error);
        let observed = truncated["diagnostics"][0].as_str().unwrap();
        assert!(observed.starts_with(advice), "{observed:?}");
        assert!(observed.len() < diagnostic.len());
    }
}
