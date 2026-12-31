use crate::broker;
use crate::broker::MemberKind;
use crate::broker::MemberRecord;
use crate::broker::NewPlacement;
use crate::broker::runtime::DeliveryProjection;
use crate::broker::runtime::RunRecord;
use crate::broker::runtime::RunStatus;
use crate::broker::runtime::RunnerDiagnosticEntry;
use crate::cli::delivery::{Delivery, Source};
use crate::cli::emit;
use crate::cli::resolve_body;
use crate::cli::resolve_command_body;
use crate::coding_agent::CodingAgent;
use crate::coding_agent::SpawnProbe;
use crate::coding_agent::coding_agent;
use crate::config::Settings;
use crate::error::CafleetError;
use crate::multiplexer::Multiplexer;
use crate::multiplexer::layout::SlotChoice;
use crate::multiplexer::layout::WindowOccupancy;
use crate::multiplexer::layout::choose_slot;
use crate::multiplexer::member_pane_name;
use crate::output;
use crate::output::format_member;
use crate::output::format_member_delete;
use crate::output::format_member_detail;
use crate::output::format_member_list;
use crate::output::{MemberInput, MemberInputReceipt, MemberInputTarget};
use crate::runtime::observation::ObservationHealth;
use crate::runtime::preview::MessageDelivery;
use crate::runtime::system::SystemProbe;
use crate::time;
use clap::Args;
use clap::Subcommand;
use jiff::Timestamp;
use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;
use std::io::Write;
use std::time::Duration;

#[derive(Args)]
#[group(required = true, multiple = false)]
pub(crate) struct PromptArgs {
    /// Literal inline spawn prompt. Exactly one of
    /// PROMPT / --file / --plan.
    #[arg(value_name = "PROMPT")]
    prompt: Option<String>,
    /// UTF-8 file whose contents are the spawn prompt (`-` = stdin).
    #[arg(long, value_name = "PATH")]
    file: Option<String>,
    /// Single-use managed spawn plan.
    #[arg(long, value_name = "PLAN_ID", value_parser = clap::value_parser!(i64).range(1..),
        conflicts_with_all = ["coding_agent", "model", "effort", "permission_mode"])]
    plan: Option<i64>,
}

#[derive(Args)]
#[group(required = true, multiple = false)]
pub(crate) struct ExecBodyArgs {
    /// The command to run. Exactly one of COMMAND / --file.
    #[arg(value_name = "COMMAND")]
    command: Option<String>,
    /// UTF-8 file whose contents are the command (`-` = stdin).
    #[arg(long, value_name = "PATH")]
    file: Option<String>,
}

#[derive(Args)]
pub(crate) struct CreateArgs {
    /// The fleet the new member joins.
    #[arg(long = "fleet-id", value_name = "INT")]
    pub(super) fleet_id: i64,
    /// Display name.
    #[arg(long)]
    pub(super) name: String,
    /// Backend binary to spawn / record [default: inherits the Director's backend].
    #[arg(long = "coding-agent", value_enum)]
    pub(super) coding_agent: Option<CodingAgent>,
    /// Model passed to the backend binary.
    #[arg(long)]
    pub(super) model: Option<String>,
    /// Reasoning-effort level, validated against the resolved backend's levels.
    #[arg(long)]
    pub(super) effort: Option<String>,
    #[arg(long, value_name = "MODE", help = CodingAgent::permission_mode_help())]
    pub(super) permission_mode: Option<String>,
    #[command(flatten)]
    pub(super) body: PromptArgs,
    /// Output in JSON format.
    #[arg(long)]
    pub(super) json: bool,
}

#[derive(Subcommand)]
pub(crate) enum MemberCommand {
    /// Register a member and spawn its coding-agent pane.
    Create(CreateArgs),
    /// Tear down a member's pane (when one exists) and deregister it.
    Delete {
        /// The member to delete.
        #[arg(value_name = "MEMBER_ID")]
        member_id: i64,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
    /// Show one member's detail.
    Show {
        /// The member to show.
        #[arg(value_name = "MEMBER_ID")]
        member_id: i64,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
    /// List every active registry entry of the fleet.
    List {
        /// The fleet whose roster is listed.
        #[arg(value_name = "FLEET_ID")]
        fleet_id: i64,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
    /// Keystroke a prompt into a member's pane.
    Prompt {
        /// The target member.
        #[arg(value_name = "MEMBER_ID")]
        member_id: i64,
        /// The root Director issuing this Director-only command.
        #[arg(long = "from-member-id", value_name = "DIRECTOR_MEMBER_ID", value_parser = clap::value_parser!(i64).range(1..))]
        director_member_id: i64,
        /// Single line of text to dispatch.
        #[arg(value_name = "TEXT")]
        text: String,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
    /// Submit or queue a native shell command through the member's runner.
    #[command(
        override_usage = "cafleet member exec [OPTIONS] --from-member-id <DIRECTOR_MEMBER_ID> <MEMBER_ID> <COMMAND|--file <PATH>>"
    )]
    Exec {
        /// The target member.
        #[arg(value_name = "MEMBER_ID")]
        member_id: i64,
        /// The root Director issuing this Director-only command.
        #[arg(long = "from-member-id", value_name = "DIRECTOR_MEMBER_ID", value_parser = clap::value_parser!(i64).range(1..))]
        director_member_id: i64,
        #[command(flatten)]
        body: ExecBodyArgs,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
    /// Send an ordered vector of explicit native keys to a member pane.
    Press {
        /// The target member.
        #[arg(index = 1, value_name = "MEMBER_ID", value_parser = clap::value_parser!(i64).range(1..))]
        member_id: i64,
        /// The root Director issuing this Director-only command.
        #[arg(long = "from-member-id", value_name = "DIRECTOR_MEMBER_ID", value_parser = clap::value_parser!(i64).range(1..))]
        director_member_id: i64,
        /// One to 64 keys sent in order, with no implicit Escape or Enter.
        #[arg(index = 2, value_name = "KEY", num_args = 1..=64, required = true)]
        keys: Vec<String>,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
    /// Capture the tail of a member's pane.
    Capture {
        /// The target member.
        #[arg(value_name = "MEMBER_ID")]
        member_id: i64,
        /// Number of trailing lines to capture.
        #[arg(long, default_value_t = 20)]
        lines: i64,
        /// Output in JSON format.
        #[arg(long)]
        json: bool,
    },
}

fn require_pane(member: &MemberRecord, action: &str) -> Result<String, CafleetError> {
    member.placement.mux_pane_id.clone().ok_or_else(|| {
        CafleetError::App(format!(
            "member {} has no pane yet (pending placement) — nothing to {action}.",
            member.member_id
        ))
    })
}

pub(crate) fn prepare_input(command: &mut MemberCommand) -> Result<(), CafleetError> {
    if let MemberCommand::Exec { body, .. } = command {
        body.command = Some(resolve_command_body(
            body.command.as_deref(),
            body.file.as_deref(),
        )?);
        body.file = None;
    }
    Ok(())
}

pub(crate) fn run(
    conn: &mut Connection,
    settings: &Settings,
    command: MemberCommand,
    deadline: crate::time::Deadline,
) -> Result<(), CafleetError> {
    match command {
        MemberCommand::Create(args) => create_with_layout_wait(
            conn,
            &args,
            crate::pane_lock::LAYOUT_LOCK_WAIT,
            settings.explicit_database_url(),
        ),
        MemberCommand::Delete { member_id, json } => {
            delete(conn, settings, member_id, json, deadline)
        }
        MemberCommand::Show { member_id, json } => show(conn, settings, member_id, json),
        MemberCommand::List { fleet_id, json } => list(conn, fleet_id, json),
        MemberCommand::Prompt {
            member_id,
            director_member_id: _,
            text,
            json,
        } => dispatch_member_input(
            conn,
            settings,
            member_id,
            MemberInput::Prompt(&text),
            json,
            deadline,
        ),
        MemberCommand::Exec {
            member_id,
            director_member_id: _,
            body,
            json,
        } => {
            let command = body
                .command
                .expect("exec input was resolved before its deadline");
            dispatch_member_input(
                conn,
                settings,
                member_id,
                MemberInput::Exec(&command),
                json,
                deadline,
            )
        }
        MemberCommand::Press { .. } => unreachable!("press has a dedicated typed dispatch"),
        MemberCommand::Capture {
            member_id,
            lines,
            json,
        } => capture(conn, member_id, lines, json),
    }
}

fn choose_member_slot(
    conn: &Connection,
    mux: &dyn Multiplexer,
    fleet_id: i64,
    director: &crate::broker::Placement,
    database_url: Option<&str>,
) -> Result<SlotChoice, CafleetError> {
    let backend = crate::multiplexer::MuxBackend::parse(&director.backend)?;
    let director_pane = director
        .mux_pane_id
        .clone()
        .expect("the root Director placement records its pane");
    let director_window = director.concrete_window_id();
    let mut occupied = broker::members::concrete_occupancy(conn, fleet_id)?
        .into_iter()
        .peekable();
    let mut root = broker::members::OccupiedWindow {
        window_ordinal: 0,
        mux_window_id: director_window.to_owned(),
        mux_window_name: director
            .mux_window_name
            .clone()
            .expect("a concrete placement records its window name"),
        panes: vec![director_pane.clone()],
    };
    if let Some(window) = occupied.next_if(|window| window.window_ordinal == 0) {
        if window.mux_window_id != director_window {
            let cause = crate::multiplexer::MultiplexerError::new(
                "members of the Director window have a different registered window ID",
            );
            return Err(unreadable_window(
                conn,
                fleet_id,
                &window,
                &cause,
                database_url,
            ));
        }
        root.panes.extend(window.panes);
    }
    let director_session = director.mux_session.as_str();
    let windows = std::iter::once(root).chain(occupied).map(|window| {
        let director = (window.window_ordinal == 0).then_some(director_pane.as_str());
        let read = || {
            let layout =
                mux.window_layout(director_session, &window.mux_window_id, &window.panes)?;
            let shared = layout.shared(&window.panes)?;
            let (left, right) = if shared {
                (Vec::new(), Vec::new())
            } else {
                let columns = layout.columns(director)?;
                (
                    crate::multiplexer::layout::column_ids(&columns[0]),
                    columns.get(1).map_or_else(Vec::new, |column| {
                        crate::multiplexer::layout::column_ids(column)
                    }),
                )
            };
            Ok(WindowOccupancy {
                ordinal: window.window_ordinal,
                window_id: window.mux_window_id.clone(),
                window_name: window.mux_window_name.clone(),
                height: layout.area.height,
                left,
                right,
                director_pane: director.map(str::to_owned),
                shared,
            })
        };
        read().map_err(|cause| unreadable_window(conn, fleet_id, &window, &cause, database_url))
    });
    choose_slot(
        fleet_id,
        windows,
        broker::members::last_window_ordinal(conn, fleet_id)?,
        backend,
    )
}

fn unreadable_window(
    conn: &Connection,
    fleet_id: i64,
    window: &broker::members::OccupiedWindow,
    cause: &crate::multiplexer::MultiplexerError,
    database_url: Option<&str>,
) -> CafleetError {
    let members = match broker::members::window_member_ids(conn, fleet_id, window.window_ordinal) {
        Ok(ids) => ids
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", "),
        Err(error) => return error,
    };
    let cause = cause.to_string().lines().collect::<Vec<_>>().join(". ");
    let suffix = crate::cli::database_option(database_url);
    let recovery = if members.is_empty() {
        "Verify the Director anchor and restore the window to a supported layout, then retry."
            .into()
    } else {
        format!(
            "Restore the registered panes and supported layout or retire any manually closed member among {members} with 'cafleet member delete MEMBER_ID{suffix}', then retry."
        )
    };
    CafleetError::App(format!(
        "window {} (ordinal {}) of fleet {fleet_id} cannot be verified: {cause}. {recovery}",
        window.mux_window_name, window.window_ordinal
    ))
}

struct SlotTarget {
    pane: crate::multiplexer::PaneTarget,
    window_ordinal: i64,
    window_name: String,
    advances_window_ordinal_from: Option<i64>,
}

fn slot_target(slot: &SlotChoice, session: &str) -> SlotTarget {
    use crate::multiplexer::ColumnTarget;
    use crate::multiplexer::PaneTarget;
    match slot {
        SlotChoice::Existing { window, side } => SlotTarget {
            pane: PaneTarget::Column(ColumnTarget {
                session: session.to_owned(),
                window_id: window.window_id.clone(),
                managed_panes: window.left.iter().chain(&window.right).cloned().collect(),
                director_pane: window.director_pane.clone(),
                split: window.split(*side),
            }),
            window_ordinal: window.ordinal,
            window_name: window.window_name.clone(),
            advances_window_ordinal_from: None,
        },
        SlotChoice::NewWindow {
            ordinal,
            window_name,
        } => SlotTarget {
            pane: PaneTarget::NewWindow {
                session: session.to_owned(),
                window_name: window_name.clone(),
            },
            window_ordinal: *ordinal,
            window_name: window_name.clone(),
            advances_window_ordinal_from: Some(*ordinal - 1),
        },
    }
}

pub(crate) fn create_with_layout_wait(
    conn: &mut Connection,
    args: &CreateArgs,
    layout_wait: std::time::Duration,
    database_url: Option<&str>,
) -> Result<(), CafleetError> {
    let mut warning = None;
    let created = create_guarded(conn, args, layout_wait, database_url, &mut warning);
    if let Some(warning) = warning {
        let _ = writeln!(std::io::stderr().lock(), "{warning}");
    }
    let created = created?;
    let name = &args.name;
    let registered = created.member;
    let member_id = created.run.member_id;
    let placement_view = created.placement;
    let runtime = broker::runtime::runtime_snapshot(conn, created.started.identity.run_id)?;
    let receipt = args
        .body
        .plan
        .map(|id| crate::agent::plan::admission_receipt(conn, id, created.run.run_id))
        .transpose()?;
    emit(
        args.json,
        || {
            let mut data = json!({
                "member_id": member_id,
                "name": name,
                "registered_at": registered.registered_at,
                "placement": crate::output::json::placement(&placement_view),
                "runtime": crate::output::json::runtime_snapshot(&runtime),
            });
            if let Some(receipt) = &receipt {
                data["plan_receipt"] = receipt.clone();
            }
            data
        },
        || {
            let mut output = format!(
                "{}\n{}",
                format_member(&registered, &placement_view),
                crate::output::format_runtime_snapshot(&runtime)
            );
            if let Some(receipt) = &receipt {
                output.push_str(&format!("\nPlan receipt: {receipt}"));
            }
            output
        },
    )
}

fn create_guarded(
    conn: &mut Connection,
    args: &CreateArgs,
    layout_wait: std::time::Duration,
    explicit_database_url: Option<&str>,
    warning: &mut Option<String>,
) -> Result<crate::runtime::LaunchOutcome, CafleetError> {
    let fleet_id = args.fleet_id;
    let name = args.name.as_str();

    let fleet = if args.coding_agent.is_some() {
        broker::require_fleet(conn, fleet_id)?
    } else {
        broker::fleets::require_live_fleet(conn, fleet_id)?
    };
    if fleet.deleted_at.is_some() {
        return Err(CafleetError::App(format!("fleet {fleet_id} is deleted")));
    }
    let generic = if args.body.plan.is_some() {
        None
    } else {
        let backend = match args.coding_agent {
            Some(agent) => agent,
            None => {
                let placement = broker::director_placement(conn, fleet_id)?;
                coding_agent(&placement.coding_agent).ok_or(CafleetError::InvalidStoredValue {
                    field: "member_placements.coding_agent".into(),
                    value: placement.coding_agent,
                })?
            }
        };
        backend.validate_model(args.model.as_deref())?;
        backend.validate_effort(args.effort.as_deref())?;
        let policy = backend.resolve_policy(args.permission_mode.as_deref())?;
        let body = resolve_body(args.body.prompt.as_deref(), args.body.file.as_deref())?;
        Some((backend, policy, body))
    };
    let identity = broker::runtime::database_identity(conn)?;
    let canonical_path = identity["canonical_path"]
        .as_str()
        .expect("canonical database path");
    let prompt_database_url =
        spawn_database_url(canonical_path, &crate::config::default_database_url()?)?;

    use crate::runtime as runner;
    use std::time::Duration;
    use std::time::Instant;
    let database_url = format!(
        "sqlite:///{}",
        conn.path().expect("the registry is a file database")
    );
    let _owner = crate::pane_lock::OwnerLock::try_acquire_shared(&database_url, fleet_id)?
        .ok_or_else(|| crate::agent::fail("busy", "Director ownership is busy"))?;
    let layout = crate::pane_lock::LayoutLock::acquire_within(
        &database_url,
        fleet_id,
        crate::time::Deadline::until(Instant::now() + layout_wait),
    )?
    .ok_or_else(|| {
        CafleetError::App(format!(
            "fleet {fleet_id} pane layout remained busy for 60 seconds; member was not created."
        ))
    })?;
    let _span = crate::time::DeferTermination::begin()?;
    let _layout = layout;
    let deadline = Instant::now() + Duration::from_secs(10);

    let plan = args
        .body
        .plan
        .map(|id| crate::agent::plan::load(conn, fleet_id, id))
        .transpose()?;
    if plan.is_none() && crate::agent::handover::managed(conn, fleet_id)? {
        let actor = crate::agent::identity::authenticate(conn)?;
        if !actor.is_director() || actor.fleet_id != fleet_id {
            return Err(crate::agent::fail(
                "forbidden",
                "the current fleet Director creates members",
            ));
        }
        crate::agent::handover::check_active(conn, &actor)?;
    }
    let (backend, policy, model, effort) = if let Some(plan) = &plan {
        let policy = plan.backend.resolve_policy(None)?;
        plan.verify_mode(policy.resolved_mode())?;
        (plan.backend, policy, Some(plan.model()), plan.effort())
    } else {
        let (backend, policy, _) = generic.as_ref().expect("literal spawn has launch inputs");
        (
            *backend,
            policy.clone(),
            args.model.as_deref(),
            args.effort.as_deref(),
        )
    };
    let agent_name = backend.name();
    let director = broker::director_placement(conn, fleet_id)?;
    if director.mux_window_id.is_none() {
        return Err(CafleetError::App(
            "fleet layout is missing its Director window".into(),
        ));
    }
    let mux = crate::runtime::mux_for_placement(&director, None)?;
    let executable = backend.ensure_available(&SystemProbe, policy.resolved_mode())?;
    let slot = choose_member_slot(
        conn,
        &*mux.bounded(crate::time::Deadline::until(deadline)),
        fleet_id,
        &director,
        explicit_database_url,
    )?;
    let target = slot_target(&slot, &director.mux_session);
    let now = Instant::now();
    runner::check_deadline(now, deadline)?;
    let version_deadline = deadline.min(now + Duration::from_secs(2));
    let version = backend.probe_native_version(&executable, version_deadline);
    let native = crate::coding_agent::native_launch_identity(backend, version);
    *warning = native.warning;
    let forwarded_config = backend.forwarded_config(&|name| SystemProbe.env_var(name))?;
    let next_run: i64 = conn.query_row(
        "SELECT COALESCE((SELECT seq FROM sqlite_sequence WHERE name='member_runs'),0)+1",
        [],
        |row| row.get(0),
    )?;
    runner::RuntimePaths::for_run(&identity, next_run)?;
    let cwd = std::env::current_dir().map_err(|cause| {
        CafleetError::App(format!(
            "cannot resolve the working directory for pane spawn: {cause}"
        ))
    })?;
    let size = if cafleet_terminal::attached::is_terminal(&std::io::stdin()) {
        runner::terminal_size(&std::io::stdin())?
    } else {
        runner::TerminalSize { rows: 24, cols: 80 }
    };
    let launch_nonce = crate::runtime::system::random_hex32()
        .map_err(|cause| CafleetError::App(format!("launch nonce unavailable: {cause}")))?;
    let pending = runner::PendingMemberSpec {
        fleet_id,
        name: name.into(),
        placement: NewPlacement {
            backend: mux.name().into(),
            mux_session: director.mux_session.clone(),
            window_ordinal: target.window_ordinal,
            coding_agent: agent_name.into(),
            mux_server: director.mux_server.clone(),
            pane: None,
        },
        window_name: target.window_name,
        advances_window_ordinal_from: target.advances_window_ordinal_from,
        managed: plan
            .as_ref()
            .map(|plan| (plan, prompt_database_url.as_str())),
    };
    let run_settings = runner::RunSettings {
        database_identity_json: identity,
        creator: runner::ProcessIdentity::current()?,
        launch_nonce,
        requested_mode: policy.requested_mode().map(str::to_owned),
        resolved_mode: policy.resolved_mode().to_owned(),
        native_version: native.native_version,
    };
    let cwd_text = cwd
        .to_str()
        .ok_or_else(|| {
            CafleetError::App(format!(
                "cannot resolve the working directory for pane spawn: {} is not valid UTF-8",
                cwd.display()
            ))
        })?
        .to_owned();
    let mut host = runner::NativeLaunchHost::new(
        &*mux,
        &target.pane,
        &cwd_text,
        std::sync::Arc::new(crate::time::SystemClock),
    );
    runner::create_registered(
        conn,
        &pending,
        &run_settings,
        |conn, pending| {
            let artifacts =
                runner::RunArtifacts::create_with_deadline(conn, pending.run.run_id, deadline)?;
            let literal;
            let prompt = if let Some(prompt) = &pending.managed_prompt {
                prompt
            } else {
                let (_, _, body) = generic.as_ref().expect("literal spawn has prompt text");
                literal = spawn_prompt(&pending.run, &prompt_database_url, body);
                &literal
            };
            let argv = backend.launch_argv(
                &executable,
                prompt,
                &member_pane_name(pending.member.member_id, name),
                model,
                effort,
                &policy,
            )?;
            let spawn = runner::SpawnSpec {
                argv,
                cwd,
                environment: forwarded_config.into_iter().collect(),
                size,
            };
            Ok((artifacts, spawn))
        },
        &mut host,
        deadline,
    )
}

enum DeleteAction {
    Deregistered(&'static str),
    Close,
}

fn lock_member_deletion(
    conn: &mut Connection,
    settings: &Settings,
    member_id: i64,
    deadline: crate::time::Deadline,
) -> Result<crate::pane_lock::LockedDeletion<MemberRecord, DeleteAction>, CafleetError> {
    crate::pane_lock::lock_deletion(
        conn,
        settings,
        deadline,
        |conn| {
            let member = crate::broker::members::active_member(conn, member_id)?;
            let targets = if member.placement.mux_pane_id.is_some() {
                vec![(member_id, member.placement.clone())]
            } else {
                Vec::new()
            };
            Ok((member, targets))
        },
        |conn, snapshot| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current = crate::broker::members::active_member(&tx, member_id)?;
            if !crate::cli::fleet::member_deletion_matches(snapshot, &current) {
                return Ok(None);
            }
            if current.kind == crate::broker::MemberKind::Director {
                return Err(CafleetError::App(
                    "cannot deregister the root Director; use 'cafleet fleet delete' instead"
                        .into(),
                ));
            }
            let has_pane = current.placement.mux_pane_id.is_some();
            let action = if has_pane {
                DeleteAction::Close
            } else {
                let changed = crate::broker::members::deregister_member_rows(&tx, member_id)?;
                assert!(changed, "the revalidated member remains active");
                DeleteAction::Deregistered(crate::cli::fleet::PENDING_PANE_STATUS)
            };
            tx.commit()?;
            Ok(Some(action))
        },
        |_| {
            CafleetError::App(format!(
                "member {member_id}'s pane input remained busy for 5 seconds; member was not deleted."
            ))
        },
    )
}

fn delete(
    conn: &mut Connection,
    settings: &Settings,
    member_id: i64,
    json: bool,
    deadline: crate::time::Deadline,
) -> Result<(), CafleetError> {
    let mut locked = lock_member_deletion(conn, settings, member_id, deadline)?;
    let (pane_status, warning) = match &locked.value {
        DeleteAction::Deregistered(status) => (status.to_string(), None),
        DeleteAction::Close => {
            let mux = crate::runtime::mux_for_fleet(conn, locked.snapshot.fleet_id, None)?;
            close_member_within(
                conn,
                settings,
                member_id,
                &mut locked,
                &*mux,
                deadline,
                crate::pane_lock::LAYOUT_LOCK_WAIT,
            )?
        }
    };
    drop(locked);
    if let Some(warning) = warning {
        let _ = writeln!(std::io::stderr().lock(), "{warning}");
    }
    emit(
        json,
        || json!({"member_id":member_id, "pane_status":pane_status}),
        || format_member_delete(member_id, &pane_status),
    )
}

#[cfg(test)]
fn close_member(
    conn: &mut Connection,
    settings: &Settings,
    member_id: i64,
    locked: &mut crate::pane_lock::LockedDeletion<MemberRecord, DeleteAction>,
    mux: &dyn Multiplexer,
    deadline: crate::time::Deadline,
) -> Result<String, CafleetError> {
    close_member_within(
        conn,
        settings,
        member_id,
        locked,
        mux,
        deadline,
        crate::pane_lock::LAYOUT_LOCK_WAIT,
    )
    .map(|(status, _)| status)
}

/// Acquires the fleet layout lock within `layout_wait` after the held pane lock, then ends the
/// member under both.
fn close_member_within(
    conn: &mut Connection,
    settings: &Settings,
    member_id: i64,
    locked: &mut crate::pane_lock::LockedDeletion<MemberRecord, DeleteAction>,
    mux: &dyn Multiplexer,
    deadline: crate::time::Deadline,
    layout_wait: std::time::Duration,
) -> Result<(String, Option<String>), CafleetError> {
    assert!(
        matches!(locked.value, DeleteAction::Close),
        "pane close requires a concrete input-locked placement"
    );
    assert_eq!(locked.snapshot.member_id, member_id);
    let (layout, deadline) = crate::cli::fleet::acquire_deletion_layout(
        settings,
        locked.snapshot.fleet_id,
        deadline,
        layout_wait,
        "member",
    )?;
    let placement = locked.snapshot.placement.clone();
    let (snapshot, held) = locked.snapshot_and_pane_lock(&settings.database_url, &placement)?;
    crate::cli::fleet::end_member(
        conn,
        settings,
        snapshot,
        held,
        &layout,
        &mut crate::cli::fleet::MultiplexerDeletionHost::new(mux),
        deadline,
        &mut |_| Ok(()),
    )
}

fn show(
    conn: &Connection,
    settings: &Settings,
    member_id: i64,
    json: bool,
) -> Result<(), CafleetError> {
    let member = crate::broker::members::active_member(conn, member_id)?;
    let runtime = if let Some(snapshot) = &member.runtime {
        let diagnostics = broker::runtime::latest_runner_diagnostics(conn, snapshot.run.run_id)?;
        let probe = probe_observation(&snapshot.run, &time::SystemClock);
        Some((diagnostics, probe))
    } else {
        None
    };
    let delivery = if member.kind == MemberKind::Director {
        super::setup::director_message_delivery(conn, &member, settings)?
    } else if let (Some(snapshot), Some((_, probe))) = (&member.runtime, &runtime) {
        probe.message_delivery().map(|message| {
            Delivery::new(
                message,
                Source::Live,
                settings,
                &snapshot.run.database_identity_json,
            )
        })
    } else {
        None
    };
    emit(
        json,
        || {
            let mut value = crate::output::json::member(&member);
            if let Some((diagnostics, probe)) = &runtime {
                value["runtime"] = show_runtime(value["runtime"].take(), probe, diagnostics);
            }
            value["message_delivery"] = serde_json::json!(delivery);
            value
        },
        || {
            let mut text = format_member_detail(&member);
            if let Some((_, probe)) = &runtime {
                text.push_str(&observation_suffix(probe));
            }
            if let Some(delivery) = &delivery {
                let detail = super::setup::escape(&delivery.detail("state"));
                text.push_str(&format!("\nMessage delivery: {detail}"));
            }
            text
        },
    )
}

const OBSERVATION_PROBE_DEADLINE: Duration = Duration::from_secs(1);

pub(crate) enum ObservationProbe {
    Skipped,
    Answered(Option<ObservationHealth>, Option<MessageDelivery>),
    Failed(String),
}

impl ObservationProbe {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Skipped => "skipped",
            Self::Answered(..) => "answered",
            Self::Failed(_) => "failed",
        }
    }

    pub(super) fn message_delivery(&self) -> Option<MessageDelivery> {
        match self {
            Self::Answered(_, delivery) => *delivery,
            Self::Skipped | Self::Failed(_) => None,
        }
    }
}

#[cfg(test)]
thread_local! {
    static OBSERVATION_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn probe_observation(run: &RunRecord, clock: &dyn time::Clock) -> ObservationProbe {
    #[cfg(test)]
    OBSERVATION_PROBES.with(|count| count.set(count.get() + 1));
    if !matches!(run.status, RunStatus::Running | RunStatus::Degraded) {
        return ObservationProbe::Skipped;
    }
    match crate::runtime::probe_health(run, clock.now() + OBSERVATION_PROBE_DEADLINE, clock) {
        Ok(snapshot) => ObservationProbe::Answered(snapshot.observation, snapshot.message_delivery),
        Err(cause) => ObservationProbe::Failed(cause.message().into_owned()),
    }
}

pub(crate) fn show_runtime(
    mut runtime: Value,
    probe: &ObservationProbe,
    diagnostics: &[RunnerDiagnosticEntry],
) -> Value {
    let (observation, error) = match probe {
        ObservationProbe::Answered(Some(health), _) => (json!(health), Value::Null),
        ObservationProbe::Failed(message) => (Value::Null, json!(message)),
        ObservationProbe::Skipped | ObservationProbe::Answered(None, _) => {
            (Value::Null, Value::Null)
        }
    };
    let object = runtime
        .as_object_mut()
        .expect("a member's runtime renders as a JSON object");
    object.insert("observation_probe".into(), json!(probe.as_str()));
    object.insert("observation".into(), observation);
    object.insert("observation_error".into(), error);
    object.insert(
        "diagnostics".into(),
        diagnostics.iter().map(diagnostic_json).collect(),
    );
    runtime
}

fn diagnostic_json(entry: &RunnerDiagnosticEntry) -> Value {
    json!({"source":entry.source.as_str(),"message":entry.message,"first_at":entry.first_at,
        "last_at":entry.last_at,"count":entry.count})
}

pub(crate) fn observation_suffix(probe: &ObservationProbe) -> String {
    match probe {
        ObservationProbe::Skipped => " observation=-".to_owned(),
        ObservationProbe::Failed(_) => " observation=unavailable".to_owned(),
        ObservationProbe::Answered(None, _) => " observation=pending".to_owned(),
        ObservationProbe::Answered(Some(health), _) => format!(
            " observation={}{}{}",
            String::from(health.eligibility),
            if health.degraded { " degraded" } else { "" },
            health
                .geometry
                .filter(|geometry| geometry.below_minimum)
                .map_or_else(String::new, |geometry| format!(
                    " geometry={}x{} below_minimum",
                    geometry.rows, geometry.columns
                ))
        ),
    }
}

fn list(conn: &mut Connection, fleet_id: i64, json: bool) -> Result<(), CafleetError> {
    let members = broker::list_members(conn, fleet_id)?;
    emit(
        json,
        || {
            Value::Array(
                members
                    .iter()
                    .map(crate::output::json::member_list_entry)
                    .collect(),
            )
        },
        || format_member_list(&members),
    )
}

pub(super) fn press(
    conn: &mut Connection,
    settings: &Settings,
    member_id: i64,
    keys: &crate::multiplexer::PressKeys,
    json: bool,
    deadline: crate::time::Deadline,
) -> Result<(), CafleetError> {
    let acknowledgment = crate::runtime::press_member(
        conn,
        settings,
        member_id,
        keys,
        deadline,
        &crate::time::SystemClock,
    )?;
    emit(
        json,
        || crate::output::json::member_press(&acknowledgment),
        || crate::output::format_member_press(&acknowledgment),
    )
}

fn wrapped_delivery_refusal(
    label: &str,
    member_id: i64,
    result: &crate::runtime::SubmissionResult,
) -> String {
    use crate::runtime::SubmissionStatus;
    if result.status == SubmissionStatus::Rejected
        && result.stage == crate::runtime::SubmissionStage::ZeroBytes
    {
        let cause = result
            .reason
            .as_deref()
            .expect("a pre-write rejection has its cause");
        return format!("{label} was not dispatched to member {member_id}: {cause}");
    }
    let description = match result.status {
        SubmissionStatus::Held => "held",
        SubmissionStatus::Rejected => "rejected",
        SubmissionStatus::Uncertain => "uncertain",
        SubmissionStatus::Accepted | SubmissionStatus::Queued => {
            unreachable!("submitted and queued results are not refusals")
        }
    };
    let mut reason = format!("{label} delivery to member {member_id} is {description}");
    if let Some(detail) = &result.reason {
        reason.push_str(": ");
        reason.push_str(detail);
    }
    if let Some(method) = result
        .delivery
        .as_ref()
        .and_then(|delivery| delivery.method)
    {
        reason.push_str(&format!(" (method={})", method.as_str()));
    }
    reason
}

fn dispatch_input(
    conn: &mut Connection,
    settings: &Settings,
    member: &MemberRecord,
    text: &str,
    kind: crate::broker::runtime::InputKind,
    label: &str,
    deadline: crate::time::Deadline,
) -> Result<(Option<i64>, DeliveryProjection), CafleetError> {
    let id = member.member_id;
    let runtime = member
        .runtime
        .as_ref()
        .expect("every ordinary member records its run");
    use crate::runtime::InputContext;
    use crate::runtime::SubmissionStatus;
    use crate::runtime::SubmitInput;

    let run = &runtime.run;
    let placement = &member.placement;
    let random = crate::runtime::system::random_hex32().map_err(|cause| {
        CafleetError::App(format!("cannot generate input operation key: {cause}"))
    })?;
    let request = SubmitInput {
        operation_key: format!("{}:{}:{random}", kind.as_str(), run.run_id),
        input_kind: kind,
        literal: text.into(),
    };
    let result =
        crate::runtime::submit_wrapped_input(conn, settings, run, placement, &request, deadline)
            .map_err(CafleetError::from)?;
    if !matches!(
        result.status,
        SubmissionStatus::Accepted | SubmissionStatus::Queued
    ) {
        return Err(InputContext {
            run_id: Some(run.run_id),
            interaction_id: runtime.current_interaction_id,
            input_id: result.input_id,
            operation_key: Some(request.operation_key),
        }
        .failure(CafleetError::App(wrapped_delivery_refusal(
            label, id, &result,
        )))
        .into());
    }
    let delivery = result
        .delivery
        .expect("validated submission replies carry their delivery");
    Ok((result.input_id, delivery))
}

fn dispatch_member_input(
    conn: &mut Connection,
    settings: &Settings,
    member_id: i64,
    input: MemberInput<'_>,
    json: bool,
    deadline: crate::time::Deadline,
) -> Result<(), CafleetError> {
    use crate::broker::runtime::InputKind;
    let (literal, kind, director_refusal) = match input {
        MemberInput::Prompt(text) => {
            if !crate::pane_lock::valid_input(text) {
                return Err(CafleetError::Usage(
                    "text must be one non-empty line without control characters.".into(),
                ));
            }
            (
                text,
                InputKind::Prompt,
                "cannot prompt the Director's own pane",
            )
        }
        MemberInput::Exec(command) => (
            command,
            InputKind::Exec,
            "cannot exec in the Director's own pane",
        ),
    };
    let member = crate::db::with_database_budget(conn, deadline, |conn| {
        crate::broker::members::active_member(conn, member_id)
    })?;
    if member.kind == MemberKind::Director {
        return Err(CafleetError::App(director_refusal.into()));
    }
    let pane = require_pane(&member, kind.as_str())?;
    let target = match input {
        MemberInput::Prompt(_) => MemberInputTarget::Prompt { name: &member.name },
        MemberInput::Exec(_) => MemberInputTarget::Exec {
            coding_agent: &member.placement.coding_agent,
        },
    };
    let (input_id, delivery) = dispatch_input(
        conn,
        settings,
        &member,
        literal,
        kind,
        target.label(),
        deadline,
    )?;
    let receipt = MemberInputReceipt {
        member_id,
        pane_id: &pane,
        target,
        input_id,
        delivery: &delivery,
    };
    emit(
        json,
        || output::json::member_input(&receipt),
        || output::format_member_input(&receipt, settings.explicit_database_url()),
    )
}

fn capture(
    conn: &mut Connection,
    member_id: i64,
    lines: i64,
    json: bool,
) -> Result<(), CafleetError> {
    let member = crate::broker::members::active_member(conn, member_id)?;
    let pane_id = require_pane(&member, "capture")?;
    let mux = crate::runtime::mux_for_fleet(conn, member.fleet_id, None)?;
    let raw = mux
        .capture_pane(&pane_id, lines)
        .map_err(|e| CafleetError::App(format!("capture failed: {e}")))?;
    let capture = MemberCapture {
        member_id,
        pane_id,
        lines,
        raw,
    };
    write_member_capture(&mut std::io::stdout(), capture, json, Timestamp::now)
}

const DEFAULT_DATABASE: &str = "default";

fn spawn_database_url(canonical_path: &str, default_url: &str) -> Result<String, CafleetError> {
    let Some(url) = crate::config::non_default_database_url(canonical_path, default_url)? else {
        return Ok(DEFAULT_DATABASE.to_owned());
    };
    if url.contains(['\r', '\n']) {
        return Err(CafleetError::App(
            "the member startup database URL must fit on one line".into(),
        ));
    }
    Ok(url)
}

pub(crate) fn spawn_prompt(
    run: &broker::runtime::RunRecord,
    database_url: &str,
    body: &str,
) -> String {
    let director_id = run.director_member_id;
    let member_id = run.member_id;
    let mut ready = format!(
        "READY COMMAND: cafleet message send --from-member-id {member_id} --to-member-id {director_id} \"ready\""
    );
    if database_url != DEFAULT_DATABASE {
        let quoted = database_url.replace('\'', "'\\''");
        ready.push_str(&format!(" --database-url '{quoted}'"));
    }
    spawn_prompt_with_ready(run, database_url, &ready, body)
}

pub(crate) fn spawn_prompt_with_ready(
    run: &broker::runtime::RunRecord,
    database_url: &str,
    ready: &str,
    body: &str,
) -> String {
    let fleet_id = run.fleet_id;
    let director_id = run.director_member_id;
    let member_id = run.member_id;
    let backend = &run.backend;
    format!(
        "FLEET ID: {fleet_id}\nDIRECTOR MEMBER ID: {director_id}\nYOUR MEMBER ID: {member_id}\n\
         CODING AGENT: {backend}\nDATABASE URL: {database_url}\n{ready}\n\n{body}"
    )
}

struct MemberCapture {
    member_id: i64,
    pane_id: String,
    lines: i64,
    raw: String,
}

fn write_member_capture(
    out: &mut dyn Write,
    capture: MemberCapture,
    json: bool,
    now: impl FnOnce() -> Timestamp,
) -> Result<(), CafleetError> {
    let captured_at = json.then(now);
    let content = output::strip_ansi(&capture.raw);
    let result = if let Some(timestamp) = captured_at {
        let value = output::json::member_capture(
            capture.member_id,
            &capture.pane_id,
            capture.lines,
            &content,
            &time::format_utc(timestamp),
        );
        writeln!(out, "{}", output::format_json(&value))
    } else {
        out.write_all(content.as_bytes())
    };
    crate::cli::output_result(result.and_then(|()| out.flush()))
}

#[cfg(test)]
mod tests {
    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::broker::members::test_support::{register, register_in_slot};
    use crate::broker::runtime as storage;
    use crate::broker::runtime::test_support::Fixture;
    use crate::cli::Command;
    use crate::cli::member::*;
    use crate::cli::test_support::{
        expected_recovery, isolated_cli_args, isolated_cli_with, parse_cli,
    };
    use crate::db::test_support::{initialized_file_conn, table_snapshot};
    use crate::multiplexer::{CommandRunner, RunError, TmuxMultiplexer};
    use crate::pane_lock::{LayoutLock, PaneLock};
    use crate::runtime::service::test_support::input_service::*;
    use crate::time::Deadline;
    use std::cell::Cell;
    use std::io;
    use std::rc::Rc;
    use std::time::Instant;

    fn settings(conn: &Connection) -> Settings {
        Settings::for_database(std::path::Path::new(conn.path().unwrap()))
    }

    fn recovery_selector(conn: &Connection) -> Settings {
        let path = std::path::Path::new(conn.path().unwrap());
        let alias = path.with_file_name("O'Brien\\team\r\nregistry.db");
        std::os::unix::fs::symlink(path, &alias).unwrap();
        Settings::for_database(&alias)
    }

    fn recovery_command<'a>(output: &'a str, base: &str, end: &str) -> &'a str {
        let expected = format!("{base} --database-url ");
        let offset = output
            .find(&expected)
            .unwrap_or_else(|| panic!("{expected}: {output}"));
        let (command, _) = output[offset..]
            .split_once(end)
            .expect("recovery command terminator");
        assert!(!command.contains(['\r', '\n']), "{command:?}");
        command
    }

    fn recovery_args(output: &str, base: &str, end: &str, settings: &Settings) -> Vec<String> {
        let command = recovery_command(output, base, end);
        let args = std::process::Command::new("/bin/bash")
            .args(["-c", &format!(r#"set -- {command}; printf '%s\000' "$@""#)])
            .output()
            .unwrap();
        assert!(args.status.success(), "{command}");
        let words: Vec<_> = String::from_utf8(args.stdout)
            .unwrap()
            .split_terminator('\0')
            .map(str::to_owned)
            .collect();
        let expected: Vec<_> = base
            .split_whitespace()
            .chain(["--database-url", &settings.database_url])
            .collect();
        assert_eq!(words, expected, "{command}");
        words
    }

    #[test]
    fn unreadable_window_delete_hint_targets_the_explicit_registry_with_overlapping_ids() {
        let (_dir, mut conn, _, fleet, _, _) = fixture(Some("%9"));
        let (_other_dir, mut other, _, other_fleet, _, _) = fixture(Some("%9"));
        let add_overflow = |conn: &mut Connection, fleet| {
            conn.execute(
                "UPDATE fleets SET last_window_ordinal=1 WHERE fleet_id=?1",
                [fleet],
            )
            .unwrap();
            register_in_slot(conn, fleet, "overflow", 1, Some(("@7", "overflow", "%10")))
        };
        let worker = add_overflow(&mut conn, fleet);
        let other_worker = add_overflow(&mut other, other_fleet);
        assert_eq!((fleet, worker), (other_fleet, other_worker));
        let explicit = recovery_selector(&conn);
        let argv = [
            "member",
            "create",
            &format!("--fleet-id={fleet}"),
            "--name=next",
            "Read the assigned role.",
        ];
        let tmux = r#"case " $* " in
  *' list-panes -t @1 '*) printf '%%0|0|0|120|25|25\n' ;;
  *' display-message -p -t %0 '*) printf 'main|@1|%%0\n' ;;
  *) exit 2 ;;
esac"#;
        let (output, _) = isolated_cli_with(
            &explicit,
            &argv,
            &[("tmux", tmux), ("claude", "exit 0")],
            &[],
        );
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        let words = recovery_args(
            &stderr,
            "cafleet member delete MEMBER_ID",
            "', then retry",
            &explicit,
        );
        let worker = worker.to_string();
        let tmux = r#"case " $* " in
  *' display-message -p -t %10 '*) printf 'main|@7|%%10\n' ;;
  *' kill-pane '*) exit 0 ;;
  *' list-panes -t @7 '*) printf "can't find window: @7\n" >&2; exit 1 ;;
  *) exit 2 ;;
esac"#;
        let (output, _) = isolated_cli_with(
            &Settings::new(Some(words[5].clone())).unwrap(),
            &[&words[1], &words[2], &worker],
            &[("tmux", tmux)],
            &[],
        );
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let worker = worker.parse().unwrap();
        assert!(broker::get_member(&conn, worker, fleet).unwrap().is_none());
        assert!(broker::get_member(&other, worker, fleet).unwrap().is_some());
    }

    #[test]
    fn member_create_renders_identity_and_database_into_the_prompt_and_the_runner_argv() {
        member_startup_header(false);
        member_startup_header(true);
    }

    fn member_startup_header(default_database: bool) {
        let dir = tempfile::Builder::new()
            .prefix("cf '")
            .tempdir_in("/tmp")
            .unwrap();
        let database_path = if default_database {
            let parent = dir.path().join(".local/share/cafleet");
            std::fs::create_dir_all(&parent).unwrap();
            parent.join(format!("cafleet_{}.db", crate::cli::VERSION))
        } else {
            dir.path().join("broker.db")
        };
        let settings = Settings::for_database(&database_path);
        let mut conn = crate::db::connect(&settings.database_url).unwrap();
        crate::db::initialize(&mut conn, &settings.database_url).unwrap();
        let (fleet, director) = create_fleet_fixture(&mut conn, "member-environment");
        let config = dir.path().to_str().unwrap();
        let copy = dir.path().join("descriptor-copy.json");
        let tmux = r#"printf '%s\n' "$*" >> "$CAFLEET_TEST_PANE_LOG"
case " $* " in
  *' list-panes '*) printf '%%0|0|0|120|51|51\n' ;;
  *' display-message -p -t %0 '*) printf 'main|@1|%%0\n' ;;
  *' split-window '*)
    while [ "$1" != --descriptor ]; do shift || exit 2; done
    /bin/cp "$2" "$CAFLEET_TEST_DESCRIPTOR_COPY"
    exit 1 ;;
esac"#;
        let create =
            format!("member create --fleet-id={fleet} --name=worker --model=sonnet --effort=high");
        let body = "  雪 {member_id} {\"state\":\"ready\"}\n\n";
        let body_path = dir.path().join("body.txt");
        std::fs::write(&body_path, body).unwrap();
        let launch = || {
            let mut args = Vec::new();
            if !default_database {
                args.extend(["--database-url", settings.database_url.as_str()]);
            }
            args.extend(create.split_whitespace());
            if default_database {
                args.push(body);
            } else {
                args.extend(["--file", body_path.to_str().unwrap()]);
            }
            let (output, calls) = isolated_cli_args(
                &args,
                &[("tmux", tmux), ("claude", "exit 0")],
                &[
                    ("HOME", config),
                    ("TMUX_PANE", "%0"),
                    ("CLAUDE_CONFIG_DIR", config),
                    ("CAFLEET_TEST_DESCRIPTOR_COPY", copy.to_str().unwrap()),
                ],
            );
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.code(), Some(1), "{stderr}");
            (stderr, calls)
        };
        let (error, calls) = launch();
        assert!(
            error.contains("native version unavailable for claude"),
            "{error}"
        );
        assert!(error.contains("runner pane spawn failed"), "{error}");
        let path = std::fs::canonicalize(conn.path().unwrap()).unwrap();
        let url = format!("sqlite:///{}", path.display());
        assert!(
            calls
                .lines()
                .any(|s| s.contains(" split-window ") && s.contains(" __member-run --descriptor "))
        );
        let descriptor: crate::runtime::LaunchDescriptor =
            serde_json::from_slice(&std::fs::read(copy).unwrap()).unwrap();
        let id = descriptor.identity.member_id;
        let argv = descriptor.spawn.argv;
        let name = format!("{id} - worker");
        let prompt = argv.last().unwrap();
        let (header, actual_body) = prompt.split_once("\n\n").unwrap();
        assert_eq!(actual_body.as_bytes(), body.as_bytes());
        let ready = format!(
            "cafleet message send --from-member-id {id} --to-member-id {director} \"ready\""
        );
        let quoted_url = url.replace('\'', "'\\''");
        let (database_line, command_line) = if default_database {
            ("default", ready)
        } else {
            (
                url.as_str(),
                format!("{ready} --database-url '{quoted_url}'"),
            )
        };
        assert_eq!(
            header,
            format!(
                "FLEET ID: {fleet}\nDIRECTOR MEMBER ID: {director}\nYOUR MEMBER ID: {id}\nCODING AGENT: claude\nDATABASE URL: {database_line}\nREADY COMMAND: {command_line}"
            )
        );
        let command = header
            .lines()
            .last()
            .unwrap()
            .strip_prefix("READY COMMAND: ")
            .unwrap();
        let expanded = std::process::Command::new("/bin/bash")
            .args(["-c", &format!(r#"set -- {command}; printf '%s\000' "$@""#)])
            .output()
            .unwrap();
        assert!(expanded.status.success(), "{command}");
        let expanded = String::from_utf8(expanded.stdout).unwrap();
        let words: Vec<_> = expanded.split_terminator('\0').collect();
        if default_database {
            assert_eq!(words.last(), Some(&"ready"));
        } else {
            assert_eq!(&words[words.len() - 2..], ["--database-url", &url]);
        }
        assert!(matches!(
            parse_cli(&words[1..]).unwrap(),
            Command::Message(_)
        ));
        let suffix = [
            "--name", &name, "--model", "sonnet", "--effort", "high", prompt,
        ];
        assert_eq!(&argv[argv.len() - suffix.len()..], suffix);
        assert_eq!(
            descriptor.spawn.environment,
            [("CLAUDE_CONFIG_DIR".into(), config.into())]
        );
    }

    #[test]
    fn member_create_rejects_line_breaks_in_a_non_default_database_path() {
        let dir = crate::runtime::test_support::short_tempdir();
        for basename in ["fleet\nname.db", "fleet\rname.db"] {
            let settings = Settings::for_database(&dir.path().join(basename));
            let mut conn = crate::db::connect(&settings.database_url).unwrap();
            crate::db::initialize(&mut conn, &settings.database_url).unwrap();
            let (fleet, _) = create_fleet_fixture(&mut conn, "newline-path");
            let before = table_snapshot(&conn, |_| true);
            let args = [
                "member",
                "create",
                &format!("--fleet-id={fleet}"),
                "--name=worker",
                "literal body",
            ];
            let (output, calls) = isolated_cli_with(
                &settings,
                &args,
                &[
                    ("claude", "echo 2.1.350"),
                    (
                        "tmux",
                        r#"case " $* " in
  *' list-panes '*) printf '%%0|0|0|120|51|51\n' ;;
  *) exit 2 ;;
esac"#,
                    ),
                ],
                &[],
            );
            let diagnostic = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.code(), Some(1), "{diagnostic}");
            assert!(diagnostic.contains("database URL"), "{diagnostic}");
            assert!(!calls.contains("split-window"));
            assert_eq!(table_snapshot(&conn, |_| true), before);
        }
    }

    #[test]
    fn creation_releases_layout_ownership_before_a_blocked_native_warning() {
        for starts in [false, true] {
            creation_output(starts, CreationOutput::BlockedWarning);
        }
    }

    #[test]
    fn creation_releases_layout_ownership_before_writing_blocked_stdout() {
        creation_output(true, CreationOutput::BlockedResult);
    }

    #[test]
    fn creation_succeeds_when_native_warning_stderr_is_closed() {
        creation_output(true, CreationOutput::ClosedWarning);
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum CreationOutput {
        BlockedWarning,
        BlockedResult,
        ClosedWarning,
    }

    #[test]
    #[ignore = "owned runner subprocess for member creation"]
    fn creation_warning_runner_child() {
        let descriptor = std::env::var_os("CAFLEET_TEST_CREATE_DESCRIPTOR").unwrap();
        let url = std::env::var("CAFLEET_TEST_CREATE_DATABASE").unwrap();
        let settings = Settings::new(Some(url)).unwrap();
        let result = crate::runtime::run(&settings, std::path::Path::new(&descriptor));
        std::process::exit(result.unwrap());
    }

    fn creation_output(starts: bool, gate: CreationOutput) {
        use crate::coding_agent::test_support::executable_stub;
        use crate::runtime::service::test_support::{full_stderr, pty_files};
        use crate::runtime::system::test_support::TestChild;
        use std::io::Read;
        use std::os::fd::OwnedFd;
        use std::os::unix::net::UnixStream;
        use std::process::{Command as Process, Stdio};

        let dir = crate::runtime::test_support::short_tempdir();
        let mut conn = initialized_file_conn(&dir);
        let (fleet, _) = create_fleet_fixture(&mut conn, "member-warning");
        let settings = settings(&conn);
        let probe = dir.path().join("version-probed");
        let proceed = dir.path().join("allow-version-to-return");
        let descriptor_path = dir.path().join("descriptor-path");
        let runner_error = dir.path().join("runner-error");
        executable_stub(
            dir.path(),
            "tmux",
            r#"case " $* " in
  *' display-message -p -t %0 '*) printf 'main|@1|%%0\n' ;;
  *' display-message -p -t %9 '*) printf 'main|@1|%%9\n' ;;
  *' split-window '*)
    test "$CAFLEET_TEST_SPAWN_FAIL" != 1 || exit 2
    while [ "$1" != --descriptor ]; do shift || exit 2; done
    printf '%s\n' "$2" > "$CAFLEET_TEST_CREATE_PATH"
    printf '%%9\n' ;;
  *' select-pane '*) ;;
  *' list-panes '*)
    if [ -s "$CAFLEET_TEST_CREATE_PATH" ]; then
      printf '%%0|0|0|60|51|51\n%%9|61|0|59|51|51\n'
    else
      printf '%%0|0|0|120|51|51\n'
    fi ;;
  *) exit 2 ;;
esac"#,
        );
        executable_stub(
            dir.path(),
            "claude",
            r#"if [ "$1" = --version ]; then
  : > "$CAFLEET_TEST_VERSION_PROBE"
  if [ -n "$CAFLEET_TEST_VERSION_GATE" ]; then
    while [ ! -e "$CAFLEET_TEST_VERSION_GATE" ]; do /bin/sleep 0.01; done
  fi
  exit 1
fi
exec /bin/sleep 8"#,
        );
        let (mut stderr, stderr_child, mut filled) = full_stderr();
        stderr
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        if gate == CreationOutput::BlockedResult {
            stderr.read_exact(&mut vec![0; filled]).unwrap();
            filled = 0;
        }
        let mut stderr = Some(stderr);
        if gate == CreationOutput::ClosedWarning {
            drop(stderr.take());
        }
        let mut stdout_gate = None;
        let stdout_child = if gate == CreationOutput::BlockedResult {
            let (reader, writer) = UnixStream::pair().unwrap();
            reader
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let child_writer = writer.try_clone().unwrap();
            stdout_gate = Some((reader, Some(writer), 0));
            Stdio::from(OwnedFd::from(child_writer))
        } else {
            Stdio::piped()
        };
        let argv = [
            "--database-url",
            &settings.database_url,
            "member",
            "create",
            &format!("--fleet-id={fleet}"),
            "--name=worker",
            "--json",
            "Preserve this literal {body}.",
        ];
        let mut command = Process::new(std::env::current_exe().unwrap());
        command.env_clear();
        if gate == CreationOutput::BlockedResult {
            command.env("CAFLEET_TEST_VERSION_GATE", &proceed);
        }
        let mut child = TestChild::new(
            command
                .args([
                    "--exact",
                    crate::cli::tests::isolated_cli_child_path(),
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("HOME", dir.path())
                .env("PATH", dir.path())
                .env("CAFLEET_TEST_VERSION_PROBE", &probe)
                .env("CAFLEET_TEST_SPAWN_FAIL", if starts { "0" } else { "1" })
                .env("CAFLEET_TEST_CREATE_PATH", &descriptor_path)
                .env(
                    "CAFLEET_TEST_ISOLATED_CLI",
                    serde_json::to_string(&argv).unwrap(),
                )
                .stdin(Stdio::null())
                .stdout(stdout_child)
                .stderr(stderr_child)
                .spawn()
                .unwrap(),
        );
        drop(command);
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut runner = None;
        let mut layout = None;
        let marker = format!("{}\n", crate::cli::test_support::CLI_START);
        while Instant::now() < deadline && child.try_wait().unwrap().is_none() {
            if probe.exists()
                && let Some((reader, writer, filled)) = &mut stdout_gate
                && let Some(mut writer) = writer.take()
            {
                assert!(
                    LayoutLock::try_acquire(&settings.database_url, fleet)
                        .unwrap()
                        .is_none()
                );
                let mut prefix = Vec::new();
                while !prefix.ends_with(marker.as_bytes()) {
                    let mut byte = [0];
                    reader.read_exact(&mut byte).unwrap();
                    prefix.push(byte[0]);
                    assert!(prefix.len() < 4096, "isolated CLI startup marker");
                }
                writer.set_nonblocking(true).unwrap();
                loop {
                    match writer.write(&[b'x'; 4096]) {
                        Ok(count) => {
                            assert!(count > 0);
                            *filled += count;
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                        Err(error) => panic!("fill creation output: {error}"),
                    }
                }
                assert!(*filled > 0);
                writer.set_nonblocking(false).unwrap();
                std::fs::write(&proceed, []).unwrap();
            }
            if starts && runner.is_none() && descriptor_path.exists() {
                let descriptor = std::fs::read_to_string(&descriptor_path).unwrap();
                if let Some(descriptor) = descriptor.strip_suffix('\n') {
                    let (master, slave) = pty_files(24, 80);
                    runner = Some((
                        TestChild::new(
                            Process::new(std::env::current_exe().unwrap())
                                .args([
                                    "--exact",
                                    test_path!(creation_warning_runner_child),
                                    "--ignored",
                                    "--nocapture",
                                ])
                                .env("CAFLEET_TEST_CREATE_DESCRIPTOR", descriptor)
                                .env("CAFLEET_TEST_CREATE_DATABASE", &settings.database_url)
                                .stdin(Stdio::from(slave.try_clone().unwrap()))
                                .stdout(Stdio::from(slave))
                                .stderr(Stdio::from(std::fs::File::create(&runner_error).unwrap()))
                                .spawn()
                                .unwrap(),
                        ),
                        master,
                    ));
                }
            }
            if probe.exists() {
                layout = LayoutLock::try_acquire(&settings.database_url, fleet).unwrap();
                if layout.is_some() {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let still_running = match gate {
            CreationOutput::BlockedWarning => child.try_wait().unwrap().is_none(),
            CreationOutput::BlockedResult => child
                .poll_until(Instant::now() + Duration::from_millis(100))
                .unwrap()
                .is_none(),
            CreationOutput::ClosedWarning => false,
        };
        let running = starts.then(|| storage::get_run(&conn, 1).unwrap());
        let mut stdout = String::new();
        if let Some((reader, _, filled)) = &mut stdout_gate {
            reader.read_exact(&mut vec![0; *filled]).unwrap();
            stdout.push_str(&marker);
        }
        if let Some(stderr) = &mut stderr {
            stderr.read_exact(&mut vec![0; filled]).unwrap();
        }
        let status = child
            .poll_until(Instant::now() + Duration::from_secs(2))
            .unwrap()
            .unwrap_or_else(|| {
                let runner_error = std::fs::read_to_string(&runner_error).ok();
                panic!("{gate:?}: creation command still running after output drained, run={running:?}, layout={}, runner stderr={runner_error:?}", layout.is_some())
            });
        let mut diagnostic = String::new();
        if let Some(stderr) = &mut stderr {
            stderr.read_to_string(&mut diagnostic).unwrap();
        }
        if let Some((mut reader, _, _)) = stdout_gate {
            reader.read_to_string(&mut stdout).unwrap();
        } else {
            let mut reader = child.stdout.take().unwrap();
            reader.read_to_string(&mut stdout).unwrap();
        }
        if gate != CreationOutput::ClosedWarning {
            assert!(
                layout.is_some() && still_running,
                "{gate:?}, starts={starts}: layout remained locked: {diagnostic}"
            );
        }
        let (_, output) = stdout.split_once(&marker).unwrap();
        let lines: Vec<_> = diagnostic.lines().collect();
        if gate == CreationOutput::ClosedWarning {
            assert!(lines.is_empty());
        } else {
            let (warning, remaining) = lines.split_first().expect("native version warning");
            assert!(
                warning.contains("native version unavailable for claude"),
                "{diagnostic}"
            );
            if starts {
                assert!(remaining.is_empty(), "{diagnostic}");
            } else {
                assert!(
                    remaining[0].contains("runner pane spawn failed"),
                    "{diagnostic}"
                );
                assert!(
                    remaining
                        .iter()
                        .any(|line| line.contains("pane cleanup unconfirmed")),
                    "{diagnostic}"
                );
            }
        }
        if let Some(run) = running {
            assert_eq!(status.code(), Some(0), "{diagnostic}");
            assert_eq!(run.status, storage::RunStatus::Running);
            let descriptor = std::fs::read_to_string(descriptor_path).unwrap();
            assert!(!std::path::Path::new(descriptor.trim_end()).exists());
            let created: Value = serde_json::from_str(output).unwrap();
            assert_eq!(created["member_id"], run.member_id);
            assert!(
                broker::get_member(&conn, run.member_id, fleet)
                    .unwrap()
                    .is_some()
            );
            let (mut runner, _master) = runner.unwrap();
            let until = Instant::now() + Duration::from_secs(5);
            crate::runtime::request_shutdown(&mut conn, &run, until, &crate::time::SystemClock)
                .unwrap();
            assert!(runner.poll_until(until).unwrap().is_some());
        } else {
            assert_eq!(status.code(), Some(1), "{diagnostic}");
            assert!(output.is_empty(), "{output}");
            let active_workers: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM members WHERE fleet_id=?1 AND name='worker' AND status!='deregistered'",
                    [fleet],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(active_workers, 0);
        }
    }

    #[test]
    fn managed_member_create_accepts_a_plan_as_its_only_launch_source() {
        let base = ["member", "create", "--fleet-id=1", "--name=w"];
        let cases: [(&str, &[&str], bool); 9] = [
            ("plan alone", &["--plan=7"], true),
            ("positive plan ID required", &["--plan=0"], false),
            (
                "inline prompt excluded",
                &["--plan=7", "literal prompt"],
                false,
            ),
            ("file prompt excluded", &["--plan=7", "--file=-"], false),
            (
                "backend override excluded",
                &["--plan=7", "--coding-agent=codex"],
                false,
            ),
            (
                "model override excluded",
                &["--plan=7", "--model=gpt-custom"],
                false,
            ),
            (
                "effort override excluded",
                &["--plan=7", "--effort=high"],
                false,
            ),
            (
                "permission override excluded",
                &["--plan=7", "--permission-mode=on-request"],
                false,
            ),
            (
                "literal path retains overrides",
                &[
                    "--coding-agent=codex",
                    "--model=gpt-custom",
                    "--effort=high",
                    "literal prompt",
                ],
                true,
            ),
        ];
        for (name, tail, accepted) in cases {
            let args = [&base[..], tail].concat();
            assert_eq!(parse_cli(&args).is_ok(), accepted, "{name}: {args:?}");
        }
    }

    #[test]
    fn member_create_validates_fleet_options_and_body_before_layout() {
        let dir = crate::runtime::test_support::short_tempdir();
        let mut conn = initialized_file_conn(&dir);
        let (fleet, _) = create_fleet_fixture(&mut conn, "validation");
        let fleet_arg = format!("--fleet-id={fleet}");
        let base = ["member", "create", &fleet_arg, "--name=w"];
        assert!(parse_cli(&base).is_err());
        let mut both_sources = base.to_vec();
        both_sources.extend(["inline body", "--file", "-"]);
        assert!(parse_cli(&both_sources).is_err());
        let url = settings(&conn).database_url;
        let _held = LayoutLock::try_acquire(&url, fleet).unwrap().unwrap();
        let before = table_snapshot(&conn, |_| true);
        let wait = Duration::from_millis(50);
        for (id, effort, mode, body, code, reason) in [
            (999, "bad", "bad", " ", 1, "fleet '999' not found"),
            (fleet, "bad", "bad", " ", 2, "--effort for"),
            (fleet, "high", "bad", " ", 2, "--permission-mode for"),
            (fleet, "high", "default", " ", 2, "text may not be empty"),
            (fleet, "high", "default", "{oops", 1, "layout remained busy"),
        ] {
            let cmd = format!(
                "member create --fleet-id={id} --name=w --effort={effort} --permission-mode={mode}"
            );
            let mut args = cmd.split_whitespace().collect::<Vec<_>>();
            args.push(body);
            let Command::Member(MemberCommand::Create(create)) = parse_cli(&args).unwrap() else {
                panic!("expected member create")
            };
            let err = create_with_layout_wait(&mut conn, &create, wait, None).unwrap_err();
            assert_eq!(err.exit_code(), code, "{reason}: {err}");
            assert!(err.message().contains(reason), "{reason}: {err}");
            assert_eq!(table_snapshot(&conn, |_| true), before, "{reason}");
            assert!(!dir.path().join(".cafleet-runs").exists(), "{reason}");
        }
    }

    fn cli(conn: &Connection, args: &[&str], exit: i32) -> (String, String) {
        cli_at(&settings(conn), args, exit)
    }

    fn cli_at(settings: &Settings, args: &[&str], exit: i32) -> (String, String) {
        let (out, _) = isolated_cli_with(settings, args, &[], &[]);
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(exit), "{args:?}: {stderr}");
        if exit == 0 {
            assert!(stderr.is_empty(), "{stderr}");
        }
        (String::from_utf8(out.stdout).unwrap(), stderr)
    }

    #[test]
    fn member_list_reads_active_and_pending_placements_without_message_activity() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let (fleet, director) = create_fleet_fixture(&mut conn, "roster");
        let worker = register(&mut conn, fleet, "worker", Some("%2"));
        let pending = register(&mut conn, fleet, "pending", None);
        let inactive = register(&mut conn, fleet, "inactive", None);
        assert!(broker::members::test_support::deregister_member(&mut conn, inactive).unwrap());
        conn.execute_batch("DROP TABLE messages").unwrap();

        let id = fleet.to_string();
        let args = ["member", "list", &id];
        let stdout = cli(&conn, &args, 0).0;
        assert_eq!(
            stdout,
            format!(
                "3 members:\n  member_id  name           kind      backend   window         pane_id\n  {director:<9}  {director_name:<13}  director  claude    main           %0\n  {worker:<9}  worker         member    claude    main           %2\n  {pending:<9}  pending        member    claude    (pending)      (pending)\n",
                director_name = broker::active_member(&conn, director).unwrap().name,
            ),
        );

        let stdout = cli(&conn, &[&args[..], &["--json"]].concat(), 0).0;
        let rows: Vec<Value> = serde_json::from_str(&stdout).unwrap();
        assert_eq!(rows.len(), 3);
        for (row, (member_id, kind)) in rows.iter().zip([
            (director, "director"),
            (worker, "member"),
            (pending, "member"),
        ]) {
            storage::test_support::assert_key_order(
                row,
                &["member_id", "name", "kind", "placement"],
            );
            assert_eq!(row["member_id"], member_id);
            assert_eq!(row["kind"], kind);
            storage::test_support::assert_key_order(
                &row["placement"],
                &[
                    "backend",
                    "mux_session",
                    "mux_window_id",
                    "mux_window_name",
                    "window_ordinal",
                    "mux_pane_id",
                    "coding_agent",
                    "created_at",
                ],
            );
        }
        assert_eq!(rows[1]["name"], "worker");
        assert_eq!(rows[1]["placement"]["mux_pane_id"], "%2");
        assert_eq!(rows[2]["name"], "pending");
        for key in ["mux_window_id", "mux_window_name", "mux_pane_id"] {
            assert_eq!(rows[2]["placement"][key], Value::Null, "{key}");
        }
    }

    fn check_key(key: &str, verb: &str, run: i64) {
        let nonce = key.strip_prefix(&format!("{verb}:{run}:")).unwrap();
        assert_eq!(nonce.len(), 64);
        assert!(nonce.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(nonce, nonce.to_ascii_lowercase());
    }

    fn input_ids(conn: &Connection, run_id: i64) -> Vec<i64> {
        conn.prepare(
            "SELECT input_id FROM member_input_operations WHERE run_id=?1 ORDER BY input_id",
        )
        .unwrap()
        .query_map([run_id], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
    }

    #[test]
    #[ignore = "owned subprocess entry for wrapped CLI termination signals"]
    fn wrapped_input_signal_child() {
        use nix::sys::pthread::pthread_kill;
        use nix::sys::signal::{SigSet, Signal};
        use std::io::Read;
        use std::os::unix::thread::JoinHandleExt;

        let args: Vec<String> =
            serde_json::from_str(&std::env::var("CAFLEET_TEST_WRAPPED_SIGNAL_ARGS").unwrap())
                .unwrap();
        let cli = std::thread::spawn(move || {
            let mut termination = SigSet::empty();
            termination.add(Signal::SIGTERM);
            termination.thread_unblock().unwrap();
            let args = args.iter().map(String::as_str).collect::<Vec<_>>();
            let result = crate::cli::test_support::run_cli(&args);
            panic!("wrapped input returned with SIGTERM pending: {result:?}");
        });
        std::io::stdin().read_exact(&mut [0]).unwrap();
        // Queue SIGTERM for the thread that owns and restores the deferral mask.
        pthread_kill(cli.as_pthread_t(), Signal::SIGTERM).unwrap();
        std::fs::write(
            std::env::var_os("CAFLEET_TEST_WRAPPED_SIGNAL_ACK").unwrap(),
            [],
        )
        .unwrap();
        cli.join().unwrap();
    }

    #[test]
    fn wrapped_prompt_and_exec_defer_sigterm_until_the_runner_reply() {
        use crate::runtime::control::test_support::{
            SilentServer, activate, health, read_fixture_request,
        };
        use crate::runtime::service::test_support::observation_services::wait_until;
        use crate::runtime::service::test_support::wire_frame;
        use crate::runtime::system::test_support::TestChild;
        use nix::sys::signal::Signal;
        use std::io::{ErrorKind, Write};
        use std::os::unix::process::ExitStatusExt;
        use std::process::{Command as Process, Stdio};

        let mut fixture = crate::runtime::test_support::Fixture::new();
        let (artifacts, _lock) = activate(&mut fixture);
        let server = SilentServer::start(&artifacts.paths.control_socket).0;
        let accept = || {
            let mut accepted = None;
            wait_until(|| match server.accept() {
                Ok((peer, _)) => {
                    accepted = Some(peer);
                    true
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => false,
                Err(error) => panic!("wrapped input control accept: {error}"),
            });
            let peer = accepted.unwrap();
            peer.set_write_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            peer
        };
        let database = settings(&fixture.conn).database_url;
        let member = fixture.run.member_id.to_string();
        let caller = format!("--from-member-id={}", fixture.run.director_member_id);
        let mut premature = Vec::new();
        for (verb, literal) in [("prompt", "ask"), ("exec", "pwd")] {
            let args = [
                "--database-url",
                &database,
                "member",
                verb,
                &member,
                &caller,
                literal,
            ];
            let signal_ack = fixture._dir.path().join(format!("{verb}-signal-ack"));
            let mut child = TestChild::new(
                Process::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        test_path!(wrapped_input_signal_child),
                        "--ignored",
                        "--nocapture",
                        "--test-threads=1",
                    ])
                    .env_clear()
                    .env("HOME", fixture._dir.path())
                    .env("CAFLEET_TEST_WRAPPED_SIGNAL_ACK", &signal_ack)
                    .env(
                        "CAFLEET_TEST_WRAPPED_SIGNAL_ARGS",
                        serde_json::to_string(&args).unwrap(),
                    )
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .spawn()
                    .unwrap(),
            );
            let mut probe = accept();
            assert_eq!(read_fixture_request(&mut probe)["kind"], "health", "{verb}");
            probe
                .write_all(&wire_frame(&json!({
                    "protocol_version":3, "result":health(&fixture.run)
                })))
                .unwrap();
            drop(probe);
            let mut submission = accept();
            let request = read_fixture_request(&mut submission);
            assert_eq!(request["kind"], format!("submit_{verb}"), "{verb}");
            assert_eq!(request["literal"], literal, "{verb}");
            assert!(child.try_wait().unwrap().is_none(), "{verb}");
            child.stdin.take().unwrap().write_all(b"t").unwrap();
            wait_until(|| signal_ack.exists() || child.try_wait().unwrap().is_some());
            if let Some(status) = child
                .poll_until(Instant::now() + Duration::from_millis(150))
                .unwrap()
            {
                premature.push((verb, status));
                continue;
            }
            submission
                .write_all(&wire_frame(&json!({
                    "protocol_version":3, "error":"controlled runner reply"
                })))
                .unwrap();
            let status = child
                .poll_until(Instant::now() + Duration::from_secs(2))
                .unwrap()
                .unwrap_or_else(|| panic!("{verb} did not terminate after the runner reply"));
            assert_eq!(
                status.signal(),
                Some(Signal::SIGTERM as i32),
                "{verb}: {status}"
            );
        }
        assert!(
            premature.is_empty(),
            "wrapped input terminated before its runner reply: {premature:?}"
        );
    }

    #[test]
    fn member_prompt_and_exec_print_durable_receipts_and_dispatch_once() {
        with_input_service(|service, outer| {
            let run = storage::get_run(&service.fixture.conn, service.fixture.run.run_id).unwrap();
            let member = run.member_id.to_string();
            let caller = format!("--from-member-id={}", run.director_member_id);
            let placement = broker::members::active_member(&service.fixture.conn, run.member_id)
                .unwrap()
                .placement;
            let pane = placement.mux_pane_id.unwrap();
            let name = broker::active_member(&service.fixture.conn, run.member_id)
                .unwrap()
                .name;
            for (kind, literal, line, json) in [
                (storage::InputKind::Prompt, "ask λ", "ask λ", true),
                (storage::InputKind::Prompt, "ask 雪", "ask 雪", false),
                (storage::InputKind::Exec, "echo λ", "! echo λ", false),
                (storage::InputKind::Exec, "echo 雪", "! echo 雪", true),
            ] {
                input_service_composer(service, outer);
                let conn = &service.fixture.conn;
                let verb = kind.as_str();
                let mut args = vec!["member", verb, &member, &caller, literal];
                if json {
                    args.push("--json");
                }
                let (out, _) = cli(conn, &args, 0);
                let id = *input_ids(conn, run.run_id).last().unwrap();
                let row = storage::get_input(conn, id).unwrap();
                assert_eq!(row.kind, kind, "{verb}");
                assert_eq!(row.state, storage::InputState::Accepted, "{verb}");
                check_key(&row.operation_key, verb, run.run_id);
                let payload = json!({"kind":verb, "literal":literal, "run_id":run.run_id});
                assert_eq!(
                    row.payload_digest,
                    crate::digest::sha256_hex(payload.to_string().as_bytes()),
                    "{verb}"
                );
                let expected = match (kind, json) {
                    (storage::InputKind::Prompt, true) => format!(
                        "{{\"member_id\":{member},\"pane_id\":\"{pane}\",\"input_id\":{id},\"delivery\":{{\"status\":\"submitted\",\"method\":\"profile\",\"reason\":null}}}}\n"
                    ),
                    (storage::InputKind::Exec, true) => format!(
                        "{{\"member_id\":{member},\"pane_id\":\"{pane}\",\"coding_agent\":\"{}\",\"input_id\":{id},\"delivery\":{{\"status\":\"submitted\",\"method\":\"profile\",\"reason\":null}}}}\n",
                        placement.coding_agent
                    ),
                    (storage::InputKind::Prompt, false) => format!(
                        "Sent prompt to member {name} ({pane}).\nDelivery: status=submitted method=profile reason=-\nInput: {id}\n"
                    ),
                    (storage::InputKind::Exec, false) => format!(
                        "Dispatched native command to member {member} ({pane}). Inspect the pane for its result.\nDelivery: status=submitted method=profile reason=-\nInput: {id}\n"
                    ),
                };
                assert_eq!(out, expected, "{verb}");
                wait_input_service_record(service, line, outer);
            }
            input_service_barrier(service, outer);
            let journal = input_service_records(service);
            let lines: Vec<_> = journal
                .iter()
                .map(|r| r["line"].as_str().unwrap())
                .collect();
            assert_eq!(
                lines,
                ["ask λ", "ask 雪", "! echo λ", "! echo 雪", "barrier"]
            );
            let conn = &service.fixture.conn;
            let show = |kind: &str, id: &str| -> Value {
                serde_json::from_str(&cli(conn, &[kind, "show", id, "--json"], 0).0).unwrap()
            };
            let runtime = &show("member", &member)["runtime"];
            assert_eq!(runtime["observation_probe"], "answered");
            let ids = input_ids(conn, run.run_id);
            assert_eq!(ids.len(), 4);
            assert_eq!(runtime["unresolved_input_ids"], json!(ids));
            let id = ids[0];
            let input = &show("input", &id.to_string())["input"];
            assert_eq!(input["input_id"], id);
            assert_eq!(input["state"], "accepted");
            assert_eq!(
                input["operation_key"],
                storage::get_input(conn, id).unwrap().operation_key
            );
        });
    }

    #[test]
    fn queued_prompt_and_exec_hints_keep_the_invocations_explicit_database_word() {
        use crate::runtime::service::test_support::ServiceScenario;
        use crate::runtime::{GateReason, InputEligibility};

        with_configured_input_service(ServiceScenario::DetectingInput, 0, |service, outer| {
            input_service_composer(service, outer);
            manual(service, format!("{FORM_LINE}\r").as_bytes(), outer);
            loop {
                if service.health().observation.unwrap().eligibility
                    == InputEligibility::Hold(GateReason::Interaction)
                {
                    break;
                }
                pause(outer);
            }
            let conn = &service.fixture.conn;
            let explicit = recovery_selector(conn);
            let run = &service.fixture.run;
            let member = run.member_id.to_string();
            let caller = format!("--from-member-id={}", run.director_member_id);
            let pane = broker::active_member(conn, run.member_id)
                .unwrap()
                .placement
                .mux_pane_id
                .unwrap();
            for (verb, literal, noun) in [
                ("prompt", "ask", "prompt"),
                ("exec", "pwd", "native command"),
            ] {
                let args = ["member", verb, &member, &caller, literal];
                let (output, _) = isolated_cli_with(&explicit, &args, &[], &[]);
                assert_eq!(output.status.code(), Some(0), "{verb}: {output:?}");
                let stdout = String::from_utf8(output.stdout).unwrap();
                let input_id = *input_ids(conn, run.run_id).last().unwrap();
                assert!(stdout.starts_with(&format!(
                    "Queued {noun} for member {member} ({pane}).\nDelivery: status=queued method=- reason=interaction_open\nInput: {input_id}\n"
                )), "{verb}: {stdout}");
                let command = format!("cafleet input show {input_id} --json");
                let words = recovery_args(&stdout, &command, " for its result.", &explicit);
                let (output, _) = isolated_cli_with(
                    &Settings::new(Some(words[6].clone())).unwrap(),
                    &[&words[1], &words[2], &words[3], &words[4]],
                    &[],
                    &[],
                );
                assert_eq!(output.status.code(), Some(0), "{verb}: {output:?}");
                let view: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(view["input"]["input_id"], input_id, "{verb}");
                assert_eq!(view["input"]["state"], "ready", "{verb}");
            }
            let args = ["member", "exec", &member, &caller, "pwd", "--json"];
            let (out, _) = cli_at(&explicit, &args, 0);
            let id = *input_ids(conn, run.run_id).last().unwrap();
            let agent = broker::active_member(conn, run.member_id)
                .unwrap()
                .placement
                .coding_agent;
            assert_eq!(
                out,
                format!(
                    "{{\"member_id\":{member},\"pane_id\":\"{pane}\",\"coding_agent\":\"{agent}\",\"input_id\":{id},\"delivery\":{{\"status\":\"queued\",\"method\":null,\"reason\":\"interaction_open\"}}}}\n"
                )
            );
        });
    }

    #[test]
    fn over_limit_exec_counts_the_prefix_and_refuses_before_reserving_or_writing() {
        use crate::coding_agent::test_support::PlainLimitCase::{Bytes, Scalars};
        use crate::runtime::service::test_support::{InputFraming, TypedInputLimit};

        for (framing, limit, size, unit, cause) in [
            (
                InputFraming::Plain,
                Bytes(3),
                8,
                "bytes",
                "the codex profile has no bracketed-paste delivery",
            ),
            (
                InputFraming::BracketedPaste,
                Scalars(3),
                4,
                "characters",
                "the native CLI has not enabled bracketed paste",
            ),
        ] {
            with_limited_input_service(TypedInputLimit { framing, limit }, |service, outer| {
                let run = &service.fixture.run;
                let conn = &service.fixture.conn;
                let member = run.member_id;
                let caller = format!("--from-member-id={}", run.director_member_id);
                let args = ["member", "exec", &member.to_string(), &caller, "ああ"];
                let (out, err) = cli(conn, &args, 1);
                assert!(out.is_empty(), "{unit}: {out}");
                let mut lines = err.lines();
                assert_eq!(
                    lines.next().unwrap(),
                    format!(
                        "Error: native command was not dispatched to member {member}: the input is {size} {unit}, above the codex plain-input limit of 3 {unit}, and {cause}"
                    ),
                    "{unit}"
                );
                let prefix = format!("run_id={} operation_key=", run.run_id);
                let value = lines.next().unwrap().strip_prefix(&prefix).unwrap();
                let key: String = serde_json::from_str(value).unwrap();
                check_key(&key, "exec", run.run_id);
                assert!(input_ids(conn, run.run_id).is_empty(), "{unit}");
                input_service_barrier(service, outer);
                let records = input_service_records(service);
                assert_eq!(records.len(), 1, "{unit}");
                assert_eq!(records[0]["line"], "barrier", "{unit}");
            });
        }
    }

    #[test]
    fn partial_refusals_preserve_status_cause_and_method() {
        use crate::runtime::{SubmissionResult, SubmissionStage, SubmissionStatus};
        for (status, description) in [
            (SubmissionStatus::Rejected, "rejected"),
            (SubmissionStatus::Uncertain, "uncertain"),
        ] {
            let result = SubmissionResult {
                status,
                input_id: Some(9),
                stage: SubmissionStage::Partial,
                output_seq: Some(4),
                reason: Some("write_failed".into()),
                delivery: Some(DeliveryProjection {
                    status: storage::DeliveryStatus::Uncertain,
                    method: Some(storage::DeliveryMethod::Profile),
                    reason: None,
                }),
            };
            assert_eq!(
                wrapped_delivery_refusal("prompt", 110, &result),
                format!(
                    "prompt delivery to member 110 is {description}: write_failed (method=profile)"
                ),
                "{description}"
            );
        }
    }

    #[test]
    fn press_preserves_keys_after_the_option_separator() {
        let command = "member press --from-member-id=7 42 -- - + ; Ctrl+A";
        let args = command.split_whitespace().collect::<Vec<_>>();
        let Command::Member(MemberCommand::Press { keys, .. }) = parse_cli(&args).unwrap() else {
            panic!("expected member press")
        };
        assert_eq!(keys, ["-", "+", ";", "Ctrl+A"]);
    }

    #[test]
    fn press_reports_the_acknowledged_target() {
        let (_dir, _conn, settings, _, director, worker) = fixture(Some("%2"));
        let tmux = r#"case " $* " in
  *' display-message -p -t %2 '*) printf '%%2|@1|main\n' ;;
  *' send-keys -t %2 Tab ') exit 0 ;;
  *) exit 2 ;;
esac"#;
        let worker = worker.to_string();
        let director = director.to_string();
        let args = ["member", "press", &worker, "--from-member-id", &director];
        for (options, expected) in [
            (
                &["--", "tAb"][..],
                format!("Acknowledged keys for member {worker} (%2).\n"),
            ),
            (
                &["--json", "--", "tAb"][..],
                format!("{{\"member_id\":{worker},\"pane_id\":\"%2\"}}\n"),
            ),
        ] {
            let (out, _) = isolated_cli_with(
                &settings,
                &[&args[..], options].concat(),
                &[("tmux", tmux)],
                &[],
            );
            assert_eq!(out.status.code(), Some(0), "{out:?}");
            assert!(out.stderr.is_empty(), "{out:?}");
            assert_eq!(out.stdout, expected.as_bytes(), "{options:?}");
        }
    }

    fn fixture(pane: Option<&str>) -> (tempfile::TempDir, Connection, Settings, i64, i64, i64) {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let settings = settings(&conn);
        let (fleet, director) = create_fleet_fixture(&mut conn, "deletion");
        let worker = register(&mut conn, fleet, "worker", pane);
        (dir, conn, settings, fleet, director, worker)
    }

    struct CloseRunner {
        check: Box<dyn Fn()>,
        calls: Cell<usize>,
        restore: Box<dyn Fn()>,
    }

    impl CommandRunner for CloseRunner {
        fn binary_exists(&self, name: &str) -> bool {
            assert_eq!(name, "tmux");
            true
        }

        fn run_for(&self, argv: &[String], _: Duration) -> Result<String, RunError> {
            self.run(argv)
        }

        fn run(&self, argv: &[String]) -> Result<String, RunError> {
            if argv[3] == "display-message" {
                return match argv[6].as_str() {
                    "%9" => Ok("main|@1|%9\n".into()),
                    "%0" => Ok("main|@1|%0\n".into()),
                    _ => panic!("unexpected pane identity read {argv:?}"),
                };
            }
            if argv[3] == "list-panes" {
                (self.restore)();
                return Ok("%0|0|0|120|51|51\n".into());
            }
            assert_eq!(&argv[3..], &["kill-pane", "-t", "%9"]);
            self.calls.set(self.calls.get() + 1);
            (self.check)();
            Ok(String::new())
        }
    }

    #[test]
    fn deletion_refuses_a_moved_native_pane_and_retires_a_missing_one() {
        let (_dir, conn, settings, fleet, _, member) = fixture(Some("%9"));
        let stored = broker::members::active_member(&conn, member)
            .unwrap()
            .placement;
        let argv = ["member", "delete", &member.to_string()];
        let moved = r#"printf '%s\n' "$*" >> "$CAFLEET_TEST_PANE_LOG"
case " $* " in
  *' display-message -p -t %9 '*) printf 'main|@8|%%9\n' ;;
  *) exit 2 ;;
esac"#;
        let (result, calls) = isolated_cli_with(&settings, &argv, &[("tmux", moved)], &[]);
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        assert!(String::from_utf8(result.stderr).unwrap().contains("@1"));
        assert!(!calls.contains("kill-pane"), "{calls}");
        assert_eq!(
            broker::members::active_member(&conn, member)
                .unwrap()
                .placement,
            stored
        );

        let missing = r#"printf '%s\n' "$*" >> "$CAFLEET_TEST_PANE_LOG"
case " $* " in
  *' display-message -p -t %9 '*) printf '||\n' ;;
  *' display-message -p -t %0 '*) printf 'main|@1|%%0\n' ;;
  *' list-panes -t @1 '*) printf '%%0|0|0|120|51|51\n' ;;
  *) exit 2 ;;
esac"#;
        let (result, calls) = isolated_cli_with(&settings, &argv, &[("tmux", missing)], &[]);
        assert_eq!(result.status.code(), Some(0), "{result:?}");
        assert!(!calls.contains("kill-pane"), "{calls}");
        assert!(broker::get_member(&conn, member, fleet).unwrap().is_none());
    }

    #[test]
    fn deletion_reloads_a_published_pending_pane_and_retains_ownership_through_completion() {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation};
        for expire_after_close in [false, true] {
            let (_dir, mut conn, settings, fleet, _, worker) = fixture(None);
            let mut publisher = Some(conn.path().unwrap().to_owned());
            conn.authorizer(Some(move |context: AuthContext<'_>| {
                if let AuthAction::Transaction { operation: TransactionOperation::Begin } = context.action
                    && let Some(path) = publisher.take()
                {
                    Connection::open(path).unwrap().execute(
                        "UPDATE member_placements SET mux_pane_id='%9', mux_window_id='@1', mux_window_name='main' WHERE member_id=?1",
                        [worker],
                    ).unwrap();
                }
                Authorization::Allow
            }))
            .unwrap();
            let deadline = if expire_after_close {
                Deadline::until(Instant::now() + Duration::from_millis(500))
            } else {
                Deadline::new()
            };
            let mut locked = lock_member_deletion(&mut conn, &settings, worker, deadline).unwrap();
            let placement = locked.snapshot.placement.clone();
            let socket = placement.mux_server.clone();
            assert_eq!(placement.mux_pane_id.as_deref(), Some("%9"));
            let url = settings.database_url.clone();
            let reader = crate::db::connect(&url).unwrap();
            let restored = Rc::new(Cell::new(false));
            let observed = restored.clone();
            let runner = Rc::new(CloseRunner {
                calls: Cell::new(0),
                restore: Box::new(move || {
                    assert!(!observed.replace(true), "one restoration per close");
                    assert!(
                        broker::get_member(&reader, worker, fleet)
                            .unwrap()
                            .is_none()
                    );
                }),
                check: Box::new(move || {
                    assert!(PaneLock::try_acquire(&url, &placement).unwrap().is_none());
                    assert!(LayoutLock::try_acquire(&url, fleet).unwrap().is_none());
                    crate::db::connect(&url)
                        .unwrap()
                        .execute_batch("BEGIN IMMEDIATE; ROLLBACK;")
                        .expect("pane close holds no SQLite writer transaction");
                    if expire_after_close {
                        std::thread::sleep(Duration::from_millis(510));
                    }
                }),
            });
            let mux = TmuxMultiplexer::for_server(runner.clone(), &socket);
            assert_eq!(
                close_member(&mut conn, &settings, worker, &mut locked, &mux, deadline).unwrap(),
                "%9 (killed)"
            );
            assert_eq!(runner.calls.get(), 1);
            assert_eq!(restored.get(), !expire_after_close);
            assert!(broker::get_member(&conn, worker, fleet).unwrap().is_none());
            let placement = locked.snapshot.placement.clone();
            let url = &settings.database_url;
            assert!(PaneLock::try_acquire(url, &placement).unwrap().is_none());
            drop(locked);
            PaneLock::acquire_released(url, &placement)
                .unwrap()
                .unwrap();
        }
    }

    #[test]
    fn irreversible_close_preserves_the_registry_error_and_releases_ownership_on_return() {
        let (_dir, mut conn, settings, fleet, _, worker) = fixture(Some("%9"));
        conn.execute_batch(
            "CREATE TRIGGER reject_deregister BEFORE UPDATE OF status ON members
             BEGIN SELECT RAISE(ABORT, 'deregister blocked'); END;",
        )
        .unwrap();
        let deadline = Deadline::new();
        let mut locked = lock_member_deletion(&mut conn, &settings, worker, deadline).unwrap();
        let runner = Rc::new(CloseRunner {
            calls: Cell::new(0),
            restore: Box::new(|| panic!("restoration requires committed deregistration")),
            check: Box::new(|| {}),
        });
        let mux =
            TmuxMultiplexer::for_server(runner.clone(), &locked.snapshot.placement.mux_server)
                .bounded(deadline);
        let error = close_member(&mut conn, &settings, worker, &mut locked, &*mux, deadline)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("was closed") && error.contains("deregister blocked"),
            "{error}"
        );
        assert_eq!(runner.calls.get(), 1);
        assert!(broker::get_member(&conn, worker, fleet).unwrap().is_some());
    }

    #[test]
    fn busy_pane_and_layout_prevent_deletion_and_preserve_the_run() {
        let mut f = Fixture::new();
        let conn = &mut f.conn;
        let settings = settings(conn);
        let url = &settings.database_url;
        let placement = broker::members::active_member(conn, f.member)
            .unwrap()
            .placement;
        let held = PaneLock::try_acquire(url, &placement).unwrap().unwrap();
        let wait = Duration::from_millis(100);
        let start = Instant::now();
        let until = Deadline::until(start + wait);
        let err = delete(conn, &settings, f.member, false, until).unwrap_err();
        assert!(err.message().contains("pane input remained busy"), "{err}");
        assert!(start.elapsed() < Duration::from_secs(2));
        drop(held);
        let _layout = LayoutLock::try_acquire(url, f.fleet).unwrap().unwrap();
        let deadline = Deadline::new();
        let mut locked = lock_member_deletion(conn, &settings, f.member, deadline).unwrap();
        let runner = crate::multiplexer::test_support::FakeRunner::with_binary("tmux");
        let mux = TmuxMultiplexer::for_server(runner.clone(), &placement.mux_server);
        let start = Instant::now();
        let err = close_member_within(conn, &settings, f.member, &mut locked, &mux, deadline, wait)
            .unwrap_err();
        assert!(err.message().contains("pane layout remained busy"), "{err}");
        assert!((wait..Duration::from_secs(2)).contains(&start.elapsed()));
        assert!(runner.run_argvs().is_empty());
        drop(locked);
        PaneLock::acquire_released(url, &placement)
            .unwrap()
            .unwrap();
        assert_eq!(
            broker::members::active_member(conn, f.member)
                .unwrap()
                .placement,
            placement
        );
        assert_eq!(storage::get_run(conn, f.run.run_id).unwrap(), f.run);
    }

    #[test]
    fn root_targets_and_invalid_native_input_fail_before_multiplexer_effects() {
        let (_dir, mut conn, settings, _, root, worker) = fixture(None);
        let deadline = Deadline::new();
        for verb in ["exec", "prompt"] {
            let id = &root.to_string();
            let args = ["member", verb, id, "--from-member-id", id, "body"];
            let (_, err) = cli(&conn, &args, 1);
            assert!(err.contains("Director's own pane"), "{verb}: {err}");
        }
        assert!(lock_member_deletion(&mut conn, &settings, root, deadline).is_err());
        let err = dispatch_member_input(
            &mut conn,
            &settings,
            worker,
            crate::output::MemberInput::Prompt("two\nlines"),
            false,
            deadline,
        )
        .unwrap_err();
        assert_eq!(err.exit_code(), 2);
        let pending = broker::members::active_member(&conn, worker).unwrap();
        assert!(require_pane(&pending, "capture").is_err());
    }

    #[test]
    fn slot_selection_skips_a_shared_window_only_after_verifying_its_managed_panes() {
        use crate::multiplexer::{ColumnSplit, PaneTarget};
        use std::cell::RefCell;

        struct GeometryRunner {
            director_layout: &'static str,
            first_overflow: &'static str,
            windows_read: RefCell<Vec<String>>,
        }

        impl CommandRunner for GeometryRunner {
            fn binary_exists(&self, name: &str) -> bool {
                name == "tmux"
            }

            fn run_for(&self, argv: &[String], _: Duration) -> Result<String, RunError> {
                self.run(argv)
            }

            fn run(&self, argv: &[String]) -> Result<String, RunError> {
                let target = &argv[argv.iter().position(|arg| arg == "-t").unwrap() + 1];
                let output = match argv[3].as_str() {
                    "list-panes" => {
                        self.windows_read.borrow_mut().push(target.clone());
                        match target.as_str() {
                            "@1" => self.director_layout,
                            "@7" => self.first_overflow,
                            "@9" => "%13|0|26|60|25|51\n%14|61|0|59|51|51\n%12|0|0|60|25|51\n",
                            _ => panic!("unexpected layout target {argv:?}"),
                        }
                    }
                    "display-message" => {
                        let window = match target.as_str() {
                            "%0" | "%2" => "@1",
                            "%10" => "@7",
                            "%12" | "%13" | "%14" => "@9",
                            _ => panic!("unexpected identity target {argv:?}"),
                        };
                        return Ok(format!("main|{window}|{target}\n"));
                    }
                    _ => panic!("unexpected layout command {argv:?}"),
                };
                Ok(output.into())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let (fleet, director_id) = create_fleet_fixture(&mut conn, "layout-probes");
        conn.execute(
            "UPDATE fleets SET last_window_ordinal=7 WHERE fleet_id=?1",
            [fleet],
        )
        .unwrap();
        let director = broker::members::active_member(&conn, director_id)
            .unwrap()
            .placement;
        let mut add = |ordinal, window, pane| {
            let name = format!("cafleet-{fleet}-{ordinal}");
            let name = if ordinal == 0 { "main" } else { &name };
            let target = Some((window, name, pane));
            register_in_slot(&mut conn, fleet, pane, ordinal, target)
        };
        add(0, "@1", "%2");
        add(1, "@7", "%10");
        add(4, "@9", "%12");
        add(4, "@9", "%13");
        add(4, "@9", "%14");
        let choose = |director_layout, first_overflow| {
            let runner = Rc::new(GeometryRunner {
                director_layout,
                first_overflow,
                windows_read: RefCell::new(Vec::new()),
            });
            let mux = TmuxMultiplexer::for_server(runner.clone(), &director.mux_server);
            let result = choose_member_slot(&conn, &mux, fleet, &director, None);
            let windows = runner.windows_read.take();
            (
                result.map(|slot| slot_target(&slot, &director.mux_session)),
                windows,
            )
        };
        let busy_director = "%0|0|0|60|25|25\n%2|61|0|59|25|25\n";
        let (selected, windows) = choose(busy_director, "%10|0|0|60|51|51\n%99|61|0|59|51|51\n");
        assert_eq!(windows, ["@1", "@7", "@9"]);
        let selected = selected.unwrap();
        assert_eq!(selected.window_ordinal, 4);
        assert_eq!(selected.window_name, format!("cafleet-{fleet}-4"));
        assert_eq!(selected.advances_window_ordinal_from, None);
        let PaneTarget::Column(mut column) = selected.pane else {
            panic!("expected an existing overflow column");
        };
        assert_eq!(column.window_id, "@9");
        assert_eq!(column.session, "main");
        assert_eq!(column.split, ColumnSplit::Below("%14".into()));
        column.managed_panes.sort();
        assert_eq!(column.managed_panes, ["%12", "%13", "%14"]);

        let roomy_director = "%0|0|0|60|51|51\n%2|61|0|59|51|51\n";
        let (selected, windows) = choose(roomy_director, "%99|0|0|120|51|51\n");
        assert_eq!(windows, ["@1", "@7"]);
        let error = selected.err().unwrap();
        assert!(
            error.message().contains(&format!("cafleet-{fleet}-1")),
            "{error}"
        );
        assert!(error.message().contains("cafleet member delete"), "{error}");

        let (selected, windows) = choose(roomy_director, "%10|0|0|120|20|51\n");
        assert_eq!(windows, ["@1", "@7"]);
        let error = selected.err().unwrap();
        assert!(
            error
                .message()
                .contains("unsupported full-height stack geometry"),
            "{error}"
        );
    }

    #[test]
    fn member_create_rejects_pending_or_missing_director_placement_before_probing() {
        let (_dir, conn, settings, fleet, director, _) = fixture(Some("%9"));
        let fleet_flag = format!("--fleet-id={fleet}");
        let argv = [
            "member",
            "create",
            &fleet_flag,
            "--name=next",
            "Read the assigned role.",
        ];
        let unexpected = r#"printf '%s\n' "$0 $*" >> "$CAFLEET_TEST_PANE_LOG"; exit 1"#;
        for (sql, expected) in [
            (
                "UPDATE member_placements SET mux_window_id=NULL,mux_window_name=NULL,mux_pane_id=NULL WHERE member_id=?1",
                "fleet layout is missing its Director window",
            ),
            (
                "DELETE FROM member_placements WHERE member_id=?1",
                &format!(
                    "fleet {fleet} has no recorded Director placement; re-create the fleet with 'cafleet fleet create'."
                ),
            ),
        ] {
            assert_eq!(conn.execute(sql, [director]).unwrap(), 1);
            let before = table_snapshot(&conn, |_| true);
            let (output, probes) = isolated_cli_with(
                &settings,
                &argv,
                &[("tmux", unexpected), ("claude", unexpected)],
                &[],
            );
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert!(output.stdout.is_empty(), "{output:?}");
            let stderr = std::str::from_utf8(&output.stderr).unwrap();
            assert_eq!(stderr, format!("Error: {expected}\n"));
            assert!(probes.is_empty(), "{probes}");
            assert_eq!(table_snapshot(&conn, |_| true), before);
        }
    }

    const RAW: &str = "old\r\x1b[31m雪\x1b[0m\nold\r緑";

    #[test]
    fn member_capture_writes_exact_cleaned_bytes() {
        let (_dir, _conn, settings, _, _, worker) = fixture(Some("%2"));
        let tmux = r#"case " $* " in
  *' capture-pane -p -e -t %2 '*) printf 'old\r\033[31m雪\033[0m\nold\r緑\n\033[0m\n' ;;
  *) exit 2 ;;
esac"#;
        let args = ["member", "capture", &worker.to_string(), "--lines", "2"];
        let (out, _) = isolated_cli_with(&settings, &args, &[("tmux", tmux)], &[]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
        assert_eq!(out.stdout, "雪\n緑".as_bytes());
    }

    fn capture() -> MemberCapture {
        MemberCapture {
            member_id: 7,
            pane_id: "%9".into(),
            lines: 12,
            raw: RAW.into(),
        }
    }

    fn now() -> jiff::Timestamp {
        "2026-09-06T01:02:03.000007999Z".parse().unwrap()
    }

    #[derive(Clone, Copy, Debug)]
    enum CaptureFault {
        Write(io::ErrorKind),
        Flush(io::ErrorKind),
    }

    #[derive(Default)]
    struct CaptureSink {
        fault: Option<CaptureFault>,
        attempts: Vec<Vec<u8>>,
        bytes: Vec<u8>,
        flushed: bool,
    }

    impl Write for CaptureSink {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.attempts.push(bytes.to_vec());
            if let Some(CaptureFault::Write(kind)) = self.fault {
                if !self.bytes.is_empty() {
                    return Err(io::Error::new(kind, "output unavailable"));
                }
                return self.bytes.write(&bytes[..1]);
            }
            self.bytes.write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushed = true;
            match self.fault {
                Some(CaptureFault::Flush(kind)) => Err(io::Error::new(kind, "flush unavailable")),
                _ => Ok(()),
            }
        }
    }

    #[test]
    fn capture_preserves_selected_bytes_time_and_io_outcomes() {
        use CaptureFault::{Flush, Write};
        use io::ErrorKind::{BrokenPipe, Other};

        let plain = "雪\n緑";
        let json = |content: &str| {
            let content = serde_json::to_string(content).unwrap();
            format!(
                "{{\"member_id\":7,\"pane_id\":\"%9\",\"lines\":12,\"content\":{content},\
                 \"captured_at\":\"2026-09-06T01:02:03.000007+00:00\"}}\n"
            )
        };
        let cases = [(false, plain.to_owned()), (true, json(plain))];
        for (json, expected) in cases {
            for fault in [
                None,
                Some(Flush(BrokenPipe)),
                Some(Flush(Other)),
                Some(Write(BrokenPipe)),
                Some(Write(Other)),
            ] {
                let partial = matches!(fault, Some(Write(_)));
                if json && partial {
                    continue;
                }
                let case = (json, fault);
                let mut out = CaptureSink {
                    fault,
                    ..Default::default()
                };
                let result = write_member_capture(&mut out, capture(), json, || {
                    assert!(json, "text capture sampled the clock");
                    now()
                });
                let expected = expected.as_bytes();
                assert_eq!(out.flushed, !partial, "{case:?}");
                if partial {
                    assert_eq!(out.attempts, [expected, &expected[1..]], "{case:?}");
                    assert_eq!(out.bytes, expected[..1], "{case:?}");
                } else {
                    assert_eq!(out.bytes, expected, "{case:?}");
                }
                let failure = match fault {
                    Some(Write(Other)) => Some("output unavailable"),
                    Some(Flush(Other)) => Some("flush unavailable"),
                    _ => None,
                };
                if let Some(detail) = failure {
                    let error = result.unwrap_err();
                    assert_eq!(error.exit_code(), 1, "{case:?}");
                    assert_eq!(
                        format!("Error: {}\n", error.message()),
                        format!("Error: failed to write output: {detail}\n"),
                        "{case:?}"
                    );
                } else {
                    assert!(result.is_ok(), "{case:?}: {result:?}");
                }
            }
        }
    }

    #[test]
    fn member_show_projects_a_failed_health_probe_without_echoing_wire_values() {
        use crate::runtime::control::test_support::with_health_reply;
        use crate::runtime::test_support::Fixture as RunnerFixture;

        let mut fixture = RunnerFixture::new();
        let member = fixture.run.member_id.to_string();
        let delivery = json!({"state":"private wire value","message_id":1});
        with_health_reply(&mut fixture, delivery, |fixture| {
            let args = ["member", "show", &member];
            let (text, _) = cli(&fixture.conn, &args, 0);
            assert!(text.contains("observation=unavailable"), "{text}");
            assert!(!text.contains("private wire value"));
            let (json, _) = cli(&fixture.conn, &[args.as_slice(), &["--json"]].concat(), 0);
            let value: Value = serde_json::from_str(&json).unwrap();
            assert_eq!(value["runtime"]["observation_probe"], "failed");
            assert_eq!(
                value["runtime"]["observation_error"],
                "invalid runner health response"
            );
            assert!(value["runtime"]["observation"].is_null());
            assert!(value["message_delivery"].is_null());
            assert!(!json.contains("private wire value"));
        });
    }

    #[test]
    fn member_show_orders_diagnostics_and_rejects_faults_before_health_probing() {
        use crate::broker::runtime::test_support::diagnostics::at;

        let mut fixture = Fixture::new();
        let conn = &fixture.conn;
        let member = fixture.member.to_string();
        let run_id = fixture.run.run_id;
        let rows = [
            ("tie earlier ID", 5),
            ("oldest", 1),
            ("newest", 6),
            ("tie later ID", 5),
            ("third timestamp", 4),
            ("fourth timestamp", 3),
        ];
        for (message, last) in rows {
            conn.execute(
                "INSERT INTO member_runner_diagnostics (run_id,source,message,first_at,last_at,count)
                 VALUES (?1,'observation',?2,?3,?4,1)",
                rusqlite::params![run_id, message, at(0), at(last)],
            )
            .unwrap();
        }
        let args = ["member", "show", &member, "--json"];
        let (json, _) = cli(conn, &args, 0);
        let value: Value = serde_json::from_str(&json).unwrap();
        let diagnostics = value["runtime"]["diagnostics"].as_array().unwrap();
        let messages = diagnostics
            .iter()
            .map(|item| item["message"].as_str().unwrap());
        assert!(messages.eq([
            "newest",
            "tie later ID",
            "tie earlier ID",
            "third timestamp",
            "fourth timestamp"
        ]));
        assert!(value["runtime"]["current_interaction_id"].is_null());

        fixture.activate();
        let conn = &fixture.conn;
        let settings = settings(conn);
        for (mutation, field) in [
            (
                Some("INSERT INTO member_runner_diagnostics (diagnostic_id,run_id,source,message,first_at,last_at,count)
                 VALUES (0,?1,'observation','invalid old ID',?2,?2,1)"),
                "diagnostic_id",
            ),
            (
                Some("UPDATE member_runner_diagnostics SET last_at=X'FF'
                 WHERE run_id=?1 AND first_at=?2 AND message='newest'"),
                "last_at",
            ),
            (None, "no such table: member_runner_diagnostics"),
        ] {
            if let Some(sql) = mutation {
                assert_eq!(conn.execute(sql, rusqlite::params![run_id, at(0)]).unwrap(), 1);
            } else {
                conn.execute("DROP TABLE member_runner_diagnostics", []).unwrap();
            }
            let cause = broker::runtime::latest_runner_diagnostics(conn, run_id).unwrap_err();
            assert!(cause.message().contains(field), "{cause}");
            for json in [false, true] {
                let (stdout, stderr) = cli(conn, if json { &args[..] } else { &args[..3] }, 1);
                assert!(stdout.is_empty(), "{field}: {stdout}");
                assert!(stderr.contains(field), "{field}: {stderr}");
                OBSERVATION_PROBES.set(0);
                let error = show(conn, &settings, fixture.member, json).unwrap_err();
                assert_eq!(error.message(), cause.message(), "{field}");
                assert_eq!(OBSERVATION_PROBES.get(), 0, "{field}");
            }
            if field == "diagnostic_id" {
                conn.execute("DELETE FROM member_runner_diagnostics WHERE diagnostic_id=0", []).unwrap();
            }
        }
    }

    #[test]
    fn member_show_reports_live_delivery_alongside_healthy_observation() {
        use crate::runtime::control::test_support::with_health_reply;
        use crate::runtime::test_support::Fixture as RunnerFixture;

        for state in ["accounting_pending", "fenced"] {
            let mut fixture = RunnerFixture::new();
            let member = fixture.run.member_id;
            let message = broker::send_message(
                &mut fixture.conn,
                fixture.run.director_member_id,
                member,
                "private notification body",
            )
            .unwrap()
            .message_id;
            let explicit = recovery_selector(&fixture.conn);
            let base = format!("cafleet message show {message} --json");
            let reply = json!({"state":state,"message_id":message});
            with_health_reply(&mut fixture, reply, |_| {
                let member = member.to_string();
                let show = ["member", "show", &member];
                let (text, _) = cli_at(&explicit, &show, 0);
                let lookup = recovery_command(&text, &base, " and the pane");
                let recovery = expected_recovery(state, lookup);
                let line = format!(
                    "Message delivery: state={state} message={message} source=live. {recovery}"
                );
                assert!(text.lines().any(|actual| actual == line), "{state}: {text}");
                assert!(
                    !text.contains("private notification body"),
                    "{state}: {text}"
                );
                let (json, _) = cli_at(&explicit, &[show.as_slice(), &["--json"]].concat(), 0);
                let value: Value = serde_json::from_str(&json).unwrap();
                assert_eq!(
                    value["runtime"]["observation"]["degraded"], false,
                    "{state}"
                );
                assert_eq!(
                    value
                        .as_object()
                        .unwrap()
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>(),
                    [
                        "member_id",
                        "name",
                        "registered_at",
                        "kind",
                        "placement",
                        "runtime",
                        "message_delivery"
                    ],
                    "{state}"
                );
                let expected = json!({
                    "state":state, "message_id":message, "source":"live", "recovery":recovery
                });
                assert_eq!(
                    value["message_delivery"].to_string(),
                    expected.to_string(),
                    "{state}"
                );
                let decoded = value["message_delivery"]["recovery"].as_str().unwrap();
                for hint in [text.as_str(), decoded] {
                    recovery_args(hint, &base, " and the pane", &explicit);
                }
                assert!(
                    !json.contains("private notification body"),
                    "{state}: {json}"
                );
            });
        }
    }

    #[test]
    fn director_show_prefers_live_recovery_and_uses_only_a_fresh_sample_on_failure() {
        use crate::runtime::TerminalSize;
        use crate::runtime::director_session::{Sample, test_support::Launch};
        use crate::runtime::director_status::{
            DirectorDelivery, DirectorDeliveryState, test_support::with_status_endpoint,
        };

        let dir = crate::runtime::test_support::short_tempdir();
        let mut conn = initialized_file_conn(&dir);
        let launch = Launch::new(&conn);
        let binding = launch.bind(&mut conn);
        let director = binding.director_id;
        let message = broker::send_message(&mut conn, director, director, "private")
            .unwrap()
            .message_id;
        let next = broker::send_message(&mut conn, director, director, "another notification")
            .unwrap()
            .message_id;
        let publish = || {
            launch
                .session
                .publish_sample(
                    &conn,
                    &binding,
                    Sample {
                        size: TerminalSize {
                            rows: 30,
                            cols: 100,
                        },
                        minimum: None,
                        state: "held",
                        reason: "accounting_pending",
                        message_id: Some(message),
                        uncertain_message_id: None,
                    },
                )
                .unwrap()
        };
        let member = director.to_string();
        let show_json = || {
            let (output, _) = cli(&conn, &["member", "show", &member, "--json"], 0);
            let value: Value = serde_json::from_str(&output).unwrap();
            let keys = value.as_object().unwrap();
            assert_eq!(keys.get("runtime"), Some(&Value::Null), "{output}");
            assert!(keys.contains_key("message_delivery"), "{output}");
            value
        };

        publish();
        let sampled = show_json();
        assert_eq!(sampled["message_delivery"]["state"], "accounting_pending");
        assert_eq!(sampled["message_delivery"]["message_id"], message);
        assert_eq!(sampled["message_delivery"]["source"], "sampled");
        let delivery = DirectorDelivery {
            delivery_state: DirectorDeliveryState::Unavailable,
            reason: "fenced".into(),
            message_id: Some(next),
        };
        let identity = launch.session.status_identity(&binding).unwrap();
        with_status_endpoint(identity.clone(), delivery, || {
            let value = show_json();
            assert_eq!(value["message_delivery"]["state"], "fenced");
            assert_eq!(value["message_delivery"]["message_id"], next);
            assert_eq!(value["message_delivery"]["source"], "live");
            let (text, _) = cli(&conn, &["member", "show", &member], 0);
            let url = settings(&conn).database_url;
            let prefix = format!(
                "Message delivery: state=fenced message={next} source=live. Inspect cafleet message show {next} --json --database-url {url} "
            );
            assert!(text.lines().any(|line| line.starts_with(&prefix)), "{text}");
        });
        let delivery = DirectorDelivery {
            delivery_state: DirectorDeliveryState::Ready,
            reason: "ready".into(),
            message_id: None,
        };
        publish();
        with_status_endpoint(identity, delivery, || {
            assert_eq!(show_json()["message_delivery"], Value::Null);
            let (text, _) = cli(&conn, &["member", "show", &member], 0);
            assert!(!text.contains("Message delivery:"), "{text}");
        });

        conn.execute(
            "UPDATE director_sessions SET observed_at='2026-01-01T00:00:00Z'",
            [],
        )
        .unwrap();
        assert_eq!(show_json()["message_delivery"], Value::Null);
        let (text, _) = cli(&conn, &["member", "show", &member], 0);
        assert!(!text.contains("Message delivery:"), "{text}");
    }

    #[test]
    fn member_show_appends_ordered_degraded_observation_and_diagnostics() {
        use crate::runtime::observation::{GateReason, InputEligibility, PaneGeometry, Visibility};
        const OPENED: &str = "2026-11-21T12:04:08.000000+00:00";
        let entry = RunnerDiagnosticEntry {
            source: storage::RunnerDiagnosticSource::Observation,
            message: "gap opened".into(),
            first_at: OPENED.into(),
            last_at: OPENED.into(),
            count: 1,
        };
        let health = ObservationHealth {
            visibility: Visibility::Unknown,
            eligibility: InputEligibility::Hold(GateReason::Gap),
            pending_count: 2,
            gap_count: 3,
            degraded: true,
            diagnostic: Some("sink_unavailable".into()),
            writer_diagnostic: Some("database is locked".into()),
            gap_open_since: Some(OPENED.into()),
            geometry: None,
        };
        let probe = ObservationProbe::Answered(Some(health.clone()), None);
        let rendered = show_runtime(json!({"run_id":37}), &probe, &[entry]);
        let expected = json!({
            "run_id":37,"observation_probe":"answered",
            "observation":{"visibility":"unknown","eligibility":"hold:gap","degraded":true,
                "diagnostic":"sink_unavailable","writer_diagnostic":"database is locked",
                "pending_count":2,"gap_count":3,"gap_open_since":OPENED,"geometry":null},
            "observation_error":null,
            "diagnostics":[{"source":"observation","message":"gap opened","first_at":OPENED,"last_at":OPENED,"count":1}]
        });
        assert_eq!(rendered.to_string(), expected.to_string());
        assert_eq!(observation_suffix(&probe), " observation=hold:gap degraded");
        let below = ObservationProbe::Answered(
            Some(ObservationHealth {
                eligibility: InputEligibility::Hold(GateReason::Geometry),
                geometry: Some(PaneGeometry {
                    rows: 5,
                    columns: 40,
                    min_rows: 9,
                    min_columns: 80,
                    below_minimum: true,
                }),
                ..health
            }),
            None,
        );
        assert_eq!(
            observation_suffix(&below),
            " observation=hold:geometry degraded geometry=5x40 below_minimum"
        );
    }

    #[test]
    fn probe_observation_distinguishes_an_unprobed_run_from_an_unreachable_runner() {
        let mut fixture = Fixture::new();
        let skipped = probe_observation(&fixture.run, &time::SystemClock);
        assert!(matches!(skipped, ObservationProbe::Skipped));
        fixture.activate();
        let started = Instant::now();
        let probe = probe_observation(&fixture.run, &time::SystemClock);
        assert!(matches!(probe, ObservationProbe::Failed(message) if !message.is_empty()));
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
