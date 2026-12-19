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
