use crate::coding_agent::CodingAgent;
use crate::error::CafleetError;
use crate::multiplexer::CommandRunner;
use crate::multiplexer::Multiplexer;
use crate::multiplexer::MuxBackend;
use crate::multiplexer::caller_server;
use crate::runtime::ProcessTable;
use std::collections::HashMap;
use std::rc::Rc;

const MAX_ANCESTRY: usize = 4096;

const START_LAUNCH: &str = "start cafleet launch from the intended Director pane";

pub(crate) struct CallerMux {
    pub(crate) backend: MuxBackend,
    pub(crate) server: String,
    pub(crate) mux: Box<dyn Multiplexer>,
}

pub(crate) struct CallerPane {
    pub(crate) variable: &'static str,
    pub(crate) pane: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WalkEnd {
    Complete,
    Stopped { pid: i64 },
    Unreadable { cause: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ancestry {
    /// Caller first.
    pub(crate) entries: Vec<(i64, Vec<String>)>,
    pub(crate) end: WalkEnd,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SharedServer {
    pub(crate) label: String,
    pub(crate) pid: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    PaneNotFound,
    PaneNotAncestor { pane_pid: i64 },
    WalkStopped { pid: i64 },
    NestedPidNamespace,
    ProcessUnreadable { cause: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verification {
    Verified,
    Refused(Refusal),
}

pub(crate) fn walk(table: &dyn ProcessTable) -> Ancestry {
    let mut entries: Vec<(i64, Vec<String>)> = Vec::new();
    let mut pid = table.own_pid();
    let end = loop {
        if pid == 1 {
            break WalkEnd::Complete;
        }
        if entries.len() == MAX_ANCESTRY {
            let (last, _) = entries.last().expect("a capped walk has recorded entries");
            break WalkEnd::Stopped { pid: *last };
        }
        match table.entry(pid) {
            Err(error) => {
                break WalkEnd::Unreadable {
                    cause: error.to_string(),
                };
            }
            Ok(None) => break WalkEnd::Stopped { pid },
            Ok(Some(entry)) => {
                entries.push((pid, entry.argv));
                if entry.parent == 0 {
                    break WalkEnd::Stopped { pid };
                }
                pid = entry.parent;
            }
        }
    };
    Ancestry { entries, end }
}

/// Row 1: the nearest ancestor that matches a shared-server signature.
pub(crate) fn shared_server(ancestry: &Ancestry) -> Option<SharedServer> {
    ancestry.entries.iter().find_map(|(pid, argv)| {
        CodingAgent::all().iter().find_map(|agent| {
            agent
                .shared_server_signatures()
                .iter()
                .find(|signature| signature.matches(argv))
                .map(|signature| SharedServer {
                    label: signature.label(*agent),
                    pid: *pid,
                })
        })
    })
}

fn lookup(env: &HashMap<String, String>) -> impl Fn(&str) -> Option<String> + '_ {
    |name: &str| env.get(name).filter(|value| !value.is_empty()).cloned()
}

fn available(
    backend: MuxBackend,
    server: String,
    runner: Rc<dyn CommandRunner>,
) -> Result<CallerMux, CafleetError> {
    let mux = backend.for_server(&server, runner);
    mux.ensure_available()?;
    Ok(CallerMux {
        backend,
        server,
        mux,
    })
}

/// Backend detection, server resolution and availability for the caller's environment.
pub(crate) fn resolve_env_mux(
    env: &HashMap<String, String>,
    runner: Rc<dyn CommandRunner>,
) -> Result<CallerMux, CafleetError> {
    let backend = MuxBackend::detect(env)?;
    let server = caller_server(backend, lookup(env), runner.as_ref())?;
    available(backend, server, runner)
}

pub(crate) fn verified_launch_pane(
    env: &HashMap<String, String>,
    runner: Rc<dyn CommandRunner>,
    table: &dyn ProcessTable,
    ancestry: &Ancestry,
) -> Result<(CallerMux, String), CafleetError> {
    let refusal = |body| CafleetError::App(format!("cafleet launch {body}"));
    if let Some(shared) = shared_server(ancestry) {
        return Err(refusal(shared_server_message(&shared)));
    }
    let backend = MuxBackend::detect(env)?;
    let pane = env_pane(backend, env).ok_or_else(|| refusal(unset_message(backend)))?;
    let server = caller_server(backend, lookup(env), runner.as_ref())?;
    let mux = available(backend, server, runner)?;
    match verify_pane(mux.mux.as_ref(), table, ancestry, &pane.pane)? {
        Verification::Verified => Ok((mux, pane.pane)),
        Verification::Refused(reason) => Err(refusal(unverified_message(&pane, &reason, &mux))),
    }
}

fn pane_variable(backend: MuxBackend) -> &'static str {
    match backend {
        MuxBackend::Tmux => "TMUX_PANE",
        MuxBackend::Herdr => "HERDR_PANE_ID",
    }
}

/// The non-empty `TMUX_PANE` / `HERDR_PANE_ID` for `backend`, or `None`.
pub(crate) fn env_pane(backend: MuxBackend, env: &HashMap<String, String>) -> Option<CallerPane> {
    let variable = pane_variable(backend);
    lookup(env)(variable).map(|pane| CallerPane { variable, pane })
}

/// Rows 2–7 for an env pane after `shared_server` returned `None`.
pub(crate) fn verify_pane(
    mux: &dyn Multiplexer,
    table: &dyn ProcessTable,
    ancestry: &Ancestry,
    pane: &str,
) -> Result<Verification, CafleetError> {
    let Some(pane_pid) = mux.pane_process(pane)? else {
        return Ok(Verification::Refused(Refusal::PaneNotFound));
    };
    if table.nested_pid_namespace()? {
        return Ok(Verification::Refused(Refusal::NestedPidNamespace));
    }
    if ancestry.entries.iter().any(|(pid, _)| *pid == pane_pid) {
        return Ok(Verification::Verified);
    }
    Ok(Verification::Refused(match &ancestry.end {
        WalkEnd::Unreadable { cause } => Refusal::ProcessUnreadable {
            cause: cause.clone(),
        },
        WalkEnd::Stopped { pid } => Refusal::WalkStopped { pid: *pid },
        WalkEnd::Complete => Refusal::PaneNotAncestor { pane_pid },
    }))
}

/// The refusal bodies shared by the launch and doctor checks.
pub(crate) fn shared_server_message(shared: &SharedServer) -> String {
    let SharedServer { label, pid } = shared;
    format!(
        "cannot verify this session's pane: a shared {label} server (pid {pid}) runs this command, so its multiplexer environment can belong to another pane; {START_LAUNCH}"
    )
}

pub(crate) fn unverified_message(
    caller: &CallerPane,
    refusal: &Refusal,
    mux: &CallerMux,
) -> String {
    let cause = match refusal {
        Refusal::PaneNotFound => format!(
            "the pane does not exist on the {} server {}",
            mux.backend.name(),
            mux.server
        ),
        Refusal::PaneNotAncestor { pane_pid } => {
            format!("the pane's process {pane_pid} is not an ancestor of this command")
        }
        Refusal::WalkStopped { pid } => {
            format!("the process ancestry stopped at pid {pid} before reaching pid 1")
        }
        Refusal::NestedPidNamespace => "this command runs in a nested PID namespace".to_owned(),
        Refusal::ProcessUnreadable { cause } => {
            format!("the process ancestry could not be read: {cause}")
        }
    };
    format!(
        "cannot verify that {}={} is this session's pane: {cause}; {START_LAUNCH}",
        caller.variable, caller.pane
    )
}

pub(crate) fn unset_message(backend: MuxBackend) -> String {
    format!(
        "cannot identify its {} pane because {} is not set; {START_LAUNCH}",
        backend.name(),
        pane_variable(backend)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::multiplexer::test_support::{FakeRunner, env};
    use crate::runtime::test_support::FixtureProcessTable;

    #[test]
    fn a_chain_longer_than_4096_entries_stops_at_the_last_recorded_pid() {
        let own = 100_000;
        let table = (0..5000).fold(FixtureProcessTable::new(own), |table, step| {
            table.process(own - step, own - step - 1, &["sh"])
        });
        let ancestry = walk(&table);
        assert_eq!(ancestry.entries.len(), 4096);
        assert_eq!(ancestry.entries[0].0, own);
        assert_eq!(ancestry.entries[4095].0, own - 4095);
        assert_eq!(ancestry.end, WalkEnd::Stopped { pid: own - 4095 });
    }

    #[test]
    fn launch_refuses_the_nearest_shared_ancestor_before_backend_detection() {
        let table = FixtureProcessTable::new(30)
            .process(30, 20, &["cafleet"])
            .process(20, 15, &["codex", "app-server"])
            .process(15, 1, &["codex", "app-server"]);
        let vars = env(&[("TMUX", "/sock,1,0"), ("HERDR_ENV", "1")]);
        let runner = FakeRunner::without_binaries();
        let Err(error) = verified_launch_pane(&vars, runner.clone(), &table, &walk(&table)) else {
            panic!("shared server accepted");
        };
        assert!(
            error
                .to_string()
                .contains("shared codex app-server server (pid 20)"),
            "{error}"
        );
        assert!(runner.run_argvs().is_empty());
    }

    #[test]
    fn launch_accepts_a_recorded_match_before_an_unreadable_parent() {
        let vars = env(&[("TMUX", "/a,b,1,0"), ("TMUX_PANE", "%3")]);
        let table = FixtureProcessTable::new(30)
            .process(30, 20, &["cafleet"])
            .process(20, 10, &["sh"])
            .unreadable(10, "denied");
        let runner = FakeRunner::with_binary("tmux");
        runner.respond(Ok("%3|20".into()));
        let (caller, pane) =
            verified_launch_pane(&vars, runner.clone(), &table, &walk(&table)).unwrap();
        assert_eq!(caller.backend, MuxBackend::Tmux);
        assert_eq!(caller.server, "/a,b");
        assert_eq!(pane, "%3");
        assert_eq!(runner.run_argvs()[0][2], "/a,b");
    }

    #[test]
    fn pane_verification_checks_presence_then_namespace_then_ancestry() {
        use Refusal::*;
        let caller = || FixtureProcessTable::new(30).process(30, 20, &["cafleet"]);
        let runner = FakeRunner::with_binary("tmux");
        let mux = MuxBackend::Tmux.for_server("/sock", runner.clone());
        let verify = |table: FixtureProcessTable, reply: &str| {
            runner.respond(Ok(reply.into()));
            verify_pane(mux.as_ref(), &table, &walk(&table), "%3")
        };
        let cases = [
            ("missing", caller().nested(), "|", PaneNotFound),
            ("nested", caller().nested(), "%3|30", NestedPidNamespace),
            ("stopped", caller(), "%3|99", WalkStopped { pid: 20 }),
            (
                "unreadable",
                caller().unreadable(20, "denied"),
                "%3|99",
                ProcessUnreadable {
                    cause: "denied".into(),
                },
            ),
            (
                "complete",
                caller().process(20, 1, &["sh"]),
                "%3|99",
                PaneNotAncestor { pane_pid: 99 },
            ),
        ];
        for (name, table, reply, reason) in cases {
            assert_eq!(
                verify(table, reply).unwrap(),
                Verification::Refused(reason),
                "{name}"
            );
        }
        let error = verify(caller().namespace_error("namespace denied"), "%3|30").unwrap_err();
        assert_eq!(error.to_string(), "namespace denied");
    }
}
