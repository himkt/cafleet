#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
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
        stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        stream
    }

    fn request(identity: &StatusIdentity) -> Value {
        json!({"op":"message_delivery_status","identity":identity})
    }

    fn send_frame(peer: &mut UnixStream, bytes: &[u8]) {
        peer.write_all(&independent_frame(bytes)).unwrap();
    }

    fn read_reply(peer: &mut UnixStream) -> Value {
        let mut header = [0; 4];
        peer.read_exact(&mut header).unwrap();
        let length = u32::from_be_bytes(header) as usize;
        assert!((1..=8192).contains(&length));
        let mut body = vec![0; length];
        peer.read_exact(&mut body).unwrap();
        serde_json::from_slice(&body).unwrap()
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
        let mut stalled = peer(&path);
        stalled.write_all(&[0, 0]).unwrap();
        endpoint.service(clock.now(), &delivery);

        let good = request(&identity);
        let mut first = peer(&path);
        let mut second = peer(&path);
        for stream in [&mut first, &mut second] {
            send_frame(stream, &serde_json::to_vec(&good).unwrap());
        }
        let mut wrong = good.clone();
        wrong["identity"]["native_start_identity"] = json!("stale generation");
        let mut rejected = peer(&path);
        send_frame(&mut rejected, &serde_json::to_vec(&wrong).unwrap());
        for ms in 50..60 {
            clock.set_elapsed(Duration::from_millis(ms));
            endpoint.service(clock.now(), &delivery);
        }
        for stream in [&mut first, &mut second] {
            assert_eq!(read_reply(stream), json!({
                "op":"message_delivery_status", "identity":identity,
                "delivery_state":"held", "reason":"accounting_pending", "message_id":87
            }));
        }
        assert_eq!(rejected.read(&mut [0]).unwrap(), 0);
        let mut oversized = peer(&path);
        oversized.write_all(&8193_u32.to_be_bytes()).unwrap();
        for ms in 60..65 {
            clock.set_elapsed(Duration::from_millis(ms));
            endpoint.service(clock.now(), &delivery);
        }
        assert_eq!(oversized.read(&mut [0]).unwrap(), 0);
        stalled.set_nonblocking(true).unwrap();
        assert_eq!(stalled.read(&mut [0]).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        clock.set_elapsed(Duration::from_millis(101));
        endpoint.service(clock.now(), &delivery);
        assert_eq!(stalled.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn status_probe_before_member_creation_is_read_only_during_database_contention() {
        let home = tempfile::Builder::new().prefix("h").tempdir_in("/tmp").unwrap();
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
        competing.execute_batch("BEGIN IMMEDIATE").unwrap();
        let delivery = DirectorDelivery {
            delivery_state: DirectorDeliveryState::Unavailable,
            reason: "fenced".into(),
            message_id: Some(87),
        };
        with_status_endpoint(identity.clone(), delivery, || {
            let clock = crate::time::SystemClock;
            let reply = probe(&identity, &clock).unwrap();
            assert_eq!(reply.delivery_state.as_str(), "unavailable");
            assert_eq!(reply.reason, "fenced");
            assert_eq!(reply.message_id, Some(87));
            assert_eq!(std::fs::symlink_metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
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
