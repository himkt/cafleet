#[cfg(test)]
mod tests {
    use super::handle;
    use crate::agent::{Actor, evidence};
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::db::test_support::initialized_file_conn;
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

        fn query(&self, mut params: Value) -> Value {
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
            )
            .unwrap_or_else(|error| panic!("{params}: {error}"));
            tx.commit().unwrap();
            result
        }

        fn snapshot(&self) -> Value {
            self.query(json!({"kind": "snapshot"}))["snapshot_id"].clone()
        }

        fn evidence(&self, result: &Value) -> Vec<u8> {
            let id = result["evidence_id"].as_str().unwrap();
            evidence::read(&self.conn, &self.actor, id).unwrap()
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
        let paths = json!(["caller.rs", "finding.rs", "implementation.rs", "policy.md", "test.rs"]);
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

        repeat.as_object_mut().unwrap().remove("external_inputs");
        assert_eq!(fixture.query(repeat)["reusable"], false);
    }
}
