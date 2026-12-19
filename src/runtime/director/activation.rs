#[cfg(test)]
mod tests {
    use super::{verify_database, verify_descendant};
    use crate::broker::runtime::database_identity;
    use crate::config::Settings;
    use crate::db::test_support::initialized_file_conn;
    use crate::multiplexer::caller;
    use crate::runtime::{ProcessIdentity, test_support::FixtureProcessTable};
    use crate::time::Deadline;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command};
    use std::time::Instant;

    #[test]
    fn snapshot_capture_refuses_a_degraded_parser_and_keeps_forwarding_output() {
        use super::{Relay, SnapshotRequest};
        use crate::runtime::TerminalSize;
        use crate::runtime::test_support::virtual_clock;
        use crate::runtime::transport::ScreenObserver;
        use crate::runtime::transport::test_support::{FakeDisplay, FakeInput, FakePty};
        use crate::time::Clock;
        use std::sync::mpsc;
        use std::time::Duration;

        let clock = virtual_clock();
        let mut relay = Relay::new(
            TerminalSize {
                rows: 40,
                cols: 120,
            },
            clock.clone(),
            (FakeInput::default(), FakeDisplay::default()),
            FakePty::new(b"native output", 32),
        )
        .unwrap();
        let (reply, _response) = mpsc::channel();
        let request = SnapshotRequest {
            deadline: Deadline::until(clock.now() + Duration::from_secs(1)),
            reply,
        };

        let healthy = request.capture(&mut relay).unwrap();
        assert!(healthy.view().contents().contains("native output"));
        relay.observer.parser_failure().unwrap();
        relay.pty.output.chunks.push_back(b" continues".to_vec());

        let refusal = request.capture(&mut relay).unwrap_err();
        assert_eq!(refusal.message(), "Director terminal parser is degraded");
        assert_eq!(relay.terminal.1.bytes, b"native output continues");
        assert!(relay.pty.written.is_empty());
    }

    #[test]
    fn database_verification_accepts_the_open_file_and_its_canonical_alias() {
        let dir = tempfile::tempdir().unwrap();
        let conn = initialized_file_conn(&dir);
        let path = Path::new(conn.path().unwrap());
        let alias = dir.path().join("alias.db");
        std::os::unix::fs::symlink(path, &alias).unwrap();
        let identity = database_identity(&conn).unwrap();

        for (name, selection) in [("original", path), ("alias", alias.as_path())] {
            let result = verify_database(&conn, &Settings::for_database(selection), &identity);
            assert!(result.is_ok(), "{name}: {result:?}");
        }
    }

    #[test]
    fn database_verification_refuses_different_selections_and_reports_both_paths() {
        let relay_dir = tempfile::tempdir().unwrap();
        let caller_dir = tempfile::tempdir().unwrap();
        let relay = initialized_file_conn(&relay_dir);
        let caller = initialized_file_conn(&caller_dir);
        let path = Path::new(relay.path().unwrap());
        let relay_path = path.canonicalize().unwrap();
        let copy_path = relay_dir.path().join("copy.db");
        relay.execute_batch("PRAGMA journal_mode=DELETE").unwrap();
        std::fs::copy(path, &copy_path).unwrap();
        let copy = rusqlite::Connection::open(&copy_path).unwrap();
        let settings = Settings::for_database(path);

        let original = database_identity(&relay).unwrap();
        let copied = database_identity(&copy).unwrap();
        assert_eq!(original["instance_id"], copied["instance_id"]);
        assert_ne!(original["inode"], copied["inode"]);
        let cases = [
            ("different database", database_identity(&caller).unwrap()),
            ("copy with the same instance ID", copied),
        ];
        for (name, selected) in cases {
            let error = verify_database(&relay, &settings, &selected)
                .expect_err("the caller and relay must select the same database");
            let message = error.message();
            for expected in [
                relay_path.to_str().unwrap(),
                selected["canonical_path"].as_str().unwrap(),
            ] {
                assert!(message.contains(expected), "{name}: {message}");
            }
        }
    }

    #[test]
    fn database_verification_refuses_an_open_connection_after_its_path_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let conn = initialized_file_conn(&dir);
        conn.execute_batch("PRAGMA journal_mode=DELETE").unwrap();
        let path = PathBuf::from(conn.path().unwrap());
        let settings = Settings::for_database(&path);
        let original = database_identity(&conn).unwrap();
        let copy = dir.path().join("replacement.db");
        std::fs::copy(&path, &copy).unwrap();
        std::fs::rename(&copy, &path).unwrap();

        let reopened = rusqlite::Connection::open(&path).unwrap();
        let current = database_identity(&reopened).unwrap();
        assert_eq!(original["canonical_path"], current["canonical_path"]);
        assert_eq!(original["instance_id"], current["instance_id"]);
        assert_ne!(original["inode"], current["inode"]);

        for (name, identity) in [
            ("caller opened before replacement", &original),
            ("caller opened after replacement", &current),
        ] {
            let error = verify_database(&conn, &settings, identity)
                .expect_err("the relay connection must still refer to the selected file");
            let message = error.message();
            assert!(
                message.contains(identity["canonical_path"].as_str().unwrap()),
                "{name}: {message}"
            );
        }
    }

    struct SleepingChild(Child);

    impl SleepingChild {
        fn spawn() -> Self {
            Self(Command::new("sleep").arg("30").spawn().unwrap())
        }

        fn identity(&self) -> ProcessIdentity {
            ProcessIdentity::read(i64::from(self.0.id()))
                .unwrap()
                .expect("the spawned child has a live generation")
        }
    }

    impl Drop for SleepingChild {
        fn drop(&mut self) {
            self.0.kill().unwrap();
            self.0.wait().unwrap();
        }
    }

    #[test]
    fn descendant_verification_requires_the_current_relay_and_live_direct_child() {
        let sleeper = SleepingChild::spawn();
        let native = sleeper.identity();
        let relay = ProcessIdentity::current().unwrap();
        let caller_pid = 2_000_000_001;
        let worker_pid = 2_000_000_002;
        let outside_pid = 2_000_000_003;
        let wrong_child_pid = 2_000_000_004;
        let launch = &["cafleet", "launch", "--", "codex", "--no-daemon"];
        let worker = &["codex", "app-server"];
        let table = |worker_parent| {
            FixtureProcessTable::new(caller_pid)
                .process(caller_pid, worker_pid, &["cafleet", "fleet", "create"])
                .process(worker_pid, worker_parent, worker)
        };
        let local = |relay_parent: i64, relay_argv: &[&str]| {
            table(native.pid)
                .process(native.pid, relay.pid, &["codex", "--no-daemon"])
                .process(relay.pid, relay_parent, relay_argv)
        };
        let mut stale = native.clone();
        stale.start_identity.push_str("-previous");
        let cases = [
            (
                "session-local Codex app-server",
                local(1, launch),
                &native,
                Deadline::new(),
                true,
            ),
            (
                "no launch ancestor",
                local(1, &["sh"]),
                &native,
                Deadline::new(),
                false,
            ),
            (
                "caller belongs to another child under the same relay",
                table(wrong_child_pid)
                    .process(wrong_child_pid, relay.pid, &["codex"])
                    .process(relay.pid, 1, launch),
                &native,
                Deadline::new(),
                false,
            ),
            (
                "unowned shared server outside the direct child's subtree",
                local(outside_pid, launch).process(outside_pid, 1, worker),
                &native,
                Deadline::new(),
                false,
            ),
            (
                "ancestry stops above the relay",
                local(outside_pid, launch),
                &native,
                Deadline::new(),
                false,
            ),
            (
                "recorded child generation has changed",
                local(1, launch),
                &stale,
                Deadline::new(),
                false,
            ),
            (
                "registration budget has expired",
                local(1, launch),
                &native,
                Deadline::until(Instant::now()),
                false,
            ),
        ];
        for (name, table, child, deadline, accepted) in cases {
            let result = verify_descendant(&caller::walk(&table), &table, child, deadline);
            assert_eq!(result.is_ok(), accepted, "{name}: {result:?}");
        }
    }
}
