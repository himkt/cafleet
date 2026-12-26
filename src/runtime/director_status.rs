use super::artifacts::RuntimeNamespace;
use super::control::{ControlClient, ControlDecoder, decode_strict_json, frame_body};
use super::preview::{MessageDelivery, MessageDeliveryState};
use super::{check_deadline, ensure, error, io_error};
use crate::error::Result;
use crate::time::Clock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAX_FRAME: usize = 8192;
const MAX_CLIENTS: usize = 4;
const CLIENT_BUDGET: Duration = Duration::from_millis(150);
const SERVER_LIFETIME: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StatusIdentity {
    pub(crate) database_identity: Value,
    pub(crate) session_id: String,
    pub(crate) runner_pid: i64,
    pub(crate) runner_start_identity: String,
    pub(crate) native_pid: i64,
    pub(crate) native_start_identity: String,
    pub(crate) fleet_id: i64,
    pub(crate) director_id: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DirectorDeliveryState {
    Ready,
    Held,
    Unavailable,
}

impl DirectorDeliveryState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Held => "held",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DirectorDelivery {
    pub(crate) delivery_state: DirectorDeliveryState,
    pub(crate) reason: String,
    pub(crate) message_id: Option<i64>,
}

impl DirectorDelivery {
    pub(crate) fn message_delivery(&self) -> Result<Option<MessageDelivery>> {
        let (state, expected) = match self.reason.as_str() {
            "accounting_pending" => (
                MessageDeliveryState::AccountingPending,
                DirectorDeliveryState::Held,
            ),
            "fenced" => (
                MessageDeliveryState::Fenced,
                DirectorDeliveryState::Unavailable,
            ),
            _ => return Ok(None),
        };
        ensure(
            self.delivery_state == expected,
            "Director delivery state and reason disagree",
        )?;
        let message_id = self
            .message_id
            .filter(|id| *id > 0)
            .ok_or_else(|| error("exceptional Director delivery requires a positive message ID"))?;
        Ok(Some(MessageDelivery { state, message_id }))
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if self.message_delivery()?.is_some() {
            return Ok(());
        }
        use DirectorDeliveryState::{Held, Ready, Unavailable};
        ensure(
            matches!(
                (self.delivery_state, self.reason.as_str()),
                (Ready, "ready")
                    | (Unavailable, "storage_unavailable")
                    | (
                        Held,
                        "pane_busy"
                            | "draining"
                            | "composer_too_small"
                            | "paste_disabled"
                            | "waiting_for_clear"
                            | "composer_busy"
                    )
            ),
            "invalid Director delivery state and reason",
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    MessageDeliveryStatus,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusRequest {
    op: Operation,
    identity: StatusIdentity,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusReply {
    op: Operation,
    identity: StatusIdentity,
    delivery_state: DirectorDeliveryState,
    reason: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    message_id: Option<i64>,
}

impl StatusIdentity {
    fn socket_path(&self, namespace: &RuntimeNamespace) -> Result<PathBuf> {
        ensure(
            self.fleet_id > 0,
            "Director status fleet ID must be positive",
        )?;
        let path = namespace
            .namespace_dir
            .join(format!("d-{}.sock", self.fleet_id));
        ensure(
            !path.as_os_str().as_bytes().contains(&0),
            "Director status socket path contains a NUL byte",
        )?;
        SocketAddr::from_pathname(&path).map_err(io_error)?;
        Ok(path)
    }
}

pub(crate) fn socket_path(identity: &StatusIdentity) -> Result<PathBuf> {
    identity.socket_path(&RuntimeNamespace::for_database(
        &identity.database_identity,
    )?)
}

fn frame(value: &impl Serialize) -> Result<Vec<u8>> {
    frame_body(&serde_json::to_vec(value).map_err(io_error)?, MAX_FRAME)
}

pub(crate) fn probe(identity: &StatusIdentity, clock: &dyn Clock) -> Result<DirectorDelivery> {
    let deadline = clock.now() + CLIENT_BUDGET;
    RuntimeNamespace::for_database(&identity.database_identity)?
        .validate(&identity.database_identity)?;
    let path = socket_path(identity)?;
    let request = StatusRequest {
        op: Operation::MessageDeliveryStatus,
        identity: identity.clone(),
    };
    let mut client = ControlClient::connect_with_limit(&path, deadline, clock, MAX_FRAME)?;
    let reply = client.exchange_bytes(&frame(&request)?, deadline, clock)?;
    let reply: StatusReply =
        serde_json::from_value(decode_strict_json(reply.body())?).map_err(io_error)?;
    ensure(
        reply.op == request.op && reply.identity == *identity,
        "Director status reply identity mismatch",
    )?;
    let delivery = DirectorDelivery {
        delivery_state: reply.delivery_state,
        reason: reply.reason,
        message_id: reply.message_id,
    };
    delivery.validate()?;
    check_deadline(clock.now(), deadline)?;
    Ok(delivery)
}

struct SocketFile {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl SocketFile {
    fn metadata(path: &Path) -> Result<fs::Metadata> {
        let metadata = fs::symlink_metadata(path).map_err(io_error)?;
        ensure(
            metadata.file_type().is_socket() && metadata.uid() == nix::unistd::geteuid().as_raw(),
            "private Director status socket identity required",
        )?;
        Ok(metadata)
    }

    fn matches(&self, metadata: &fs::Metadata) -> bool {
        (self.device, self.inode) == (metadata.dev(), metadata.ino())
    }
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        if Self::metadata(&self.path).is_ok_and(|metadata| self.matches(&metadata)) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(crate) struct StatusEndpoint {
    identity: StatusIdentity,
    listener: UnixListener,
    clients: Vec<Client>,
    _socket: SocketFile,
}

impl StatusEndpoint {
    pub(crate) fn bind(identity: StatusIdentity) -> Result<Self> {
        let namespace = RuntimeNamespace::for_database(&identity.database_identity)?;
        let path = identity.socket_path(&namespace)?;
        namespace.initialize(&identity.database_identity)?;
        let listener = UnixListener::bind(&path).map_err(io_error)?;
        let metadata = SocketFile::metadata(&path)?;
        let socket = SocketFile {
            path,
            device: metadata.dev(),
            inode: metadata.ino(),
        };
        fs::set_permissions(&socket.path, fs::Permissions::from_mode(0o600)).map_err(io_error)?;
        let metadata = SocketFile::metadata(&socket.path)?;
        ensure(
            socket.matches(&metadata) && metadata.mode() & 0o777 == 0o600,
            "Director status socket changed during bind",
        )?;
        listener.set_nonblocking(true).map_err(io_error)?;
        Ok(Self {
            identity,
            listener,
            clients: Vec::with_capacity(MAX_CLIENTS),
            _socket: socket,
        })
    }

    #[cfg(test)]
    fn service(&mut self, now: Instant, delivery: &DirectorDelivery) {
        self.service_with(now, || delivery.clone());
    }

    pub(super) fn service_with(&mut self, now: Instant, delivery: impl Fn() -> DirectorDelivery) {
        self.clients.retain(|client| now < client.deadline);
        if let Ok((stream, _)) = self.listener.accept()
            && self.clients.len() < MAX_CLIENTS
            && stream.set_nonblocking(true).is_ok()
        {
            self.clients.push(Client {
                stream,
                deadline: now + SERVER_LIFETIME,
                phase: ClientPhase::Reading(ControlDecoder::with_limit(MAX_FRAME)),
            });
        }
        self.clients.retain_mut(|client| {
            client
                .advance(&self.identity, now, &delivery)
                .is_ok_and(|keep_open| keep_open)
        });
    }
}

struct Client {
    stream: UnixStream,
    deadline: Instant,
    phase: ClientPhase,
}

enum ClientPhase {
    Reading(ControlDecoder),
    Writing { reply: Vec<u8>, offset: usize },
}

impl Client {
    fn advance(
        &mut self,
        identity: &StatusIdentity,
        now: Instant,
        delivery: &impl Fn() -> DirectorDelivery,
    ) -> Result<bool> {
        match &mut self.phase {
            ClientPhase::Reading(decoder) => {
                let mut bytes = [0; 4096];
                let Some(count) = io_progress(self.stream.read(&mut bytes))? else {
                    return Ok(true);
                };
                if count == 0 {
                    return Ok(false);
                }
                let frames = decoder.feed_admitted(&bytes[..count], now)?;
                if frames.is_empty() {
                    return Ok(true);
                }
                ensure(
                    frames.len() == 1,
                    "unexpected multiple Director status requests",
                )?;
                decoder.finish()?;
                let request: StatusRequest =
                    serde_json::from_value(decode_strict_json(frames[0].body())?)
                        .map_err(io_error)?;
                ensure(
                    &request.identity == identity,
                    "Director status request identity mismatch",
                )?;
                let delivery = delivery();
                let reply = frame(&StatusReply {
                    op: request.op,
                    identity: request.identity,
                    delivery_state: delivery.delivery_state,
                    reason: delivery.reason,
                    message_id: delivery.message_id,
                })?;
                self.phase = ClientPhase::Writing { reply, offset: 0 };
                Ok(true)
            }
            ClientPhase::Writing { reply, offset } => {
                match io_progress(self.stream.write(&reply[*offset..]))? {
                    None => Ok(true),
                    Some(0) => Ok(false),
                    Some(count) => {
                        *offset += count;
                        Ok(*offset < reply.len())
                    }
                }
            }
        }
    }
}

fn io_progress(result: std::io::Result<usize>) -> Result<Option<usize>> {
    match result {
        Ok(count) => Ok(Some(count)),
        Err(cause) if matches!(cause.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
            Ok(None)
        }
        Err(cause) => Err(io_error(cause)),
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::runtime::control::test_support::read_fixture_frame;
    use serde_json::json;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    pub(crate) fn with_status_endpoint<T>(
        identity: StatusIdentity,
        delivery: DirectorDelivery,
        check: impl FnOnce() -> T,
    ) -> T {
        let mut endpoint = StatusEndpoint::bind(identity).unwrap();
        std::thread::scope(|scope| {
            let (stop, stopped) = mpsc::channel::<()>();
            scope.spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    stopped.recv_timeout(Duration::from_millis(1))
                {
                    endpoint.service(Instant::now(), &delivery);
                }
            });
            let result = check();
            drop(stop);
            result
        })
    }

    pub(crate) fn with_recorded_status_endpoint<T>(
        identity: StatusIdentity,
        delivery: Option<DirectorDelivery>,
        check: impl FnOnce() -> T,
    ) -> (T, Vec<Value>) {
        let endpoint = StatusEndpoint::bind(identity.clone()).unwrap();
        std::thread::scope(|scope| {
            let (stop, stopped) = mpsc::channel::<()>();
            let server = scope.spawn(move || {
                let mut requests = Vec::new();
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    stopped.recv_timeout(Duration::from_millis(1))
                {
                    let (mut peer, _) = match endpoint.listener.accept() {
                        Ok(connection) => connection,
                        Err(error) if error.kind() == ErrorKind::WouldBlock => continue,
                        Err(error) => panic!("accept status fixture peer: {error}"),
                    };
                    let start = Instant::now();
                    let request_frame = read_fixture_frame(&mut peer);
                    let request: StatusRequest =
                        serde_json::from_slice(&request_frame[4..]).unwrap();
                    assert_eq!(request.identity, identity);
                    let reply = delivery.as_ref().map(|delivery| {
                        let bytes = frame(&StatusReply {
                            op: request.op,
                            identity: request.identity,
                            delivery_state: delivery.delivery_state,
                            reason: delivery.reason.clone(),
                            message_id: delivery.message_id,
                        })
                        .unwrap();
                        peer.write_all(&bytes).unwrap();
                        crate::digest::hex(&bytes)
                    });
                    requests.push(json!({
                        "elapsed_ms": start.elapsed().as_millis(),
                        "request_hex": crate::digest::hex(&request_frame),
                        "reply_hex": reply,
                    }));
                }
                requests
            });
            let result = check();
            drop(stop);
            (result, server.join().unwrap())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::with_status_endpoint;
    use super::*;
    use crate::db::test_support::{initialized_file_conn, table_snapshot};
    use crate::runtime::control::test_support::independent_frame;
    use crate::runtime::director_session::test_support::Launch;
    use crate::time::{Clock, test_support::TestClock};
    use serde_json::{Value, json};
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::time::{Duration, Instant};

    fn peer(path: &Path) -> UnixStream {
        let stream = UnixStream::connect(path).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        stream
    }

    fn request(identity: &StatusIdentity) -> Value {
        json!({"op":"message_delivery_status","identity":identity})
    }

    fn send_frame(peer: &mut UnixStream, bytes: &[u8]) -> Vec<u8> {
        let frame = independent_frame(bytes);
        peer.write_all(&frame).unwrap();
        frame
    }

    fn read_reply(peer: &mut UnixStream) -> Vec<u8> {
        let mut header = [0; 4];
        peer.read_exact(&mut header).unwrap();
        let length = u32::from_be_bytes(header) as usize;
        assert!((1..=8192).contains(&length));
        let mut frame = header.to_vec();
        frame.resize(4 + length, 0);
        peer.read_exact(&mut frame[4..]).unwrap();
        frame
    }

    #[test]
    fn concurrent_status_peers_receive_matching_replies_while_a_partial_peer_expires() {
        let dir = crate::runtime::artifacts::test_support::short_tempdir();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let binding = launch.bind(&mut conn);
        let identity = launch.session.status_identity(&binding).unwrap();
        let delivery = DirectorDelivery {
            delivery_state: DirectorDeliveryState::Held,
            reason: "accounting_pending".into(),
            message_id: Some(87),
        };
        let path = socket_path(&identity).unwrap();
        let mut endpoint = StatusEndpoint::bind(identity.clone()).unwrap();
        let clock = TestClock::starting_at(Instant::now());
        let mut events = Vec::new();
        let mut observe = |id, tag, bytes: Option<&[u8]>| {
            events.push(json!({
                "at_ms": clock.elapsed().as_millis(), "id": id, "tag": tag,
                "bytes_hex": bytes.map(crate::digest::hex),
            }));
        };
        let mut stalled = peer(&path);
        observe(1, "connect", None);
        stalled.write_all(&[0, 0]).unwrap();
        observe(1, "send", Some(&[0, 0]));
        endpoint.service(clock.now(), &delivery);

        let good = request(&identity);
        let mut first = peer(&path);
        observe(2, "connect", None);
        let mut second = peer(&path);
        observe(3, "connect", None);
        for (id, stream) in [(2, &mut first), (3, &mut second)] {
            let bytes = send_frame(stream, &serde_json::to_vec(&good).unwrap());
            observe(id, "send", Some(&bytes));
        }
        let mut wrong = good.clone();
        wrong["identity"]["native_start_identity"] = json!("stale generation");
        let mut rejected = peer(&path);
        observe(4, "connect", None);
        let bytes = send_frame(&mut rejected, &serde_json::to_vec(&wrong).unwrap());
        observe(4, "send", Some(&bytes));
        for ms in 50..60 {
            clock.set_elapsed(Duration::from_millis(ms));
            endpoint.service(clock.now(), &delivery);
        }
        for (id, stream) in [(2, &mut first), (3, &mut second)] {
            let reply = read_reply(stream);
            assert_eq!(
                serde_json::from_slice::<Value>(&reply[4..]).unwrap(),
                json!({
                    "op":"message_delivery_status", "identity":identity,
                    "delivery_state":"held", "reason":"accounting_pending", "message_id":87
                })
            );
            observe(id, "receive", Some(&reply));
        }
        assert_eq!(rejected.read(&mut [0]).unwrap(), 0);
        observe(4, "eof", None);
        let mut oversized = peer(&path);
        oversized.write_all(&8193_u32.to_be_bytes()).unwrap();
        for ms in 60..65 {
            clock.set_elapsed(Duration::from_millis(ms));
            endpoint.service(clock.now(), &delivery);
        }
        assert_eq!(oversized.read(&mut [0]).unwrap(), 0);
        stalled.set_nonblocking(true).unwrap();
        assert_eq!(
            stalled.read(&mut [0]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        observe(1, "would_block", None);
        stalled.set_nonblocking(false).unwrap();
        clock.set_elapsed(Duration::from_millis(101));
        endpoint.service(clock.now(), &delivery);
        assert_eq!(stalled.read(&mut [0]).unwrap(), 0);
        observe(1, "eof", None);
        if let Some(destination) = std::env::var_os("CAFLEET_DIAGNOSTIC_EVIDENCE") {
            use crate::db::test_support::diagnostic_row;

            let mut output = fs::OpenOptions::new()
                .append(true)
                .open(Path::new(&destination).join("exchange.jsonl"))
                .unwrap();
            let fleet = diagnostic_row(&conn, "fleets", "fleet_id", identity.fleet_id);
            let session = diagnostic_row(&conn, "director_sessions", "fleet_id", identity.fleet_id);
            for (scenario, peers) in [
                ("concurrent_clients", &[1, 2, 3][..]),
                ("identity_mismatch", &[4][..]),
            ] {
                let observed: Vec<_> = events
                    .iter()
                    .filter(|event| peers.contains(&event["id"].as_i64().unwrap()))
                    .collect();
                let record = json!({
                    "scenario":scenario, "fleet":fleet, "director_session":session,
                    "delivery":{"delivery_state":delivery.delivery_state,"reason":delivery.reason,"message_id":delivery.message_id},
                    "events":observed,
                });
                output.write_all(format!("{record}\n").as_bytes()).unwrap();
            }
        }
    }

    #[test]
    fn status_probe_before_member_creation_is_read_only_during_database_contention() {
        let home = tempfile::Builder::new()
            .prefix("h")
            .tempdir_in("/tmp")
            .unwrap();
        let parent = home.path().join(".local/share/cafleet");
        std::fs::create_dir_all(&parent).unwrap();
        let path = parent.join(format!("cafleet_{}.db", crate::cli::VERSION));
        let settings = crate::config::Settings::for_database(&path);
        let mut conn = crate::db::connect(&settings.database_url).unwrap();
        crate::db::initialize(&mut conn, &settings.database_url).unwrap();
        let launch = Launch::new(&conn);
        let binding = launch.bind(&mut conn);
        let identity = launch.session.status_identity(&binding).unwrap();
        let path = socket_path(&identity).unwrap();
        let attachment = |name: &str| matches!(name, "director_sessions" | "member_placements");
        let before = table_snapshot(&conn, attachment);
        let competing = crate::db::connect(&settings.database_url).unwrap();
        competing.execute_batch("BEGIN EXCLUSIVE").unwrap();
        conn.busy_timeout(Duration::ZERO).unwrap();
        let blocked = conn
            .query_row("SELECT fleet_id FROM director_sessions", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap_err();
        assert_eq!(
            blocked.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
        let delivery = DirectorDelivery {
            delivery_state: DirectorDeliveryState::Held,
            reason: "accounting_pending".into(),
            message_id: Some(87),
        };
        with_status_endpoint(identity.clone(), delivery, || {
            let clock = crate::time::SystemClock;
            let reply = probe(&identity, &clock).unwrap();
            assert_eq!(reply.delivery_state.as_str(), "held");
            assert_eq!(reply.reason, "accounting_pending");
            assert_eq!(reply.message_id, Some(87));
            assert_eq!(
                std::fs::symlink_metadata(&path)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            assert!(StatusEndpoint::bind(identity.clone()).is_err());
            assert_eq!(probe(&identity, &clock).unwrap().message_id, Some(87));
        });
        assert!(!path.try_exists().unwrap());
        assert!(path.with_file_name("identity.json").is_file());
        competing.execute_batch("ROLLBACK").unwrap();
        assert_eq!(table_snapshot(&conn, attachment), before);
    }

    #[test]
    fn dropping_a_status_endpoint_preserves_a_replacement_at_its_path() {
        let dir = crate::runtime::artifacts::test_support::short_tempdir();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let binding = launch.bind(&mut conn);
        let identity = launch.session.status_identity(&binding).unwrap();
        let path = socket_path(&identity).unwrap();
        let old = StatusEndpoint::bind(identity.clone()).unwrap();
        std::fs::rename(&path, path.with_file_name("retired.sock")).unwrap();
        let replacement = StatusEndpoint::bind(identity).unwrap();
        drop(old);
        let _stream = peer(&path);
        drop(replacement);
        assert!(!path.try_exists().unwrap());
    }
}
