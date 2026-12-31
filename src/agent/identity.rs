#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::ProcessIdentity;
    use crate::runtime::test_support::Fixture;
    use std::os::unix::net::UnixStream;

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
