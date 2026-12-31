#[cfg(test)]
mod tests {
    use super::{handle, resolve_launch};
    use crate::agent::{Actor, evidence, workflow};
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::coding_agent::CodingAgent::{self, Claude, Codex, Opencode};
    use crate::db::test_support::{initialized_file_conn, table_snapshot};
    use crate::digest::sha256_hex;
    use rusqlite::TransactionBehavior;
    use serde_json::json;
    use std::cell::Cell;

    const PROMPT: &str = "Review this literal: $(false) {member_id}\n日本語";
    const MODELS: &str = "opencode/glm-5.3\nopencode-go/glm-5.3\nopencode-go/kimi-k3.1-pro\n";

    struct RouteCase {
        name: &'static str,
        role: &'static str,
        inherited: CodingAgent,
        pin: Option<CodingAgent>,
        model: Option<&'static str>,
        effort: Option<&'static str>,
        listing: Option<&'static str>,
        backend: CodingAgent,
        native_suffix: &'static [&'static str],
    }

    #[test]
    fn managed_launch_routes_models_into_native_arguments() {
        let cases = [
            RouteCase {
                name: "inherited Codex reviewer",
                role: "reviewer",
                inherited: Codex,
                pin: None,
                model: None,
                effort: None,
                listing: None,
                backend: Codex,
                native_suffix: &[
                    "--model", "gpt-6.3-astra", "--config=model_reasoning_effort=high", PROMPT,
                ],
            },
            RouteCase {
                name: "GPT family selects the ordinary Codex default",
                role: "tester",
                inherited: Opencode,
                pin: None,
                model: Some("gpt"),
                effort: None,
                listing: None,
                backend: Codex,
                native_suffix: &[
                    "--model", "gpt-6.2-sol", "--config=model_reasoning_effort=medium", PROMPT,
                ],
            },
            RouteCase {
                name: "Claude family selects the reviewer default",
                role: "reviewer",
                inherited: Codex,
                pin: None,
                model: Some("claude"),
                effort: None,
                listing: None,
                backend: Claude,
                native_suffix: &["--model", "claude-opus-5-5", "--effort", "high", PROMPT],
            },
            RouteCase {
                name: "OpenCode reviewer default omits effort",
                role: "reviewer",
                inherited: Codex,
                pin: Some(Opencode),
                model: None,
                effort: None,
                listing: Some(MODELS),
                backend: Opencode,
                native_suffix: &["--model", "opencode-go/kimi-k3.1-pro", "--prompt", PROMPT],
            },
            RouteCase {
                name: "two eligible OpenCode providers prefer Go",
                role: "tester",
                inherited: Codex,
                pin: None,
                model: Some("glm-5.3"),
                effort: None,
                listing: Some(MODELS),
                backend: Opencode,
                native_suffix: &["--model", "opencode-go/glm-5.3", "--prompt", PROMPT],
            },
            RouteCase {
                name: "provider pin bypasses discovery and preserves the exact token",
                role: "tester",
                inherited: Claude,
                pin: None,
                model: Some("anthropic/claude-sonnet-4-6"),
                effort: None,
                listing: None,
                backend: Opencode,
                native_suffix: &["--model", "anthropic/claude-sonnet-4-6", "--prompt", PROMPT],
            },
            RouteCase {
                name: "native catalog normalization retains explicit effort",
                role: "tester",
                inherited: Opencode,
                pin: None,
                model: Some("GPT 6.1 Sol"),
                effort: Some("xhigh"),
                listing: None,
                backend: Codex,
                native_suffix: &[
                    "--model", "gpt-6.1-sol", "--config=model_reasoning_effort=xhigh", PROMPT,
                ],
            },
            RouteCase {
                name: "spelling dictionary maps a Claude candidate to native Claude",
                role: "tester",
                inherited: Opencode,
                pin: None,
                model: Some("sonnet 4.6"),
                effort: None,
                listing: None,
                backend: Claude,
                native_suffix: &["--model", "claude-sonnet-4-6", "--effort", "high", PROMPT],
            },
            RouteCase {
                name: "custom exact native token passes through",
                role: "tester",
                inherited: Claude,
                pin: Some(Codex),
                model: Some("gpt-custom-preview"),
                effort: None,
                listing: None,
                backend: Codex,
                native_suffix: &[
                    "--model", "gpt-custom-preview", "--config=model_reasoning_effort=medium", PROMPT,
                ],
            },
        ];

        for case in cases {
            let listed = Cell::new(false);
            let (backend, model, effort) = resolve_launch(
                case.inherited,
                case.role,
                case.pin,
                case.model,
                case.effort,
                || {
                    listed.set(true);
                    Ok(case.listing.unwrap_or_else(|| panic!("{}: unexpected listing", case.name)).into())
                },
            )
            .unwrap_or_else(|error| panic!("{}: {error}", case.name));
            assert_eq!(backend, case.backend, "{}", case.name);
            assert_eq!(listed.get(), case.listing.is_some(), "{}", case.name);
            if backend == Opencode {
                assert_eq!(effort, None, "{}", case.name);
            }

            let policy = backend.resolve_policy(None).unwrap();
            let argv = backend
                .build_spawn_argv_with_policy(PROMPT, "worker", Some(&model), effort.as_deref(), &policy)
                .unwrap_or_else(|error| panic!("{}: {error}", case.name));
            assert_eq!(
                &argv[argv.len() - case.native_suffix.len()..],
                case.native_suffix,
                "{}: {argv:?}",
                case.name
            );
        }
    }

    #[test]
    fn managed_launch_rejects_unroutable_models_efforts_and_listings() {
        let cases = [
            ("pinned family mismatch", Some(Codex), Some("opus"), None, None),
            ("unknown family", None, Some("gemini"), None, None),
            ("unsupported native effort", Some(Codex), None, Some("max"), None),
            ("unsupported OpenCode effort", Some(Opencode), Some("private/custom"), Some("high"), None),
            ("missing exact OpenCode role default", Some(Opencode), None, None, Some("opencode/kimi-k3.1-pro\n")),
            ("listing must match whole catalog lines", None, Some("glm-5.3"), None, Some("available: opencode-go/glm-5.3\nopencode/glm-5.3-flash\ncustom/glm-5.3\n")),
        ];
        for (name, backend, model, effort, listing) in cases {
            let result = resolve_launch(Codex, "reviewer", backend, model, effort, || {
                Ok(listing.unwrap_or_else(|| panic!("{name}: unexpected listing")).into())
            });
            assert!(result.is_err(), "{name}: {result:?}");
        }
    }

    #[test]
    fn spawn_plan_records_resolved_selection_only_for_current_authorized_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let (fleet_id, director_id) = create_fleet_fixture(&mut conn, "launch planner");
        let (other_fleet, other_director) = create_fleet_fixture(&mut conn, "other planner");
        let actor = Actor {
            fleet_id,
            member_id: director_id,
            director_id,
            run_id: None,
            generation: 1,
            operator: false,
        };
        let other_actor = Actor {
            fleet_id: other_fleet,
            member_id: other_director,
            director_id: other_director,
            ..actor.clone()
        };
        let document = b"# Launch planning\n\n**Status**: Approved\n\n**Progress**: 0/1 tasks complete\n\n## Implementation\n\n### Step 1: Plan launch\n\n- [ ] Plan launch. <!-- completed: -->\n";
        let path = dir.path().join("design-doc.md");
        std::fs::write(&path, document).unwrap();

        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        let opened = workflow::handle(
            &tx,
            &actor,
            "workflow-open",
            &json!({
                "kind": "execute",
                "entry_mode": "execute",
                "path": path,
                "document_condition": {"digest": sha256_hex(document)},
                "review_base": "0123456789abcdef0123456789abcdef01234567",
            }),
            "open",
        )
        .unwrap();
        let workflow_id = opened["workflow_id"].as_i64().unwrap();
        let view = workflow::handle(
            &tx,
            &actor,
            "workflow-view",
            &json!({"workflow_id": workflow_id}),
            "view",
        )
        .unwrap();
        let revision = view["revision"].as_i64().unwrap();
        let prompt_id = evidence::publish(&tx, &actor, "prompt", "director", PROMPT.as_bytes()).unwrap();
        let foreign_prompt = evidence::publish(&tx, &other_actor, "prompt", "director", b"foreign prompt").unwrap();
        tx.commit().unwrap();

        let params = json!({
            "workflow_id": workflow_id,
            "expected_revision": revision,
            "role": "tester",
            "prompt_evidence_id": prompt_id,
            "model": "anthropic/claude-sonnet-4-6",
        });
        let initial = table_snapshot(&conn, |table| table.starts_with("agent_"));
        let invalid = [
            ("stale revision", "expected_revision", json!(revision + 1), "conflict"),
            ("foreign prompt", "prompt_evidence_id", json!(foreign_prompt), "forbidden"),
            ("unknown launch override", "member_id", json!(1), "invalid_request"),
        ];
        for (name, field, value, code) in invalid {
            let mut request = params.clone();
            request[field] = value;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
            let error = handle(&tx, &actor, "spawn-plan", &request, name).unwrap_err();
            assert!(error.message().starts_with(code), "{name}: {error}");
            assert_eq!(table_snapshot(&tx, |table| table.starts_with("agent_")), initial, "{name}");
            tx.rollback().unwrap();
        }

        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        let plan = handle(&tx, &actor, "spawn-plan", &params, "valid plan").unwrap();
        assert!(plan["plan_id"].as_i64().unwrap() > 0);
        assert_eq!(plan["backend"], "opencode");
        assert_eq!(plan["model"], "anthropic/claude-sonnet-4-6");
        assert!(plan["effort"].is_null());
        let digest = plan["audit_digest"].as_str().unwrap();
        assert_eq!(digest.len(), 64);
        assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
        tx.commit().unwrap();
        assert_ne!(table_snapshot(&conn, |table| table.starts_with("agent_")), initial);
    }
}
