use crate::broker;
use crate::broker::MemberRecord;
use crate::broker::NewPlacement;
use crate::broker::members::OccupiedPane;
use crate::broker::runtime::DeliveryProjection;
use crate::broker::runtime::RunRecord;
use crate::broker::runtime::RunStatus;
use crate::broker::runtime::RunnerDiagnosticEntry;
use crate::cli::emit;
use crate::cli::resolve_body;
use crate::cli::resolve_command_body;
use crate::coding_agent::CodingAgent;
use crate::coding_agent::ProfileCatalog;
use crate::coding_agent::SpawnProbe;
use crate::coding_agent::coding_agent;
use crate::config::Settings;
use crate::error::CafleetError;
use crate::multiplexer::Multiplexer;
use crate::multiplexer::layout::ColumnMember;
use crate::multiplexer::layout::ColumnSide;
use crate::multiplexer::layout::SlotChoice;
use crate::multiplexer::layout::WindowOccupancy;
use crate::multiplexer::layout::choose_slot;
use crate::multiplexer::member_pane_name;
use crate::output;
use crate::output::format_member;
use crate::output::format_member_delete;
use crate::output::format_member_detail;
use crate::output::format_member_exec;
use crate::output::format_member_list;
use crate::output::format_member_prompt;
use crate::runtime::observation::ObservationHealth;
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
    /// Inline spawn prompt (backend-neutral template). Exactly one of
    /// PROMPT / --file.
    #[arg(value_name = "PROMPT")]
    prompt: Option<String>,
    /// UTF-8 file whose contents are the spawn prompt (`-` = stdin).
    #[arg(long, value_name = "PATH")]
    file: Option<String>,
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
    /// One-sentence purpose.
    #[arg(long)]
    pub(super) description: String,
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
    /// Submit a native shell command through the member's runner, which uses its measured
    /// submission plan, delivery fallback or queue.
    #[command(override_usage = "cafleet member exec [OPTIONS] <MEMBER_ID> <COMMAND|--file <PATH>>")]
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
        /// Emit the raw capture, ANSI escapes preserved.
        #[arg(long)]
        ansi: bool,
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

fn resolve_coding_agent(
    conn: &Connection,
    fleet_id: i64,
    director_id: i64,
    explicit: Option<CodingAgent>,
) -> Result<CodingAgent, CafleetError> {
    if let Some(agent) = explicit {
        return Ok(agent);
    }
    let placement = broker::get_member(conn, director_id, fleet_id)?
        .expect("the live fleet's root Director is an active member (INV2)")
        .placement;
    coding_agent(&placement.coding_agent).ok_or(CafleetError::InvalidStoredValue {
        field: "member_placements.coding_agent".into(),
        value: placement.coding_agent,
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
        MemberCommand::Create(args) => create(conn, &args),
        MemberCommand::Delete { member_id, json } => {
            delete(conn, settings, member_id, json, deadline)
        }
        MemberCommand::Show { member_id, json } => show(conn, member_id, json),
        MemberCommand::List { fleet_id, json } => list(conn, fleet_id, json),
        MemberCommand::Prompt {
            member_id,
            director_member_id: _,
            text,
            json,
        } => prompt(conn, settings, member_id, &text, json, deadline),
        MemberCommand::Exec {
            member_id,
            director_member_id: _,
            body,
            json,
        } => {
            let command = body
                .command
                .expect("exec input was resolved before its deadline");
            exec(conn, settings, member_id, &command, json, deadline)
        }
        MemberCommand::Press { .. } => unreachable!("press has a dedicated typed dispatch"),
        MemberCommand::Capture {
            member_id,
            lines,
            ansi,
            json,
        } => capture(conn, member_id, lines, ansi, json),
    }
}

fn create(conn: &mut Connection, args: &CreateArgs) -> Result<(), CafleetError> {
    create_with_layout_wait(conn, args, crate::pane_lock::LAYOUT_LOCK_WAIT)
}

/// Reads occupancy from the registry and each scanned window's live height, stopping at the
/// first window with a free slot.
fn choose_member_slot(
    conn: &Connection,
    mux: &dyn Multiplexer,
    fleet_id: i64,
    director: &crate::broker::Placement,
    creating: CodingAgent,
) -> Result<SlotChoice, CafleetError> {
    let catalog = ProfileCatalog::bundled();
    let multiplexer = crate::multiplexer::MuxBackend::parse(&director.backend)?;
    let director_pane = director
        .mux_pane_id
        .clone()
        .expect("the root Director placement records its pane");
    let director_window = director.concrete_window_id().to_owned();
    let last_window_ordinal = broker::members::last_window_ordinal(conn, fleet_id)?;
    let mut occupied = broker::members::concrete_occupancy(conn, fleet_id)?
        .into_iter()
        .peekable();
    let column = |panes: Vec<OccupiedPane>| -> Result<Vec<ColumnMember>, CafleetError> {
        panes
            .into_iter()
            .map(|occupied| {
                let backend = coding_agent(&occupied.coding_agent).ok_or_else(|| {
                    CafleetError::InvalidStoredValue {
                        field: "member_placements.coding_agent".into(),
                        value: occupied.coding_agent,
                    }
                })?;
                Ok(ColumnMember {
                    pane: occupied.pane,
                    backend,
                })
            })
            .collect()
    };
    let director_members = match occupied.next_if(|window| window.window_ordinal == 0) {
        Some(window) => column(window.right)?,
        None => Vec::new(),
    };
    let director_occupancy = WindowOccupancy {
        ordinal: 0,
        height: mux.window_height(&director_window, std::slice::from_ref(&director_pane))?,
        window_id: director_window,
        window_name: director
            .mux_window_name
            .clone()
            .expect("a concrete placement records its window name"),
        left: Vec::new(),
        right: director_members,
        director_pane: Some(director_pane),
    };
    let overflow = occupied.map(|window| {
        let height = mux
            .window_height(&window.mux_window_id, &window.panes)
            .map_err(|cause| unreadable_window(conn, fleet_id, &window, &cause))?;
        Ok(WindowOccupancy {
            ordinal: window.window_ordinal,
            window_id: window.mux_window_id,
            window_name: window.mux_window_name,
            height,
            left: column(window.left)?,
            right: column(window.right)?,
            director_pane: None,
        })
    });
    choose_slot(
        fleet_id,
        std::iter::once(Ok(director_occupancy)).chain(overflow),
        last_window_ordinal,
        catalog,
        creating,
        multiplexer,
    )
}

fn unreadable_window(
    conn: &Connection,
    fleet_id: i64,
    window: &broker::members::OccupiedWindow,
    cause: &crate::multiplexer::MultiplexerError,
) -> CafleetError {
    let members = match broker::members::window_member_ids(conn, fleet_id, window.window_ordinal) {
        Ok(ids) => ids
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", "),
        Err(error) => return error,
    };
    let cause = cause.to_string().lines().collect::<Vec<_>>().join("; ");
    CafleetError::App(format!(
        "window {} (ordinal {}) of fleet {fleet_id} cannot be read: {cause}. Its active members {members} may have lost their panes; run 'cafleet member delete MEMBER_ID' for each, then retry.",
        window.mux_window_name, window.window_ordinal
    ))
}

struct SlotTarget {
    pane: crate::multiplexer::PaneTarget,
    window_ordinal: i64,
    column_side: ColumnSide,
    window_name: String,
    advances_window_ordinal_from: Option<i64>,
}

fn slot_target(slot: &SlotChoice, session: &str) -> SlotTarget {
    use crate::multiplexer::ColumnTarget;
    use crate::multiplexer::PaneTarget;
    match slot {
        SlotChoice::Existing { window, side } => {
            let panes = |members: &[ColumnMember]| {
                members
                    .iter()
                    .map(|member| member.pane.clone())
                    .collect::<Vec<_>>()
            };
            let (column_panes, other_panes) = match (side, &window.director_pane) {
                (ColumnSide::Right, Some(director_pane)) => {
                    (panes(&window.right), vec![director_pane.clone()])
                }
                (ColumnSide::Right, None) => (panes(&window.right), panes(&window.left)),
                (ColumnSide::Left, _) => (panes(&window.left), panes(&window.right)),
            };
            SlotTarget {
                pane: PaneTarget::Column(ColumnTarget {
                    window_id: window.window_id.clone(),
                    side: *side,
                    column_panes,
                    other_panes,
                }),
                window_ordinal: window.ordinal,
                column_side: *side,
                window_name: window.window_name.clone(),
                advances_window_ordinal_from: None,
            }
        }
        SlotChoice::NewWindow {
            ordinal,
            window_name,
        } => SlotTarget {
            pane: PaneTarget::NewWindow {
                session: session.to_owned(),
                window_name: window_name.clone(),
            },
            window_ordinal: *ordinal,
            column_side: ColumnSide::Left,
            window_name: window_name.clone(),
            advances_window_ordinal_from: Some(*ordinal - 1),
        },
    }
}

pub(crate) fn create_with_layout_wait(
    conn: &mut Connection,
    args: &CreateArgs,
    layout_wait: std::time::Duration,
) -> Result<(), CafleetError> {
    let fleet_id = args.fleet_id;
    let name = args.name.as_str();
    let (model, effort) = (args.model.as_deref(), args.effort.as_deref());

    let fleet = broker::require_fleet(conn, fleet_id)?;
    if fleet.deleted_at.is_some() {
        return Err(CafleetError::App(format!("fleet {fleet_id} is deleted")));
    }
    let director_id = fleet.director_member_id;
    let backend = resolve_coding_agent(conn, fleet_id, director_id, args.coding_agent)?;
    let agent_name = backend.name();

    backend.validate_model(model)?;
    backend.validate_effort(effort)?;
    let policy = backend.resolve_policy(args.permission_mode.as_deref())?;
    let catalog = ProfileCatalog::bundled();

    let prompt_body = resolve_body(args.body.prompt.as_deref(), args.body.file.as_deref())?;

    use crate::runtime as runner;
    use std::io::IsTerminal;
    use std::time::Duration;
    use std::time::Instant;
    let database_url = format!(
        "sqlite:///{}",
        conn.path().expect("the registry is a file database")
    );
    let _layout = crate::pane_lock::LayoutLock::acquire_within(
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
    let deadline = Instant::now() + Duration::from_secs(10);

    let director = broker::director_placement(conn, fleet_id)?;
    let mux = crate::runtime::mux_for_placement(&director, None)?;
    let executable = backend.ensure_available(&SystemProbe, policy.resolved_mode())?;
    let slot = choose_member_slot(
        conn,
        &*mux.bounded(crate::time::Deadline::until(deadline)),
        fleet_id,
        &director,
        backend,
    )?;
    let target = slot_target(&slot, &director.mux_session);
    let version_deadline = deadline.min(Instant::now() + Duration::from_secs(2));
    let version = backend.probe_native_version(&executable, version_deadline);
    let native = crate::coding_agent::native_launch_identity(backend, version, catalog);
    if let Some(warning) = &native.warning {
        eprintln!("{warning}");
    }
    let identity = broker::runtime::database_identity(conn)?;
    let canonical_path = identity["canonical_path"]
        .as_str()
        .expect("canonical database path");
    let prompt_database_url =
        spawn_database_url(canonical_path, &crate::config::default_database_url()?)?;
    let cites_database_url = prompt_cites_database_url(&prompt_body)?;
    if prompt_database_url != DEFAULT_DATABASE && !cites_database_url {
        return Err(CafleetError::App(
            "the fleet database is not the default; the spawn prompt must include {database_url} so the member passes --database-url".into(),
        ));
    }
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
    let size = if std::io::stdin().is_terminal() {
        runner::terminal_size(&std::io::stdin())?
    } else {
        runner::TerminalSize { rows: 24, cols: 80 }
    };
    let launch_nonce = crate::runtime::system::random_hex32()
        .map_err(|cause| CafleetError::App(format!("launch nonce unavailable: {cause}")))?;
    let pending = runner::PendingMemberSpec {
        fleet_id,
        name: name.into(),
        description: args.description.clone(),
        placement: NewPlacement {
            backend: mux.name().into(),
            mux_session: director.mux_session.clone(),
            window_ordinal: target.window_ordinal,
            column_side: target.column_side,
            coding_agent: agent_name.into(),
            mux_server: director.mux_server.clone(),
            pane: None,
        },
        window_name: target.window_name,
        advances_window_ordinal_from: target.advances_window_ordinal_from,
    };
    let run_settings = runner::RunSettings {
        database_identity_json: identity,
        creator: runner::ProcessIdentity::current()?,
        launch_nonce,
        requested_mode: policy.requested_mode().map(str::to_owned),
        resolved_mode: policy.resolved_mode().to_owned(),
        mode_source: policy.mode_source(),
        permission_argv_json: serde_json::to_value(policy.permission_argv())
            .expect("string argv serializes"),
        native_version: native.native_version,
        coverage: native.coverage,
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
    let created = runner::create_registered(
        conn,
        &pending,
        &run_settings,
        |conn, pending| {
            let artifacts =
                runner::RunArtifacts::create_with_deadline(conn, pending.run.run_id, deadline)?;
            let prompt = substitute_spawn_placeholders(
                &prompt_body,
                fleet_id,
                pending.member.member_id,
                director_id,
                agent_name,
                &prompt_database_url,
            )?;
            let argv = backend.launch_argv(
                &executable,
                &prompt,
                &member_pane_name(pending.member.member_id, name),
                model,
                effort,
                &policy,
            )?;
            let spawn = runner::SpawnSpec {
                argv,
                cwd,
                environment: forwarded_config.clone().into_iter().collect(),
                size,
            };
            Ok((artifacts, spawn))
        },
        &mut host,
        deadline,
    )?;
    let registered = created.member;
    let member_id = created.run.member_id;
    let placement_view = created.placement;
    let runtime = broker::runtime::runtime_snapshot(conn, created.started.identity.run_id)?;
    emit(
        args.json,
        || {
            json!({
                "member_id": member_id,
                "name": name,
                "registered_at": registered.registered_at,
                "placement": crate::output::json::placement(&placement_view),
                "runtime": crate::output::json::runtime_snapshot(&runtime),
            })
        },
        || {
            format!(
                "{}\n{}",
                format_member(&registered, &placement_view),
                crate::output::format_runtime_snapshot(&runtime)
            )
        },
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
        |conn, snapshot, _guards| {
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
    let pane_status = match &locked.value {
        DeleteAction::Deregistered(status) => status.to_string(),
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
) -> Result<String, CafleetError> {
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

fn show(conn: &mut Connection, member_id: i64, json: bool) -> Result<(), CafleetError> {
    let member = crate::broker::members::active_member(conn, member_id)?;
    let Some(snapshot) = &member.runtime else {
        return emit(
            json,
            || crate::output::json::member(&member),
            || format_member_detail(&member),
        );
    };
    let diagnostics = broker::runtime::latest_runner_diagnostics(conn, snapshot.run.run_id)?;
    let probe = probe_observation(&snapshot.run, &time::SystemClock);
    emit(
        json,
        || {
            let mut value = crate::output::json::member(&member);
            value["runtime"] = show_runtime(value["runtime"].take(), &probe, &diagnostics);
            value
        },
        || {
            format!(
                "{}{}",
                format_member_detail(&member),
                observation_suffix(&probe)
            )
        },
    )
}

const OBSERVATION_PROBE_DEADLINE: Duration = Duration::from_secs(1);

pub(crate) enum ObservationProbe {
    Skipped,
    Answered(Option<ObservationHealth>),
    Failed(String),
}

impl ObservationProbe {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Skipped => "skipped",
            Self::Answered(_) => "answered",
            Self::Failed(_) => "failed",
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
        Ok(snapshot) => ObservationProbe::Answered(snapshot.observation),
        Err(cause) => ObservationProbe::Failed(cause.message().into_owned()),
    }
}

pub(crate) fn show_runtime(
    mut runtime: Value,
    probe: &ObservationProbe,
    diagnostics: &[RunnerDiagnosticEntry],
) -> Value {
    let (observation, error) = match probe {
        ObservationProbe::Answered(Some(health)) => (observation_json(health), Value::Null),
        ObservationProbe::Failed(message) => (Value::Null, json!(message)),
        ObservationProbe::Skipped | ObservationProbe::Answered(None) => (Value::Null, Value::Null),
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

fn observation_json(health: &ObservationHealth) -> Value {
    json!({"visibility":health.visibility.as_str(),"eligibility":health.eligibility.rendering(),
        "degraded":health.degraded,"diagnostic":health.diagnostic,
        "writer_diagnostic":health.writer_diagnostic,"pending_count":health.pending_count,
        "gap_count":health.gap_count,"gap_open_since":health.gap_open_since,
        "geometry":health.geometry})
}

fn diagnostic_json(entry: &RunnerDiagnosticEntry) -> Value {
    json!({"source":entry.source.as_str(),"message":entry.message,"first_at":entry.first_at,
        "last_at":entry.last_at,"count":entry.count})
}

pub(crate) fn observation_suffix(probe: &ObservationProbe) -> String {
    match probe {
        ObservationProbe::Skipped => " observation=-".to_owned(),
        ObservationProbe::Failed(_) => " observation=unavailable".to_owned(),
        ObservationProbe::Answered(None) => " observation=pending".to_owned(),
        ObservationProbe::Answered(Some(health)) => format!(
            " observation={}{}{}",
            health.eligibility.rendering(),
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
                    .map(crate::output::json::member_activity)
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

struct Dispatch {
    kind: crate::broker::runtime::InputKind,
    command: &'static str,
    label: &'static str,
    director_refusal: &'static str,
}

fn dispatch_to_member(
    conn: &mut Connection,
    settings: &Settings,
    member_id: i64,
    text: &str,
    dispatch: Dispatch,
    deadline: crate::time::Deadline,
) -> Result<(MemberRecord, String, Option<i64>, DeliveryProjection), CafleetError> {
    let member = crate::db::with_database_budget(conn, deadline, |conn| {
        crate::broker::members::active_member(conn, member_id)
    })?;
    if member.kind == crate::broker::MemberKind::Director {
        return Err(CafleetError::App(dispatch.director_refusal.into()));
    }
    let pane = require_pane(&member, dispatch.command)?;
    let (input_id, delivery) = dispatch_input(
        conn,
        settings,
        &member,
        text,
        dispatch.kind,
        dispatch.label,
        deadline,
    )?;
    Ok((member, pane, input_id, delivery))
}

fn prompt(
    conn: &mut Connection,
    settings: &Settings,
    member_id: i64,
    text: &str,
    json: bool,
    deadline: crate::time::Deadline,
) -> Result<(), CafleetError> {
    if !crate::pane_lock::valid_input(text) {
        return Err(CafleetError::Usage(
            "text must be one non-empty line without control characters.".into(),
        ));
    }
    let (member, pane, input_id, delivery) = dispatch_to_member(
        conn,
        settings,
        member_id,
        text,
        Dispatch {
            kind: crate::broker::runtime::InputKind::Prompt,
            command: "prompt",
            label: "prompt",
            director_refusal: "cannot prompt the Director's own pane",
        },
        deadline,
    )?;
    emit(
        json,
        || crate::output::json::member_prompt(member_id, &pane, text, input_id, &delivery),
        || format_member_prompt(member_id, text, &member.name, &pane, input_id, &delivery),
    )
}

fn exec(
    conn: &mut Connection,
    settings: &Settings,
    member_id: i64,
    command: &str,
    json: bool,
    deadline: crate::time::Deadline,
) -> Result<(), CafleetError> {
    let (member, pane, input_id, delivery) = dispatch_to_member(
        conn,
        settings,
        member_id,
        command,
        Dispatch {
            kind: crate::broker::runtime::InputKind::Exec,
            command: "exec",
            label: "native command",
            director_refusal: "cannot exec in the Director's own pane",
        },
        deadline,
    )?;
    let agent = &member.placement.coding_agent;
    emit(
        json,
        || crate::output::json::member_exec(member_id, &pane, agent, command, input_id, &delivery),
        || format_member_exec(member_id, &pane, input_id, &delivery),
    )
}

fn capture(
    conn: &mut Connection,
    member_id: i64,
    lines: i64,
    ansi: bool,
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
        snapshot: CaptureSnapshot::from_raw(&raw, ansi, Timestamp::now()),
    };
    write_member_capture(&mut std::io::stdout(), &capture, json)
}

const DEFAULT_DATABASE: &str = "default";

/// The `{database_url}` value: `default` when the fleet database is the default database,
/// otherwise its canonical URL.
fn spawn_database_url(canonical_path: &str, default_url: &str) -> Result<String, CafleetError> {
    let url = crate::config::non_default_database_url(canonical_path, default_url)?;
    Ok(url.unwrap_or_else(|| DEFAULT_DATABASE.to_owned()))
}

const BRACE_HINT: &str = "Double literal braces ({{, }}) to keep them as text.";

const SPAWN_PLACEHOLDERS: [&str; 5] = [
    "fleet_id",
    "member_id",
    "director_member_id",
    "coding_agent",
    "database_url",
];

/// The spawn-placeholder mini-formatter used by `member create`:
/// Python brace grammar — `{{` / `}}` escapes, the five placeholders, and the
/// unknown-vs-malformed usage-error taxonomy (both exit 2).
pub(crate) fn substitute_spawn_placeholders(
    body: &str,
    fleet_id: i64,
    member_id: i64,
    director_member_id: i64,
    coding_agent: &str,
    database_url: &str,
) -> Result<String, CafleetError> {
    render_spawn_placeholders(body, |key| match key {
        "fleet_id" => fleet_id.to_string(),
        "member_id" => member_id.to_string(),
        "director_member_id" => director_member_id.to_string(),
        "coding_agent" => coding_agent.to_owned(),
        "database_url" => database_url.to_owned(),
        other => unreachable!("{other} is a spawn placeholder"),
    })
}

fn prompt_cites_database_url(body: &str) -> Result<bool, CafleetError> {
    let mut cited = false;
    render_spawn_placeholders(body, |key| {
        cited |= key == "database_url";
        String::new()
    })?;
    Ok(cited)
}

fn render_spawn_placeholders(
    body: &str,
    mut value: impl FnMut(&str) -> String,
) -> Result<String, CafleetError> {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' => {
                if chars.peek() == Some(&'{') {
                    chars.next();
                    out.push('{');
                    continue;
                }
                let mut key = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some('{') => {
                            return Err(malformed("unexpected '{' in placeholder name"));
                        }
                        Some(k) => key.push(k),
                        None => return Err(malformed("expected '}' before end of string")),
                    }
                }
                if !SPAWN_PLACEHOLDERS.contains(&key.as_str()) {
                    return Err(CafleetError::Usage(format!(
                        "Unknown placeholder '{key}' in custom prompt. Supported \
                         placeholders: {{fleet_id}}, {{member_id}}, \
                         {{director_member_id}}, {{coding_agent}}, {{database_url}}. {BRACE_HINT}"
                    )));
                }
                out.push_str(&value(&key));
            }
            '}' => {
                if chars.peek() == Some(&'}') {
                    chars.next();
                    out.push('}');
                } else {
                    return Err(malformed("single '}' encountered outside a placeholder"));
                }
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

fn malformed(detail: &str) -> CafleetError {
    CafleetError::Usage(format!("Malformed custom prompt: {detail}. {BRACE_HINT}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CaptureSnapshot {
    pub(crate) content: String,
    pub(crate) captured_at: String,
    pub(crate) content_sha256: String,
}
impl CaptureSnapshot {
    pub(crate) fn from_raw(raw: &str, ansi: bool, now: Timestamp) -> Self {
        let content = if ansi {
            raw.to_owned()
        } else {
            output::strip_ansi(raw)
        };
        let content_sha256 = crate::digest::sha256_hex(content.as_bytes());
        Self {
            content,
            captured_at: time::format_utc(now),
            content_sha256,
        }
    }
}

pub(crate) struct MemberCapture {
    pub(crate) member_id: i64,
    pub(crate) pane_id: String,
    pub(crate) lines: i64,
    pub(crate) snapshot: CaptureSnapshot,
}
pub(crate) fn write_member_capture(
    out: &mut dyn Write,
    capture: &MemberCapture,
    json: bool,
) -> Result<(), CafleetError> {
    let result = if json {
        writeln!(
            out,
            "{}",
            output::format_json(&crate::output::json::member_capture(capture))
        )
    } else {
        out.write_all(capture.snapshot.content.as_bytes())
    };
    crate::cli::output_result(result)
}

#[cfg(test)]
mod tests {
    mod recovery_deletion {
        use crate::broker::runtime as storage;
        use crate::broker::runtime::*;
        use crate::cli::member::tests::*;
        use crate::runtime::ProcessIdentity;
        use crate::runtime::RunArtifacts;
        use crate::runtime::RunLock;
        use crate::runtime::RuntimePaths;
        use crate::runtime::system::test_support::TestChild;
        use std::process::Command;
        use std::process::Stdio;

        #[test]
        fn member_deletion_waits_for_busy_pane_input_only_within_the_command_deadline() {
            let _dir = crate::runtime::test_support::short_tempdir();
            let mut conn = initialized_file_conn(&_dir);
            let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
            let (fleet, director) = create_fleet_fixture(&mut conn, "member-busy");
            let worker = register(&mut conn, fleet, "worker", Some("%9"));
            let identity = storage::database_identity(&conn).unwrap();
            let process = ProcessIdentity::current().unwrap();
            let spec = NewRun {
                runtime_path: RuntimePaths::for_run(&identity, 1)
                    .unwrap()
                    .run_dir
                    .to_str()
                    .unwrap()
                    .into(),
                native_version: None,
                coverage: Coverage::Unknown,
                owner_pid: process.pid,
                owner_start_identity: process.start_identity,
                ..crate::broker::runtime::test_support::Fixture::spec(
                    &conn, fleet, director, worker,
                )
            };
            crate::broker::runtime::test_support::create_run(&mut conn, &spec).unwrap();
            let placement = crate::broker::members::active_member(&conn, worker)
                .unwrap()
                .placement;
            let _busy = PaneLock::try_acquire(&settings.database_url, &placement)
                .unwrap()
                .expect("the test holds the pane input");
            let started = Instant::now();
            let failure = delete(
                &mut conn,
                &settings,
                worker,
                false,
                Deadline::until(started + Duration::from_millis(300)),
            )
            .unwrap_err();
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "{:?}",
                started.elapsed()
            );
            assert_eq!(
                failure.message(),
                format!(
                    "member {worker}'s pane input remained busy for 5 seconds; member was not deleted."
                )
            );
            assert!(
                broker::active_member_fleet(&conn, worker)
                    .unwrap()
                    .is_some()
            );
        }

        #[test]
        fn runner_recovery_member_deletion_finishes_terminal_work_and_preserves_a_foreign_epoch() {
            for scenario in ["terminal", "epoch"] {
                run_case(scenario);
            }
        }

        fn run_case(scenario: &str) {
            let dir = crate::runtime::test_support::short_tempdir();
            let log = dir.path().join("child.log");
            let file = std::fs::File::create(&log).unwrap();
            let started = Instant::now();
            let cleanup = started + Duration::from_secs(6);
            let mut child = TestChild::new(
                Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        runner_recovery_member_deletion_child_path(),
                        "--ignored",
                        "--nocapture",
                    ])
                    .env("CAFLEET_TEST_MEMBER_RECOVERY_CASE", scenario)
                    .stdin(Stdio::null())
                    .stdout(Stdio::from(file.try_clone().unwrap()))
                    .stderr(Stdio::from(file))
                    .spawn()
                    .unwrap(),
            );
            let status = child.poll_until(started + Duration::from_secs(5)).unwrap();
            if status.is_none() {
                child.terminate_until(cleanup);
            }
            let diagnostics = std::fs::read_to_string(&log).unwrap();
            assert!(
                status.is_some_and(|status| status.success()),
                "{scenario}: {status:?}\n{diagnostics}"
            );
        }

        pub(crate) fn runner_recovery_member_deletion_child_path() -> &'static str {
            test_path!(runner_recovery_member_deletion_child)
        }

        #[test]
        #[ignore = "owned isolated member-deletion helper"]
        fn runner_recovery_member_deletion_child() {
            let scenario = std::env::var("CAFLEET_TEST_MEMBER_RECOVERY_CASE").unwrap();
            assert!(matches!(scenario.as_str(), "terminal" | "epoch"));
            let _dir = crate::runtime::test_support::short_tempdir();
            let mut conn = initialized_file_conn(&_dir);
            let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
            let (fleet, director) = create_fleet_fixture(&mut conn, "member-recovery");
            let worker = register(&mut conn, fleet, "worker", Some("%9"));
            let identity = storage::database_identity(&conn).unwrap();
            let process = ProcessIdentity::current().unwrap();
            let spec = NewRun {
                backend: "claude".into(),
                runtime_path: RuntimePaths::for_run(&identity, 1)
                    .unwrap()
                    .run_dir
                    .to_str()
                    .unwrap()
                    .into(),
                resolved_mode: "default".into(),
                permission_argv_json: json!(["--permission-mode", "default"]),
                native_version: None,
                coverage: Coverage::Unknown,
                owner_pid: process.pid,
                owner_start_identity: process.start_identity.clone(),
                ..crate::broker::runtime::test_support::Fixture::spec(
                    &conn, fleet, director, worker,
                )
            };
            let run = crate::broker::runtime::test_support::create_run(&mut conn, &spec).unwrap();
            let _artifacts = RunArtifacts::create(&mut conn, run.run_id).unwrap();
            let run = storage::get_run(&conn, run.run_id).unwrap();
            let runtime_lock = RunLock::acquire(&conn, &run.owner()).unwrap().unwrap();
            let owner = runtime_lock
                .transfer_to_runner(&mut conn, &run.owner(), process)
                .unwrap();
            conn.execute("UPDATE member_runs SET status='exited',cleanup_state='complete',exit_code=0,ended_at='2026-10-26T20:00:00Z' WHERE run_id=?1",[run.run_id]).unwrap();
            drop(runtime_lock);
            let deadline = Deadline::until(Instant::now() + Duration::from_secs(2));
            let mut locked = lock_member_deletion(&mut conn, &settings, worker, deadline).unwrap();
            let placement = locked.snapshot.placement.clone();
            let database_url = settings.database_url.clone();
            let run_id = run.run_id;
            let expected_epoch = owner.owner_epoch;
            let mutation = scenario.clone();
            let terminal = scenario == "terminal";
            let runner = Rc::new(CloseRunner {
                calls: Cell::new(0),
                restore: Box::new(move || assert!(terminal)),
                check: Box::new(move || {
                    assert!(
                        PaneLock::try_acquire(&database_url, &placement)
                            .unwrap()
                            .is_none()
                    );
                    let check = crate::db::connect(&database_url).unwrap();
                    let current = storage::get_run(&check, run_id).unwrap();
                    assert_eq!(
                        current.owner_epoch, expected_epoch,
                        "a terminal no-work observation advances no owner"
                    );
                    assert_eq!(
                        check
                            .query_row(
                                "SELECT COUNT(*) FROM member_runtime_events WHERE run_id=?1",
                                [run_id],
                                |row| row.get::<_, i64>(0)
                            )
                            .unwrap(),
                        0
                    );
                    match mutation.as_str() {
                        "terminal" => {}
                        "epoch" => {
                            check
                                .execute(
                                    "UPDATE member_runs SET owner_epoch=owner_epoch+1 WHERE run_id=?1",
                                    [run_id],
                                )
                                .unwrap();
                        }
                        _ => unreachable!(),
                    }
                }),
            });
            let mux = TmuxMultiplexer::for_server(runner.clone(), CLOSE_SOCKET).bounded(deadline);
            let result = close_member(&mut conn, &settings, worker, &mut locked, &*mux, deadline);
            assert_eq!(runner.calls.get(), 1);
            if scenario == "terminal" {
                assert_eq!(result.unwrap(), "%9 (killed)");
                assert!(broker::get_member(&conn, worker, fleet).unwrap().is_none());
            } else {
                let error = match result {
                    Ok(_) => {
                        panic!(
                            "foreign {scenario} change preserves registration after the fake pane close"
                        )
                    }
                    Err(error) => error,
                };
                assert!(error.message().contains("closed"), "{error}");
                assert!(broker::get_member(&conn, worker, fleet).unwrap().is_some());
            }
            assert!(
                broker::get_member(&conn, director, fleet)
                    .unwrap()
                    .is_some()
            );
        }
    }

    use crate::broker::fleets::test_support::create_fleet_fixture;
    use crate::broker::members::test_support::register;
    use crate::broker::runtime::DeliveryMethod;
    use crate::broker::runtime::DeliveryStatus;
    use crate::cli::member::*;
    use crate::db::test_support::initialized_file_conn;
    use crate::multiplexer::CommandRunner;
    use crate::multiplexer::RunError;
    use crate::multiplexer::TmuxMultiplexer;
    use crate::pane_lock::PaneLock;
    use crate::time::Deadline;
    use clap::Parser;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Duration;
    use std::time::Instant;

    #[test]
    fn codex_member_create_reaches_pane_spawn_even_when_the_version_is_unavailable() {
        for (name, version, expected_warning) in [
            ("known version", "printf 'codex-cli 0.167.0\\n'", None),
            (
                "unavailable version",
                "exit 0",
                Some(
                    "Warning: native version unavailable for codex: codex --version printed no output.\n",
                ),
            ),
        ] {
            let dir = crate::runtime::test_support::short_tempdir();
            let mut conn = initialized_file_conn(&dir);
            let (fleet, _) = create_fleet_fixture(&mut conn, "codex-probe-bounds");
            let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
            let codex =
                format!("case \"$*\" in\n  --version)\n    {version} ;;\n  *) exit 3 ;;\nesac",);
            let tmux = "printf '%s\\n' \"$*\" >> \"$CAFLEET_TEST_PANE_LOG\"\ncase \" $* \" in *' #{window_height} '*) printf '120\\n' ;; *' display-message '*) printf 'main|@1|%%1\\n' ;; *' split-window '*) exit 1 ;; esac";
            let fleet = fleet.to_string();
            let (output, pane_calls) = crate::cli::test_support::isolated_cli_with(
                &settings,
                &[
                    "member",
                    "create",
                    "--fleet-id",
                    &fleet,
                    "--name",
                    "worker",
                    "--description",
                    "native version fixture",
                    "--coding-agent",
                    "codex",
                    "literal assignment on {database_url}",
                ],
                &[("tmux", tmux), ("codex", &codex)],
                &[("TMUX_PANE", "%1")],
            );
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.code(), Some(1), "{name}: {stderr}");
            assert!(pane_calls.contains("split-window"), "{name}: {pane_calls}");
            assert!(
                stderr.contains("runner pane spawn failed"),
                "{name}: {stderr}"
            );
            assert_eq!(
                stderr
                    .lines()
                    .find(|line| line.contains("native version unavailable")),
                expected_warning.map(str::trim_end),
                "{name}: {stderr}"
            );
        }
    }

    #[test]
    fn member_create_renders_identity_and_database_into_the_prompt_and_the_runner_argv() {
        let dir = crate::runtime::test_support::short_tempdir();
        let mut conn = initialized_file_conn(&dir);
        let (fleet, _) = create_fleet_fixture(&mut conn, "member-environment");
        let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
        let config = dir.path().join("claude config");
        std::fs::create_dir(&config).unwrap();
        let descriptor_copy = dir.path().join("descriptor-copy.json");
        let tmux = "printf '%s\\n' \"$*\" >> \"$CAFLEET_TEST_PANE_LOG\"\ncase \" $* \" in\n  *' #{window_height} '*) printf '120\\n' ;;\n  *' display-message '*) printf 'main|@1|%%1\\n' ;;\n  *' split-window '*)\n    while [ $# -gt 0 ]; do\n      if [ \"$1\" = --descriptor ]; then\n        IFS= read -r line < \"$2\" || true\n        printf '%s' \"$line\" > \"$CAFLEET_TEST_DESCRIPTOR_COPY\"\n      fi\n      shift\n    done\n    exit 1 ;;\nesac";
        let claude = "printf '2.1.302 (Claude Code)\\n'";
        let fleet = fleet.to_string();
        let (output, pane_calls) = crate::cli::test_support::isolated_cli_with(
            &settings,
            &[
                "member",
                "create",
                "--fleet-id",
                &fleet,
                "--name",
                "worker",
                "--description",
                "member environment fixture",
                "--coding-agent",
                "claude",
                "allocated member {member_id} on {database_url}",
            ],
            &[("tmux", tmux), ("claude", claude)],
            &[
                ("TMUX_PANE", "%1"),
                ("CLAUDE_CONFIG_DIR", config.to_str().unwrap()),
                (
                    "CAFLEET_TEST_DESCRIPTOR_COPY",
                    descriptor_copy.to_str().unwrap(),
                ),
            ],
        );
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("runner pane spawn failed"), "{stderr}");
        let split = pane_calls
            .lines()
            .find(|line| line.contains(" split-window "))
            .unwrap_or_else(|| panic!("the runner pane was requested: {pane_calls}"));
        let database_url = format!(
            "sqlite:///{}",
            std::fs::canonicalize(conn.path().unwrap())
                .unwrap()
                .display()
        );
        assert!(
            split.contains(&format!(
                " --database-url {database_url} __member-run --descriptor "
            )),
            "{split}"
        );
        let descriptor: crate::runtime::LaunchDescriptor =
            serde_json::from_slice(&std::fs::read(&descriptor_copy).unwrap()).unwrap();
        let member_id = descriptor.identity.member_id.to_string();
        assert!(
            descriptor
                .spawn
                .argv
                .contains(&format!("allocated member {member_id} on {database_url}")),
            "{:?}",
            descriptor.spawn.argv
        );
        let pane_name = format!("{member_id} - worker");
        assert!(
            descriptor
                .spawn
                .argv
                .windows(2)
                .any(|pair| pair[0] == "--name" && pair[1] == pane_name),
            "{:?}",
            descriptor.spawn.argv
        );
        assert_eq!(
            descriptor.spawn.environment,
            vec![(
                "CLAUDE_CONFIG_DIR".to_owned(),
                config.to_str().unwrap().to_owned()
            )]
        );
    }

    const EXTERNAL_MEMBER_ENV: &str = "CAFLEET_TEST_EXTERNAL_MEMBER_CONFIG";

    fn external_member_monotonic_ns() -> u64 {
        let time = rustix::time::clock_gettime_dynamic(rustix::time::DynamicClockId::Known(
            rustix::time::ClockId::Monotonic,
        ))
        .unwrap();
        let seconds = u64::try_from(time.tv_sec).unwrap();
        let nanos = u64::try_from(time.tv_nsec).unwrap();
        assert!(nanos < 1_000_000_000);
        seconds
            .checked_mul(1_000_000_000)
            .unwrap()
            .checked_add(nanos)
            .unwrap()
    }

    fn external_member_pause(until: Instant) {
        assert!(
            Instant::now() < until,
            "original external member fixture deadline"
        );
        std::thread::sleep(
            Duration::from_millis(2).min(until.saturating_duration_since(Instant::now())),
        );
    }

    fn external_member_private_json(path: &std::path::Path, value: &Value) {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let bytes = serde_json::to_vec(value).unwrap();
        let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap()).unwrap();
        let publication = (|| -> std::io::Result<()> {
            file.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
            file.write_all(&bytes)?;
            file.as_file().sync_all()?;
            std::fs::hard_link(file.path(), path)
        })();
        let cleanup = file.close();
        assert!(
            publication.is_ok() && cleanup.is_ok(),
            "owned private JSON publication={publication:?}; temporary cleanup={cleanup:?}"
        );
    }

    fn external_member_expiration(until: Instant) -> u64 {
        let mono = external_member_monotonic_ns();
        let sampled = Instant::now();
        mono.checked_add(
            u64::try_from(
                until
                    .checked_duration_since(sampled)
                    .filter(|remaining| !remaining.is_zero())
                    .expect("original member bound remains live")
                    .as_nanos(),
            )
            .unwrap(),
        )
        .unwrap()
    }

    fn external_member_deadline(expiration: u64) -> Deadline {
        let before = Instant::now();
        let remaining = expiration
            .checked_sub(external_member_monotonic_ns())
            .filter(|value| *value > 0)
            .expect("the original parent expiration remains live");
        Deadline::until(before + Duration::from_nanos(remaining))
    }

    pub(crate) fn external_input_member_child_path() -> &'static str {
        test_path!(external_input_member_child)
    }

    #[test]
    #[ignore = "owned member command subprocess entry"]
    fn external_input_member_child() {
        let path = std::path::PathBuf::from(
            std::env::var_os(EXTERNAL_MEMBER_ENV)
                .expect("explicit private member subprocess configuration"),
        );
        let config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let setup_expiration = config["setup_expiration"].as_u64().unwrap();
        let setup_deadline = external_member_deadline(setup_expiration);
        let database = crate::db::database_path(config["database_url"].as_str().unwrap()).unwrap();
        let settings = Settings::for_database(std::path::Path::new(database));
        let mut conn = crate::db::connect(&settings.database_url).unwrap();
        external_member_private_json(&path.with_extension("ready"), &json!({"ready":true}));
        while !path.with_extension("continue").exists() {
            external_member_pause(setup_deadline.instant());
        }
        let released: Value =
            serde_json::from_slice(&std::fs::read(path.with_extension("continue")).unwrap())
                .unwrap();
        let expiration = released["expiration"].as_u64().unwrap();
        assert!(
            expiration <= setup_expiration,
            "command expiration retains the original outer bound"
        );
        let deadline = external_member_deadline(expiration);
        let member_id = config["member_id"].as_i64().unwrap();
        let director_member_id = config["director_member_id"].as_i64().unwrap();
        let json = config["json"].as_bool().unwrap();
        let result = match config["action"].as_str().unwrap() {
            "prompt" => run(
                &mut conn,
                &settings,
                MemberCommand::Prompt {
                    member_id,
                    director_member_id,
                    text: config["literal"].as_str().unwrap().into(),
                    json,
                },
                deadline,
            ),
            "exec" => run(
                &mut conn,
                &settings,
                MemberCommand::Exec {
                    member_id,
                    director_member_id,
                    body: ExecBodyArgs {
                        command: Some(config["literal"].as_str().unwrap().into()),
                        file: None,
                    },
                    json,
                },
                deadline,
            ),
            "show" => run(
                &mut conn,
                &settings,
                MemberCommand::Show { member_id, json },
                deadline,
            ),
            "input_show" => crate::cli::runtime::input(
                &mut conn,
                &settings,
                crate::cli::runtime::InputCommand::Show {
                    input_id: config["input_id"].as_i64().unwrap(),
                    json,
                },
                deadline,
            ),
            other => panic!("unknown owned member subprocess action: {other}"),
        };
        match result {
            Ok(()) => std::process::exit(0),
            Err(cause) => {
                eprintln!("Error: {cause}");
                std::process::exit(cause.exit_code());
            }
        }
    }

    struct ExternalMemberChild {
        child: crate::runtime::system::test_support::TestChild,
        until: Instant,
    }
    impl Drop for ExternalMemberChild {
        fn drop(&mut self) {
            self.child.terminate_until(self.until);
        }
    }

    fn external_member_invoke(
        fixture: &crate::runtime::service::test_support::ServiceFixture,
        action: &str,
        literal: &str,
        json: bool,
        lose_stdout: bool,
        input_id: Option<i64>,
        outer: Instant,
    ) -> (std::process::ExitStatus, String, String) {
        use std::io::Read;
        use std::process::Command;
        use std::process::Stdio;
        use std::sync::atomic::AtomicU64;
        use std::sync::atomic::Ordering;
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let path = fixture.fixture._dir.path().join(format!(
            "external-member-{}.json",
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let setup_expiration = external_member_expiration(outer);
        external_member_private_json(
            &path,
            &json!({
                "database_url":format!("sqlite:///{}", fixture.fixture.conn.path().unwrap()),
                "member_id":fixture.fixture.run.member_id,
                "director_member_id":fixture.fixture.run.director_member_id,
                "literal":literal,"action":action,
                "json":json,"input_id":input_id,"setup_expiration":setup_expiration,
            }),
        );
        let mut owned = ExternalMemberChild {
            child: crate::runtime::system::test_support::TestChild::new(
                Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        external_input_member_child_path(),
                        "--ignored",
                        "--nocapture",
                        "--test-threads=1",
                        "--quiet",
                    ])
                    .env(EXTERNAL_MEMBER_ENV, &path)
                    .env("RUST_BACKTRACE", "0")
                    .env("PATH", fixture.fixture._dir.path())
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap(),
            ),
            until: outer,
        };
        while !path.with_extension("ready").exists() {
            assert!(
                owned.child.try_wait().unwrap().is_none(),
                "owned member reaches its command-ready gate"
            );
            external_member_pause(outer);
        }
        if lose_stdout {
            drop(
                owned
                    .child
                    .stdout
                    .take()
                    .expect("owned stdout consumer closes after child entry"),
            );
        }
        let command_started = Instant::now();
        let command_until = (command_started + Duration::from_secs(5)).min(outer);
        let expiration = external_member_expiration(command_until).min(setup_expiration);
        external_member_private_json(
            &path.with_extension("continue"),
            &json!({"expiration":expiration}),
        );
        let status = owned.child.poll_until(command_until).unwrap();
        let command_elapsed = command_started.elapsed();
        if status.is_none() {
            owned.child.terminate_until(outer);
        }
        let status = status.unwrap_or_else(|| panic!(
            "owned member exceeded its original command deadline: elapsed={command_elapsed:?}; budget={:?}",
            command_until.duration_since(command_started)));
        let stdout = if lose_stdout {
            assert!(owned.child.stdout.is_none());
            String::new()
        } else {
            let mut bytes = Vec::new();
            owned
                .child
                .stdout
                .as_mut()
                .unwrap()
                .take(16385)
                .read_to_end(&mut bytes)
                .unwrap();
            assert!(bytes.len() <= 16384);
            String::from_utf8(bytes).unwrap()
        };
        let mut stderr = Vec::new();
        owned
            .child
            .stderr
            .as_mut()
            .unwrap()
            .take(16385)
            .read_to_end(&mut stderr)
            .unwrap();
        assert!(stderr.len() <= 16384);
        (status, stdout, String::from_utf8(stderr).unwrap())
    }

    fn external_member_input_ids(conn: &Connection, run_id: i64) -> Vec<i64> {
        conn.prepare(
            "SELECT input_id FROM member_input_operations WHERE run_id=?1 ORDER BY input_id",
        )
        .unwrap()
        .query_map([run_id], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
    }

    fn external_member_json(stdout: &str) -> Value {
        serde_json::from_str(
            stdout
                .lines()
                .find(|line| line.starts_with('{'))
                .expect("actual member JSON output"),
        )
        .unwrap()
    }

    #[test]
    fn wrapped_uncertain_prompt_and_exec_errors_name_the_recorded_cause_and_method() {
        use crate::runtime::SubmissionResult;
        use crate::runtime::SubmissionStage;
        use crate::runtime::SubmissionStatus;
        let uncertain = |cause: Option<&str>, method| SubmissionResult {
            status: SubmissionStatus::Uncertain,
            input_id: Some(9),
            stage: SubmissionStage::Partial,
            output_seq: Some(4),
            reason: cause.map(str::to_owned),
            delivery: Some(DeliveryProjection {
                status: DeliveryStatus::Uncertain,
                method,
                reason: None,
            }),
        };
        for label in ["prompt", "native command"] {
            assert_eq!(
                wrapped_delivery_refusal(
                    label,
                    110,
                    &uncertain(Some("manual_input"), Some(DeliveryMethod::Profile))
                ),
                format!(
                    "{label} delivery to member 110 is uncertain: manual_input (method=profile)"
                )
            );
        }
        assert_eq!(
            wrapped_delivery_refusal(
                "native command",
                110,
                &uncertain(Some("write_failed"), Some(DeliveryMethod::Fallback))
            ),
            "native command delivery to member 110 is uncertain: write_failed (method=fallback)"
        );
        assert_eq!(
            wrapped_delivery_refusal("prompt", 110, &uncertain(None, None)),
            "prompt delivery to member 110 is uncertain",
            "a cause-less receipt without a recorded method adds neither"
        );
    }

    fn assert_over_limit_dispatch(action: &str, framing: &str) {
        use crate::runtime::service::test_support::input_service::*;

        let (unit, display_unit, literal, prompt_size) = if framing == "plain" {
            ("bytes", "bytes", "ああ", 6)
        } else {
            assert_eq!(framing, "bracketed_paste");
            ("scalars", "characters", "ああああ", 4)
        };
        with_input_service_catalog(
            |catalog| {
                for operation in ["prompt", "exec"] {
                    let plan = &mut catalog["codex"]["profile"]["capabilities"]["composer"]["submission"]
                        [operation];
                    plan["literal_framing"] = json!(framing);
                    plan["plain_literal_limit"] = json!({"unit":unit,"max":3});
                }
            },
            |fixture, outer| {
                let run = &fixture.fixture.run;
                let (run_id, member_id) = (run.run_id, run.member_id);
                let before = external_member_input_ids(&fixture.fixture.conn, run_id);
                let (status, stdout, stderr) =
                    external_member_invoke(fixture, action, literal, true, false, None, outer);
                assert_eq!(status.code(), Some(1), "{stdout:?}; {stderr:?}");
                assert_eq!(
                    stdout, "\nrunning 1 test\n",
                    "only the child test harness writes stdout"
                );
                assert_eq!(
                    external_member_input_ids(&fixture.fixture.conn, run_id),
                    before,
                    "an immediate limit refusal reserves no input"
                );
                input_service_barrier(fixture, outer);
                let records = input_service_records(fixture);
                assert_eq!(records.len(), 1, "{records:?}");
                assert_eq!(records[0]["line"], "barrier");
                let (label, size) = match action {
                    "prompt" => ("prompt", prompt_size),
                    "exec" => ("native command", prompt_size + 2),
                    _ => panic!("an ordinary dispatch operation is required"),
                };
                let reason = if framing == "plain" {
                    "the codex profile has no bracketed-paste delivery"
                } else {
                    "the native CLI has not enabled bracketed paste"
                };
                let mut lines = stderr.lines();
                assert_eq!(
                    lines.next(),
                    Some(format!(
                        "Error: {label} was not dispatched to member {member_id}: the input is {size} {display_unit}, above the codex plain-input limit of 3 {display_unit}, and {reason}"
                    ).as_str()),
                    "{stderr}"
                );
                let context = lines
                    .next()
                    .expect("a dispatch refusal retains run and operation context");
                let prefix = format!("run_id={run_id} operation_key=\"{action}:{run_id}:");
                let random = context
                    .strip_prefix(&prefix)
                    .expect("the actual command supplies its scoped input context")
                    .strip_suffix('"')
                    .expect("the operation key is JSON quoted");
                assert_eq!(random.len(), 64);
                assert!(random.bytes().all(|byte| byte.is_ascii_hexdigit()));
                assert_eq!(lines.next(), None);
            },
        );
    }

    #[test]
    fn over_limit_dispatch_names_the_command_counts_its_prefix_and_states_the_limit_cause() {
        for (action, framing) in [
            ("prompt", "plain"),
            ("exec", "plain"),
            ("prompt", "bracketed_paste"),
            ("exec", "bracketed_paste"),
        ] {
            assert_over_limit_dispatch(action, framing);
        }
    }

    #[test]
    fn possible_io_refusals_keep_their_category_instead_of_claiming_no_dispatch() {
        use crate::runtime::{SubmissionResult, SubmissionStage, SubmissionStatus};

        let cause = "the input is 6 bytes, above the codex plain-input limit of 3 bytes, and the codex profile has no bracketed-paste delivery";
        for label in ["prompt", "native command"] {
            for (status, description) in [
                (SubmissionStatus::Uncertain, "uncertain"),
                (SubmissionStatus::Rejected, "rejected"),
            ] {
                for stage in [
                    SubmissionStage::Unknown,
                    SubmissionStage::Partial,
                    SubmissionStage::Submitted,
                ] {
                    let result = SubmissionResult {
                        status,
                        input_id: Some(9),
                        stage,
                        output_seq: Some(4),
                        reason: Some(cause.into()),
                        delivery: Some(DeliveryProjection {
                            status: DeliveryStatus::Uncertain,
                            method: Some(DeliveryMethod::Profile),
                            reason: None,
                        }),
                    };
                    assert_eq!(
                        wrapped_delivery_refusal(label, 110, &result),
                        format!(
                            "{label} delivery to member 110 is {description}: {cause} (method=profile)"
                        )
                    );
                }
            }
        }
    }

    #[test]
    fn external_input_member_prompt_exec_route_raw_commands_and_print_actual_durable_ids() {
        use crate::broker::runtime as storage;
        crate::runtime::service::test_support::input_service::with_input_service(
            |fixture, outer| {
                let run =
                    storage::get_run(&fixture.fixture.conn, fixture.fixture.run.run_id).unwrap();
                let member =
                    crate::broker::get_member(&fixture.fixture.conn, run.member_id, run.fleet_id)
                        .unwrap()
                        .unwrap();
                let placement = &member.placement;
                let pane = placement.mux_pane_id.as_deref().unwrap();
                for (action, kind, json) in [
                    ("prompt", storage::InputKind::Prompt, true),
                    ("exec", storage::InputKind::Exec, false),
                ] {
                    crate::runtime::service::test_support::input_service::input_service_composer(
                        fixture, outer,
                    );
                    let before = external_member_input_ids(&fixture.fixture.conn, run.run_id);
                    let literal = format!("member {action} λ json={json}");
                    let (status, stdout, stderr) =
                        external_member_invoke(fixture, action, &literal, json, false, None, outer);
                    assert!(
                        status.success(),
                        "actual {action} failed: {status}; stdout={stdout:?}; stderr={stderr:?}"
                    );
                    assert!(stderr.is_empty(), "{stderr}");
                    let after = external_member_input_ids(&fixture.fixture.conn, run.run_id);
                    assert_eq!(after.len(), before.len() + 1);
                    assert_eq!(&after[..before.len()], before);
                    let row =
                        storage::get_input(&fixture.fixture.conn, *after.last().unwrap()).unwrap();
                    assert_eq!(row.kind, kind);
                    assert_eq!(row.state, storage::InputState::Accepted);
                    let prefix = format!("{}:{}:", kind.as_str(), run.run_id);
                    let random = row
                        .operation_key
                        .strip_prefix(&prefix)
                        .expect("one explicit invocation key");
                    assert_eq!(random.len(), 64);
                    assert!(
                        random
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                    );
                    let payload =
                        json!({"kind":kind.as_str(),"literal":literal,"run_id":run.run_id});
                    let digest = crate::digest::sha256_hex(&serde_json::to_vec(&payload).unwrap());
                    assert_eq!(
                        row.payload_digest, digest,
                        "Exec binds the raw command before the native prefix"
                    );
                    if json {
                        let expected = if action == "prompt" {
                            format!(
                                "{{\"member_id\":{},\"pane_id\":{},\"text\":{},\"input_id\":{},\"delivery\":{{\"status\":\"submitted\",\"method\":\"profile\",\"reason\":null}}}}",
                                run.member_id,
                                serde_json::to_string(pane).unwrap(),
                                serde_json::to_string(&literal).unwrap(),
                                row.input_id
                            )
                        } else {
                            format!(
                                "{{\"member_id\":{},\"pane_id\":{},\"coding_agent\":{},\"command\":{},\"dispatched\":true,\"input_id\":{},\"delivery\":{{\"status\":\"submitted\",\"method\":\"profile\",\"reason\":null}}}}",
                                run.member_id,
                                serde_json::to_string(pane).unwrap(),
                                serde_json::to_string(&placement.coding_agent).unwrap(),
                                serde_json::to_string(&literal).unwrap(),
                                row.input_id
                            )
                        };
                        assert_eq!(
                            stdout.lines().find(|line| line.starts_with('{')).unwrap(),
                            expected
                        );
                    } else {
                        let original = if action == "prompt" {
                            format!(
                                "Sent prompt {literal:?} to member {} ({pane}).",
                                member.name
                            )
                        } else {
                            format!(
                                "Dispatched native command to member {} ({pane}). Inspect the pane for its result.",
                                run.member_id
                            )
                        };
                        assert!(
                            stdout.contains(&format!(
                                "{original}\nDelivery: status=submitted method=profile reason=-\nInput: {}\n",
                                row.input_id
                            )),
                            "{stdout:?}"
                        );
                    }
                    let line = if action == "exec" {
                        format!("! {literal}")
                    } else {
                        literal.clone()
                    };
                    crate::runtime::service::test_support::input_service::wait_input_service_record(
                        fixture, &line, outer,
                    );
                    crate::runtime::service::test_support::input_service::input_service_barrier(
                        fixture, outer,
                    );
                    assert_eq!(
                    crate::runtime::service::test_support::input_service::input_service_records(fixture)
                        .iter()
                        .filter(|record| record["line"] == line)
                        .count(),
                    1
                    );
                    assert_eq!(
                        storage::get_input(&fixture.fixture.conn, row.input_id).unwrap(),
                        row
                    );
                }
            },
        );
    }

    #[test]
    fn external_input_member_lost_stdout_keeps_discoverable_receipt_and_same_key_never_retypes() {
        use crate::broker::runtime as storage;
        use crate::runtime::SubmissionStatus;
        use crate::runtime::SubmitInput;
        use crate::runtime::submit_wrapped_input;
        crate::runtime::service::test_support::input_service::with_input_service(
            |fixture, outer| {
                let run =
                    storage::get_run(&fixture.fixture.conn, fixture.fixture.run.run_id).unwrap();
                let before = external_member_input_ids(&fixture.fixture.conn, run.run_id);
                let literal = "member output loss λ";
                let (status, stdout, stderr) =
                    external_member_invoke(fixture, "prompt", literal, true, true, None, outer);
                assert_eq!(
                    status.code(),
                    Some(0),
                    "a closed reader ends the output, not the command: {stderr}"
                );
                assert!(stdout.is_empty());
                assert!(stderr.is_empty(), "{stderr}");
                let ids = external_member_input_ids(&fixture.fixture.conn, run.run_id);
                assert_eq!(ids.len(), before.len() + 1);
                let row = storage::get_input(&fixture.fixture.conn, *ids.last().unwrap()).unwrap();
                assert_eq!(row.state, storage::InputState::Accepted);
                let (status, stdout, stderr) =
                    external_member_invoke(fixture, "show", "", true, false, None, outer);
                assert!(status.success(), "{status}; {stderr}");
                let shown = external_member_json(&stdout);
                assert!(
                    shown["runtime"]["unresolved_input_ids"]
                        .as_array()
                        .unwrap()
                        .contains(&json!(row.input_id))
                );
                assert_eq!(shown["runtime"]["observation_probe"], "answered", "{shown}");
                assert_eq!(
                    shown["runtime"]["observation"]
                        .as_object()
                        .unwrap_or_else(|| panic!("a live runner answers its observation: {shown}"))
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>(),
                    [
                        "visibility",
                        "eligibility",
                        "degraded",
                        "diagnostic",
                        "writer_diagnostic",
                        "pending_count",
                        "gap_count",
                        "gap_open_since",
                        "geometry"
                    ]
                );
                assert_eq!(shown["runtime"]["observation_error"], Value::Null);
                let (status, stdout, stderr) =
                    external_member_invoke(fixture, "show", "", false, false, None, outer);
                assert!(status.success(), "{status}; {stderr}");
                let runtime_line = stdout
                    .lines()
                    .find(|line| line.contains(" observation="))
                    .unwrap_or_else(|| panic!("the text runtime line carries the probe: {stdout}"));
                let observed = runtime_line.rsplit_once(" observation=").unwrap().1;
                assert!(
                    !["-", "unavailable", "pending"].contains(&observed),
                    "an answered probe renders its eligibility: {runtime_line}"
                );
                let (status, stdout, stderr) = external_member_invoke(
                    fixture,
                    "input_show",
                    "",
                    true,
                    false,
                    Some(row.input_id),
                    outer,
                );
                assert!(status.success(), "{status}; {stderr}");
                let discovered = external_member_json(&stdout);
                assert_eq!(discovered["input"]["input_id"], row.input_id);
                assert_eq!(discovered["input"]["operation_key"], row.operation_key);
                assert_eq!(discovered["input"]["state"], "accepted");
                let member =
                    crate::broker::get_member(&fixture.fixture.conn, run.member_id, run.fleet_id)
                        .unwrap()
                        .unwrap();
                let placement = member.placement;
                let settings = Settings::for_database(std::path::Path::new(
                    fixture.fixture.conn.path().unwrap(),
                ));
                let request = SubmitInput {
                    operation_key: row.operation_key.clone(),
                    input_kind: row.kind,
                    literal: literal.into(),
                };
                let result = submit_wrapped_input(
                    &mut fixture.fixture.conn,
                    &settings,
                    &run,
                    &placement,
                    &request,
                    Deadline::until(outer),
                )
                .unwrap();
                assert_eq!(result.status, SubmissionStatus::Accepted);
                assert_eq!(result.input_id, Some(row.input_id));
                assert_eq!(
                    storage::get_input(&fixture.fixture.conn, row.input_id).unwrap(),
                    row
                );
                crate::runtime::service::test_support::input_service::wait_input_service_record(
                    fixture, literal, outer,
                );
                crate::runtime::service::test_support::input_service::input_service_barrier(
                    fixture, outer,
                );
                assert_eq!(
                    crate::runtime::service::test_support::input_service::input_service_records(
                        fixture
                    )
                    .iter()
                    .filter(|record| record["line"] == literal)
                    .count(),
                    1
                );
            },
        );
    }

    fn fixture(pane: Option<&str>) -> (tempfile::TempDir, Connection, Settings, i64, i64, i64) {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = initialized_file_conn(&dir);
        let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
        let (fleet, director) = create_fleet_fixture(&mut conn, "deletion");
        let worker = register(&mut conn, fleet, "worker", pane);
        (dir, conn, settings, fleet, director, worker)
    }

    const CLOSE_SOCKET: &str = "/tmp/tmux-1000/default";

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

        /// Counts and checks the pane close; the window restoration that follows it lists a
        /// single-column window, which needs no equalization.
        fn run(&self, argv: &[String]) -> Result<String, RunError> {
            let restoration = [
                "tmux",
                "-S",
                CLOSE_SOCKET,
                "list-panes",
                "-t",
                "@1",
                "-F",
                "#{pane_id}|#{pane_left}",
            ];
            if argv == restoration {
                (self.restore)();
                return Ok("%0|0\n".into());
            }
            assert_eq!(argv, &["tmux", "-S", CLOSE_SOCKET, "kill-pane", "-t", "%9"]);
            self.calls.set(self.calls.get() + 1);
            (self.check)();
            Ok(String::new())
        }
    }

    #[test]
    fn deletion_reloads_a_published_pending_pane_and_retains_ownership_through_completion() {
        use rusqlite::hooks::AuthAction;
        use rusqlite::hooks::AuthContext;
        use rusqlite::hooks::Authorization;
        use rusqlite::hooks::TransactionOperation;
        for expire_after_close in [false, true] {
            let (_dir, mut conn, settings, fleet, director, worker) = fixture(None);
            let path = conn.path().unwrap().to_owned();
            let mut published = false;
            conn.authorizer(Some(move |context: AuthContext<'_>| {
                if !published
                    && matches!(
                        context.action,
                        AuthAction::Transaction {
                            operation: TransactionOperation::Begin
                        }
                    )
                {
                    published = true;
                    Connection::open(&path)
                        .unwrap()
                        .execute(
                            "UPDATE member_placements SET mux_pane_id='%9', mux_window_id=COALESCE(mux_window_id, '@1'), mux_window_name=COALESCE(mux_window_name, 'main') WHERE member_id=?1",
                            [worker],
                        )
                        .unwrap();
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
                    crate::db::connect(&url)
                        .unwrap()
                        .execute_batch("BEGIN IMMEDIATE; ROLLBACK;")
                        .expect("pane close holds no SQLite writer transaction");
                    if expire_after_close {
                        std::thread::sleep(Duration::from_millis(510));
                    }
                }),
            });
            let mux = TmuxMultiplexer::for_server(runner.clone(), CLOSE_SOCKET);
            assert_eq!(
                close_member(&mut conn, &settings, worker, &mut locked, &mux, deadline).unwrap(),
                "%9 (killed)"
            );
            assert_eq!(runner.calls.get(), 1);
            assert_eq!(restored.get(), !expire_after_close);
            assert!(broker::get_member(&conn, worker, fleet).unwrap().is_none());
            assert!(
                broker::get_member(&conn, director, fleet)
                    .unwrap()
                    .is_some()
            );
            let placement = locked.snapshot.placement.clone();
            assert!(
                PaneLock::try_acquire(&settings.database_url, &placement)
                    .unwrap()
                    .is_none()
            );
            drop(locked);
            assert!(
                PaneLock::acquire_released(&settings.database_url, &placement)
                    .unwrap()
                    .is_some()
            );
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
        let mux = TmuxMultiplexer::for_server(runner.clone(), CLOSE_SOCKET).bounded(deadline);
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
    fn root_targets_and_invalid_native_input_fail_before_multiplexer_effects() {
        let (_dir, mut conn, settings, _, director, worker) = fixture(None);
        assert!(
            prompt(
                &mut conn,
                &settings,
                director,
                "body",
                false,
                Deadline::new()
            )
            .unwrap_err()
            .to_string()
            .contains("Director's own pane")
        );
        assert!(
            exec(
                &mut conn,
                &settings,
                director,
                "echo literal",
                false,
                Deadline::new()
            )
            .unwrap_err()
            .to_string()
            .contains("Director's own pane")
        );
        assert!(lock_member_deletion(&mut conn, &settings, director, Deadline::new()).is_err());
        assert!(
            prompt(
                &mut conn,
                &settings,
                worker,
                "two\nlines",
                false,
                Deadline::new()
            )
            .is_err()
        );
        let pending = crate::broker::members::active_member(&conn, worker).unwrap();
        assert!(require_pane(&pending, "capture").is_err());
    }

    #[test]
    fn backend_inheritance_and_explicit_selection_preserve_required_stored_values() {
        let (_dir, conn, _, fleet, director, _) = fixture(None);
        assert_eq!(
            resolve_coding_agent(&conn, fleet, director, None).unwrap(),
            CodingAgent::Claude
        );
        assert_eq!(
            resolve_coding_agent(&conn, fleet, director, Some(CodingAgent::Codex)).unwrap(),
            CodingAgent::Codex
        );
        conn.execute(
            "UPDATE member_placements SET coding_agent='broken' WHERE member_id=?1",
            [director],
        )
        .unwrap();
        assert!(resolve_coding_agent(&conn, fleet, director, None).is_err());
    }

    mod launch_policy {
        use crate::cli::CliArgs;
        use crate::cli::Command;
        use crate::cli::member;
        use crate::cli::member::tests::*;
        use crate::coding_agent::CodingAgent;
        use crate::db::test_support::initialized_file_conn;
        use crate::db::test_support::table_snapshot;

        fn invalid_creation(backend: CodingAgent, extra: &[String]) -> CafleetError {
            let mut extra = extra.to_vec();
            extra.push("literal assignment".into());
            invalid_creation_with_body(backend, &extra)
        }

        fn invalid_creation_with_body(backend: CodingAgent, extra: &[String]) -> CafleetError {
            let dir = crate::runtime::test_support::short_tempdir();
            let mut conn = initialized_file_conn(&dir);
            let (fleet, _) = crate::broker::fleets::test_support::create_fleet_fixture(
                &mut conn,
                "invalid-launch-fixture",
            );
            let mut arguments = create_arguments()
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>();
            arguments[4] = fleet.to_string();
            arguments.extend(["--coding-agent".into(), backend.name().into()]);
            arguments.extend_from_slice(extra);
            let Command::Member(command) = CliArgs::try_parse_from(arguments).unwrap().command
            else {
                panic!("member command expected")
            };
            let before = table_snapshot(&conn, |_| true);
            let identity = crate::broker::runtime::database_identity(&conn).unwrap();
            let paths = crate::runtime::RuntimePaths::for_run(&identity, 1).unwrap();
            let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
            let failure = member::run(&mut conn, &settings, command, crate::time::Deadline::new())
                .expect_err("invalid launch must fail");
            assert!(
                matches!(failure, CafleetError::Usage(_)),
                "{}",
                failure.message()
            );
            assert_eq!(table_snapshot(&conn, |_| true), before);
            assert!(!paths.run_dir.exists());
            failure
        }

        fn create_arguments() -> Vec<&'static str> {
            vec![
                "cafleet",
                "member",
                "create",
                "--fleet-id",
                "1",
                "--name",
                "worker",
                "--description",
                "policy fixture",
            ]
        }

        #[test]
        fn runtime_policy_parser_keeps_omitted_selection_and_model_effort_boundaries() {
            let mut arguments = create_arguments();
            arguments.extend([
                "--coding-agent",
                "codex",
                "--model",
                "fixture-model",
                "--effort",
                "high",
                "literal '$x' `text` assignment",
            ]);
            let Command::Member(member::MemberCommand::Create(member::CreateArgs {
                coding_agent,
                model,
                effort,
                ..
            })) = CliArgs::try_parse_from(arguments).unwrap().command
            else {
                panic!("member create expected")
            };
            assert_eq!(coding_agent, Some(crate::coding_agent::CodingAgent::Codex));
            assert_eq!(model.as_deref(), Some("fixture-model"));
            assert_eq!(effort.as_deref(), Some("high"));
        }

        #[test]
        fn runtime_policy_invalid_launch_selection_has_usage_diagnostics_before_creation_effects() {
            let backend = CodingAgent::Codex;
            let failure = invalid_creation(
                backend,
                &[
                    "--permission-mode".into(),
                    "unsupported-fixture-mode".into(),
                ],
            );
            assert!(failure.message().contains(backend.name()));
            for choice in backend.policy_choices() {
                assert!(failure.message().contains(choice));
            }
        }

        #[test]
        fn unknown_fleet_fails_like_other_fleet_commands_before_multiplexer_resolution() {
            let dir = crate::runtime::test_support::short_tempdir();
            let mut conn = initialized_file_conn(&dir);
            let mut arguments = create_arguments()
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>();
            arguments[4] = "999".into();
            arguments.push("literal assignment".into());
            let Command::Member(command) = CliArgs::try_parse_from(arguments).unwrap().command
            else {
                panic!("member command expected")
            };
            let before = table_snapshot(&conn, |_| true);
            let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
            let failure = member::run(&mut conn, &settings, command, crate::time::Deadline::new())
                .expect_err("unknown fleet must fail");
            assert!(
                matches!(failure, CafleetError::App(_)),
                "{}",
                failure.message()
            );
            assert_eq!(failure.message(), "fleet '999' not found.");
            assert_eq!(failure.exit_code(), 1);
            assert_eq!(table_snapshot(&conn, |_| true), before);
        }
    }

    mod press {
        use crate::cli::CliArgs;
        use crate::cli::Command;
        use crate::cli::member;
        use crate::cli::member::tests::*;

        #[test]
        fn press_cli_preserves_keys_after_the_ordinary_option_separator() {
            assert!(CliArgs::try_parse_from(["cafleet", "member", "show", "42"]).is_ok());
            let result = CliArgs::try_parse_from([
                "cafleet",
                "member",
                "press",
                "--json",
                "--from-member-id",
                "7",
                "42",
                "--",
                "-",
                "+",
                ";",
                "A",
                "Ctrl+A",
                "Shift+Tab",
            ]);
            match result
                .unwrap_or_else(|cause| panic!("press parse: {cause}"))
                .command
            {
                Command::Member(member::MemberCommand::Press {
                    member_id,
                    director_member_id,
                    keys,
                    json,
                }) => {
                    assert_eq!(member_id, 42);
                    assert_eq!(director_member_id, 7);
                    assert!(json);
                    assert_eq!(keys, ["-", "+", ";", "A", "Ctrl+A", "Shift+Tab"]);
                }
                _ => panic!("press has its dedicated command arm"),
            }
            for arguments in [
                vec![
                    "cafleet",
                    "member",
                    "press",
                    "--from-member-id",
                    "7",
                    "0",
                    "Enter",
                ],
                vec!["cafleet", "member", "press", "--from-member-id", "7", "42"],
                vec!["cafleet", "member", "press", "42", "Enter"],
                vec![
                    "cafleet",
                    "member",
                    "press",
                    "--from-member-id",
                    "0",
                    "42",
                    "Enter",
                ],
            ] {
                match CliArgs::try_parse_from(arguments) {
                    Ok(_) => panic!("press requires a positive member, a positive caller and keys"),
                    Err(cause) => assert_eq!(cause.exit_code(), 2),
                }
            }
        }
    }

    mod create_validation_order {
        use crate::cli::CliArgs;
        use crate::cli::Command;
        use crate::cli::member::tests::*;
        use crate::coding_agent::CodingAgent;
        use crate::db::test_support::table_snapshot;
        use crate::pane_lock::LayoutLock;

        enum FleetState {
            Unknown,
            Deleted,
            Live,
        }

        struct InProcessCase {
            name: &'static str,
            fleet: FleetState,
            hold_layout: bool,
            arguments: &'static [&'static str],
            expected: fn(i64) -> String,
            exit_code: i32,
        }

        fn permission_mode_refusal(backend: CodingAgent, mode: &str) -> String {
            match backend.resolve_policy(Some(mode)) {
                Ok(_) => panic!("{mode} is not a {} permission mode", backend.name()),
                Err(error) => error.message().into_owned(),
            }
        }

        const IN_PROCESS_CASES: [InProcessCase; 7] = [
            InProcessCase {
                name: "an unknown fleet precedes model validation",
                fleet: FleetState::Unknown,
                hold_layout: false,
                arguments: &[
                    "--coding-agent",
                    "opencode",
                    "--model",
                    "nomodel",
                    "literal assignment",
                ],
                expected: |_| "fleet '999' not found.".into(),
                exit_code: 1,
            },
            InProcessCase {
                name: "a deleted fleet precedes model validation",
                fleet: FleetState::Deleted,
                hold_layout: false,
                arguments: &[
                    "--coding-agent",
                    "opencode",
                    "--model",
                    "nomodel",
                    "literal assignment",
                ],
                expected: |fleet| format!("fleet {fleet} is deleted"),
                exit_code: 1,
            },
            InProcessCase {
                name: "model validation precedes effort validation",
                fleet: FleetState::Live,
                hold_layout: false,
                arguments: &[
                    "--coding-agent",
                    "opencode",
                    "--model",
                    "nomodel",
                    "--effort",
                    "high",
                    "literal assignment",
                ],
                expected: |_| {
                    "--model for the opencode backend must be '<provider-id>/<model-id>' (got 'nomodel')."
                        .into()
                },
                exit_code: 2,
            },
            InProcessCase {
                name: "effort validation precedes permission-mode validation",
                fleet: FleetState::Live,
                hold_layout: false,
                arguments: &[
                    "--coding-agent",
                    "claude",
                    "--effort",
                    "bogus",
                    "--permission-mode",
                    "bogus",
                    "literal assignment",
                ],
                expected: |_| {
                    "--effort for the claude backend must be one of low, medium, high, xhigh, max (got 'bogus')."
                        .into()
                },
                exit_code: 2,
            },
            InProcessCase {
                name: "permission-mode validation precedes body validation",
                fleet: FleetState::Live,
                hold_layout: false,
                arguments: &[
                    "--coding-agent",
                    "claude",
                    "--permission-mode",
                    "bogus",
                    " \t ",
                ],
                expected: |_| permission_mode_refusal(CodingAgent::Claude, "bogus"),
                exit_code: 2,
            },
            InProcessCase {
                name: "a blank body precedes the fleet layout lock",
                fleet: FleetState::Live,
                hold_layout: true,
                arguments: &["--coding-agent", "claude", " \u{3000} "],
                expected: |_| "text may not be empty.".into(),
                exit_code: 2,
            },
            InProcessCase {
                name: "the fleet layout lock precedes placeholder validation",
                fleet: FleetState::Live,
                hold_layout: true,
                arguments: &["--coding-agent", "claude", "assignment {nope"],
                expected: |fleet| {
                    format!(
                        "fleet {fleet} pane layout remained busy for 60 seconds; member was not created."
                    )
                },
                exit_code: 1,
            },
        ];

        fn create_args(fleet: &str, extra: &[&str]) -> CreateArgs {
            let mut arguments = vec![
                "cafleet",
                "member",
                "create",
                "--fleet-id",
                fleet,
                "--name",
                "worker",
                "--description",
                "validation order fixture",
            ];
            arguments.extend_from_slice(extra);
            let Command::Member(MemberCommand::Create(args)) =
                CliArgs::try_parse_from(arguments).unwrap().command
            else {
                panic!("member create expected")
            };
            args
        }

        #[test]
        fn member_create_option_body_and_layout_checks_fail_in_code_order() {
            for case in IN_PROCESS_CASES {
                let name = case.name;
                let dir = crate::runtime::test_support::short_tempdir();
                let mut conn = initialized_file_conn(&dir);
                let (fleet, _) = create_fleet_fixture(&mut conn, "validation-order");
                if matches!(case.fleet, FleetState::Deleted) {
                    conn.execute(
                        "UPDATE fleets SET deleted_at='2026-11-27T00:00:00.000000+00:00' WHERE fleet_id=?1",
                        [fleet],
                    )
                    .unwrap();
                }
                let fleet_argument = match case.fleet {
                    FleetState::Unknown => "999".to_owned(),
                    FleetState::Deleted | FleetState::Live => fleet.to_string(),
                };
                let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
                let _held = case.hold_layout.then(|| {
                    LayoutLock::try_acquire(&settings.database_url, fleet)
                        .unwrap()
                        .expect("the test holds the fleet layout")
                });
                let before = table_snapshot(&conn, |_| true);
                let error = create_with_layout_wait(
                    &mut conn,
                    &create_args(&fleet_argument, case.arguments),
                    Duration::from_millis(300),
                )
                .expect_err(name);
                assert_eq!(error.message(), (case.expected)(fleet), "{name}");
                assert_eq!(error.exit_code(), case.exit_code, "{name}");
                assert_eq!(table_snapshot(&conn, |_| true), before, "{name}");
            }
        }

        const LOGGING_FAILING_TMUX: &str =
            "printf 'tmux %s\\n' \"$*\" >> \"$CAFLEET_TEST_PANE_LOG\"\nexit 1";
        const LOGGING_WORKING_TMUX: &str = "printf 'tmux %s\\n' \"$*\" >> \"$CAFLEET_TEST_PANE_LOG\"\ncase \" $* \" in *' #{window_height} '*) printf '120\\n' ;; *' display-message '*) printf 'main|@1|%%1\\n' ;; *' split-window '*) exit 1 ;; esac";
        const LOGGING_CLAUDE_VERSION: &str = "printf 'claude %s\n' \"$*\" >> \"$CAFLEET_TEST_PANE_LOG\"\nprintf '2.1.302 (Claude Code)\n'";
        const CLAUDE_VERSION: &str = "printf '2.1.302 (Claude Code)\\n'";

        enum Stderr {
            Exact(&'static str),
            ForFleet(fn(i64) -> String),
            Prefix(&'static str),
            Excludes(&'static str),
        }

        struct ChildCase {
            name: &'static str,
            director_placement: bool,
            backend: &'static str,
            prompt: &'static str,
            executables: &'static [(&'static str, &'static str)],
            stderr: Stderr,
            exit_code: i32,
            pane_log_contains: &'static [&'static str],
            pane_log_excludes: &'static [&'static str],
        }

        const CHILD_CASES: [ChildCase; 7] = [
            ChildCase {
                name: "the Director placement precedes backend availability",
                director_placement: false,
                backend: "claude",
                prompt: "literal assignment on {database_url}",
                executables: &[("tmux", LOGGING_FAILING_TMUX)],
                stderr: Stderr::ForFleet(|fleet| {
                    format!(
                        "Error: fleet {fleet} has no recorded Director placement; re-create the fleet with 'cafleet fleet create'.\n"
                    )
                }),
                exit_code: 1,
                pane_log_contains: &[],
                pane_log_excludes: &["#{window_height}"],
            },
            ChildCase {
                name: "backend availability precedes slot selection",
                director_placement: true,
                backend: "claude",
                prompt: "literal assignment on {database_url}",
                executables: &[("tmux", LOGGING_FAILING_TMUX)],
                stderr: Stderr::Exact("Error: binary claude not found on PATH\n"),
                exit_code: 1,
                pane_log_contains: &[],
                pane_log_excludes: &["#{window_height}"],
            },
            ChildCase {
                name: "slot selection precedes the native-version probe",
                director_placement: true,
                backend: "claude",
                prompt: "literal assignment on {database_url}",
                executables: &[
                    ("tmux", LOGGING_FAILING_TMUX),
                    ("claude", LOGGING_CLAUDE_VERSION),
                ],
                stderr: Stderr::Excludes("native version unavailable"),
                exit_code: 1,
                pane_log_contains: &["#{window_height}"],
                pane_log_excludes: &["claude --version"],
            },
            ChildCase {
                name: "an unknown placeholder precedes the database_url citation check",
                director_placement: true,
                backend: "claude",
                prompt: "assignment {nope}",
                executables: &[
                    ("tmux", LOGGING_WORKING_TMUX),
                    ("claude", LOGGING_CLAUDE_VERSION),
                ],
                stderr: Stderr::Prefix("Error: Unknown placeholder 'nope' in custom prompt."),
                exit_code: 2,
                pane_log_contains: &["#{window_height}", "claude --version"],
                pane_log_excludes: &["split-window"],
            },
            ChildCase {
                name: "a malformed prompt precedes the database_url citation check",
                director_placement: true,
                backend: "claude",
                prompt: "assignment }",
                executables: &[("tmux", LOGGING_WORKING_TMUX), ("claude", CLAUDE_VERSION)],
                stderr: Stderr::Exact(
                    "Error: Malformed custom prompt: single '}' encountered outside a placeholder. Double literal braces ({{, }}) to keep them as text.\n",
                ),
                exit_code: 2,
                pane_log_contains: &["#{window_height}"],
                pane_log_excludes: &["split-window"],
            },
            ChildCase {
                name: "escaped database_url is literal on a non-default database",
                director_placement: true,
                backend: "claude",
                prompt: "assignment {{database_url}}",
                executables: &[("tmux", LOGGING_WORKING_TMUX), ("claude", CLAUDE_VERSION)],
                stderr: Stderr::Exact(
                    "Error: the fleet database is not the default; the spawn prompt must include {database_url} so the member passes --database-url\n",
                ),
                exit_code: 1,
                pane_log_contains: &["#{window_height}"],
                pane_log_excludes: &["split-window"],
            },
            ChildCase {
                name: "syntax after a database citation is checked before registration",
                director_placement: true,
                backend: "claude",
                prompt: "{database_url} {member_id}{",
                executables: &[("tmux", LOGGING_WORKING_TMUX), ("claude", CLAUDE_VERSION)],
                stderr: Stderr::Exact(
                    "Error: Malformed custom prompt: expected '}' before end of string. Double literal braces ({{, }}) to keep them as text.\n",
                ),
                exit_code: 2,
                pane_log_contains: &["#{window_height}"],
                pane_log_excludes: &["split-window"],
            },
        ];

        #[test]
        fn member_create_runtime_checks_fail_in_code_order() {
            for case in CHILD_CASES {
                let name = case.name;
                let dir = crate::runtime::test_support::short_tempdir();
                let mut conn = initialized_file_conn(&dir);
                let (fleet_id, director) =
                    create_fleet_fixture(&mut conn, "runtime-validation-order");
                if !case.director_placement {
                    conn.execute(
                        "DELETE FROM member_placements WHERE member_id=?1",
                        [director],
                    )
                    .unwrap();
                }
                let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
                let config = dir.path().join("agent config");
                std::fs::create_dir(&config).unwrap();
                let before = table_snapshot(&conn, |_| true);
                let fleet = fleet_id.to_string();
                let (output, pane_calls) = crate::cli::test_support::isolated_cli_with(
                    &settings,
                    &[
                        "member",
                        "create",
                        "--fleet-id",
                        &fleet,
                        "--name",
                        "worker",
                        "--description",
                        "runtime validation order fixture",
                        "--coding-agent",
                        case.backend,
                        case.prompt,
                    ],
                    case.executables,
                    &[
                        ("TMUX_PANE", "%1"),
                        ("CLAUDE_CONFIG_DIR", config.to_str().unwrap()),
                    ],
                );
                let stderr = String::from_utf8(output.stderr).unwrap();
                assert_eq!(
                    output.status.code(),
                    Some(case.exit_code),
                    "{name}: {stderr}"
                );
                match case.stderr {
                    Stderr::Exact(expected) => assert_eq!(stderr, expected, "{name}"),
                    Stderr::ForFleet(expected) => assert_eq!(stderr, expected(fleet_id), "{name}"),
                    Stderr::Prefix(prefix) => {
                        assert!(stderr.starts_with(prefix), "{name}: {stderr}")
                    }
                    Stderr::Excludes(text) => {
                        assert!(!stderr.contains(text), "{name}: {stderr}")
                    }
                }
                for call in case.pane_log_contains {
                    assert!(pane_calls.contains(call), "{name}: {call}: {pane_calls}");
                }
                for call in case.pane_log_excludes {
                    assert!(!pane_calls.contains(call), "{name}: {call}: {pane_calls}");
                }
                assert_eq!(table_snapshot(&conn, |_| true), before, "{name}");
            }
        }
    }

    #[test]
    fn spawn_database_url_renders_the_shared_default_decision() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("fleet.db");
        let other = dir.path().join("other.db");
        std::fs::File::create(&database).unwrap();
        std::fs::File::create(&other).unwrap();
        let canonical = database.canonicalize().unwrap();
        let canonical_path = canonical.to_str().unwrap();
        let url = format!("sqlite:///{canonical_path}");
        let cases = [
            ("same file", canonical.clone(), "default"),
            ("another file", other, url.as_str()),
            ("missing file", dir.path().join("missing.db"), url.as_str()),
        ];
        for (name, default_path, expected) in cases {
            let default_url = format!("sqlite:///{}", default_path.display());
            assert_eq!(
                spawn_database_url(canonical_path, &default_url)
                    .unwrap_or_else(|error| panic!("{name}: {error:?}")),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn spawn_placeholders_substitute_and_unescape() {
        let cases = [
            (
                "FLEET ID: {fleet_id}\nYOUR MEMBER ID: {member_id}\n\
                 DIRECTOR MEMBER ID: {director_member_id}\nCODING AGENT: {coding_agent}\n\
                 DATABASE URL: {database_url}",
                "FLEET ID: 3\nYOUR MEMBER ID: 14\nDIRECTOR MEMBER ID: 11\nCODING AGENT: claude\nDATABASE URL: default",
            ),
            ("雪{member_id}{member_id}🌱{{{member_id}}}", "雪1414🌱{14}"),
            ("plain prompt, no braces", "plain prompt, no braces"),
            ("keep {{fleet_id}} literal", "keep {fleet_id} literal"),
            ("{{x}} and {fleet_id}", "{x} and 3"),
        ];
        for (body, expected) in cases {
            let prompt = SpawnPrompt::parse(body, 3, 11, "claude", "default")
                .unwrap_or_else(|error| panic!("{body}: {error}"));
            assert_eq!(prompt.render(14), expected, "{body}");
        }
    }

    #[test]
    fn spawn_placeholder_errors_are_usage_errors() {
        let hint = "Double literal braces ({{, }}) to keep them as text.";
        let cases = [
            (
                "hello {foo} }",
                format!(
                    "Unknown placeholder 'foo' in custom prompt. \
                     Supported placeholders: {{fleet_id}}, {{member_id}}, {{director_member_id}}, \
                     {{coding_agent}}, {{database_url}}. {hint}"
                ),
            ),
            (
                "{a{b}",
                format!("Malformed custom prompt: unexpected '{{' in placeholder name. {hint}"),
            ),
            (
                "oops }",
                format!(
                    "Malformed custom prompt: single '}}' encountered outside a placeholder. {hint}"
                ),
            ),
            (
                "start {fleet_id and never close",
                format!("Malformed custom prompt: expected '}}' before end of string. {hint}"),
            ),
        ];
        for (body, expected) in cases {
            let Err(failure) = SpawnPrompt::parse(body, 1, 3, "claude", "default") else {
                panic!("{body}: expected a usage error");
            };
            assert!(
                matches!(&failure, CafleetError::Usage(message) if *message == expected),
                "{body}: {}",
                failure.message()
            );
            assert_eq!(failure.exit_code(), 2, "{body}");
        }
    }

    use std::io;
    const RAW: &str = "old\r\x1b[31m雪\x1b[0m\nold\r緑";

    fn capture(raw: &str, ansi: bool) -> MemberCapture {
        MemberCapture {
            member_id: 7,
            pane_id: "%9".into(),
            lines: 12,
            raw: raw.into(),
            ansi,
        }
    }

    fn now() -> jiff::Timestamp {
        "2026-09-06T01:02:03.000007999Z".parse().unwrap()
    }

    #[test]
    fn member_capture_text_writes_exact_content_without_adding_a_newline() {
        let cases = [
            ("redraw", RAW, false, "雪\n緑"),
            ("ansi", RAW, true, RAW),
            ("empty", "", false, ""),
            ("existing LF", "雪\n", true, "雪\n"),
        ];
        for (name, raw, ansi, expected) in cases {
            let mut out = Vec::new();
            write_member_capture(&mut out, capture(raw, ansi), false, || {
                panic!("{name}: text capture sampled the clock")
            })
            .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(out, expected.as_bytes(), "{name}");
        }
    }

    #[test]
    fn member_capture_json_hashes_the_selected_bytes_and_stamps_the_read_time() {
        let cases = [
            (
                "redraw",
                RAW,
                false,
                "雪\n緑",
                "526a35d455e79594452b17d2378d09d811ce0fb0ece884ac1198c3fc619c10f4",
            ),
            (
                "ansi",
                RAW,
                true,
                RAW,
                "b9bd2b04f3d96774f4916e31055b70707a34e21a07fb96125c9214df2b1ad191",
            ),
            (
                "empty",
                "",
                false,
                "",
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
        ];
        for (name, raw, ansi, content, digest) in cases {
            let mut out = Vec::new();
            write_member_capture(&mut out, capture(raw, ansi), true, now)
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            let content = serde_json::to_string(content).unwrap();
            let expected = format!(
                "{{\"member_id\":7,\"pane_id\":\"%9\",\"lines\":12,\"content\":{content},\
                 \"captured_at\":\"2026-09-06T01:02:03.000007+00:00\",\"content_sha256\":\"{digest}\"}}\n"
            );
            assert_eq!(out, expected.as_bytes(), "{name}");
        }
    }

    #[test]
    fn output_failures_propagate_from_member_capture() {
        struct Fail;
        impl io::Write for Fail {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("output unavailable"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let cases = [("text", false), ("json", true)];
        for (name, json) in cases {
            let error =
                write_member_capture(&mut Fail, capture(RAW, false), json, now).unwrap_err();
            assert_eq!(
                error.message(),
                "failed to write output: output unavailable",
                "{name}"
            );
        }
    }

    mod window_layout {
        use crate::broker::members::test_support::register_in_slot;
        use crate::cli::CliArgs;
        use crate::cli::Command;
        use crate::cli::member::tests::*;
        use crate::multiplexer::layout::ColumnSide;
        use crate::pane_lock::LayoutLock;

        fn member_rows(conn: &Connection) -> i64 {
            conn.query_row("SELECT COUNT(*) FROM members", [], |row| row.get(0))
                .unwrap()
        }

        fn create_arguments(fleet: &str) -> Vec<&str> {
            vec![
                "member",
                "create",
                "--fleet-id",
                fleet,
                "--name",
                "worker",
                "--description",
                "window layout fixture",
                "--coding-agent",
                "claude",
                "literal assignment on {database_url}",
            ]
        }

        fn create_args(fleet: i64) -> CreateArgs {
            let fleet = fleet.to_string();
            let mut arguments = vec!["cafleet"];
            arguments.extend(create_arguments(&fleet));
            let Command::Member(MemberCommand::Create(args)) =
                CliArgs::try_parse_from(arguments).unwrap().command
            else {
                panic!("member create expected")
            };
            args
        }

        #[test]
        fn slot_selection_reads_occupancy_once_and_decodes_agents_in_visited_windows() {
            use crate::db::test_support::trace_statements;
            use crate::multiplexer::test_support::FakeRunner;

            for (name, first_height, overflow_height, overflow_agent) in [
                ("malformed after fit", "100", "", "broken"),
                ("mixed agents", "1", "100", "opencode"),
                ("malformed before fit", "1", "100", "broken"),
                ("unreadable before malformed", "1", "", "broken"),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let mut conn = initialized_file_conn(&dir);
                let (fleet, director_id) = create_fleet_fixture(&mut conn, "visited");
                let director = broker::members::active_member(&conn, director_id)
                    .unwrap()
                    .placement;
                for (ordinal, pane, agent) in [
                    (0, "%3", "codex"),
                    (1, "%4", overflow_agent),
                    (1, "%5", "claude"),
                ] {
                    let window = if ordinal == 0 { "@1" } else { "@2" };
                    let side = if ordinal == 0 {
                        ColumnSide::Right
                    } else {
                        ColumnSide::Left
                    };
                    let id = register_in_slot(
                        &mut conn,
                        fleet,
                        pane,
                        ordinal,
                        side,
                        Some((window, window, pane)),
                    );
                    conn.execute(
                        "UPDATE member_placements SET coding_agent=?1 WHERE member_id=?2",
                        rusqlite::params![agent, id],
                    )
                    .unwrap();
                }
                let runner = FakeRunner::with_binary("tmux");
                runner.respond(Ok(first_height.into()));
                runner.respond(Ok(overflow_height.into()));
                let mux = TmuxMultiplexer::for_server(runner.clone(), "/fixture/socket");
                let (result, statements) = trace_statements(&mut conn, |conn| {
                    choose_member_slot(conn, &mux, fleet, &director, CodingAgent::Claude)
                });
                let calls = runner.run_argvs();
                let windows = calls
                    .iter()
                    .map(|argv| argv[6].as_str())
                    .collect::<Vec<_>>();
                if first_height == "100" {
                    assert_eq!(windows, ["@1"], "{name}");
                } else {
                    assert_eq!(windows, ["@1", "@2"], "{name}");
                }
                if first_height == "1" && overflow_agent == "broken" {
                    let error = result.unwrap_err();
                    if overflow_height.is_empty() {
                        assert!(
                            error.message().contains("cannot be read"),
                            "{name}: {error}"
                        );
                    } else {
                        assert!(
                            matches!(&error, CafleetError::InvalidStoredValue { field, value } if field == "member_placements.coding_agent" && value == "broken"),
                            "{name}: {error}"
                        );
                    }
                } else {
                    let SlotChoice::Existing { window, .. } = result.unwrap() else {
                        panic!("{name}: expected existing window")
                    };
                    if first_height == "100" {
                        assert_eq!(
                            window.right,
                            [ColumnMember {
                                pane: "%3".into(),
                                backend: CodingAgent::Codex
                            }],
                            "{name}"
                        );
                    } else {
                        assert_eq!(
                            window.left,
                            [
                                ColumnMember {
                                    pane: "%4".into(),
                                    backend: CodingAgent::Opencode
                                },
                                ColumnMember {
                                    pane: "%5".into(),
                                    backend: CodingAgent::Claude
                                },
                            ],
                            "{name}"
                        );
                    }
                    let occupancy = statements
                        .iter()
                        .filter(|sql| sql.contains("member_placements"))
                        .collect::<Vec<_>>();
                    assert_eq!(occupancy.len(), 1, "{name}: {occupancy:?}");
                }
            }
        }

        #[test]
        fn slot_selection_keeps_geometry_probe_order_placement_and_window_name() {
            use crate::multiplexer::ColumnTarget;
            use crate::multiplexer::PaneTarget;
            use crate::multiplexer::layout::SLOT_EVALUATIONS;
            use crate::multiplexer::test_support::FakeRunner;

            let director_right = Some((0, ColumnSide::Right));
            let overflow_right = Some((4, ColumnSide::Right));
            for (name, heights, probed, winner, unreadable) in [
                (
                    "first fit skips unreadable overflow",
                    ["30", "", ""],
                    1,
                    director_right,
                    false,
                ),
                (
                    "last fit crosses an ordinal gap",
                    ["25", "20", "30"],
                    3,
                    overflow_right,
                    false,
                ),
                (
                    "overflow left precedes right",
                    ["25", "20", "45"],
                    3,
                    Some((4, ColumnSide::Left)),
                    false,
                ),
                (
                    "exhaustion uses the recorded ordinal",
                    ["25", "20", "20"],
                    3,
                    None,
                    false,
                ),
                (
                    "unreadable window before a fit fails",
                    ["25", "", "30"],
                    2,
                    None,
                    true,
                ),
            ] {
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
                for (ordinal, window, side, pane) in [
                    (0, "@1", ColumnSide::Right, "%2"),
                    (1, "@7", ColumnSide::Left, "%10"),
                    (1, "@7", ColumnSide::Right, "%11"),
                    (4, "@9", ColumnSide::Left, "%12"),
                    (4, "@9", ColumnSide::Left, "%13"),
                    (4, "@9", ColumnSide::Right, "%14"),
                ] {
                    let window_name = if ordinal == 0 {
                        director.mux_window_name.clone().unwrap()
                    } else {
                        format!("cafleet-{fleet}-{ordinal}")
                    };
                    register_in_slot(
                        &mut conn,
                        fleet,
                        pane,
                        ordinal,
                        side,
                        Some((window, &window_name, pane)),
                    );
                }
                let socket = "/fixture/socket";
                let runner = FakeRunner::with_binary("tmux");
                for height in heights {
                    runner.respond(Ok(height.into()));
                }
                let mux = TmuxMultiplexer::for_server(runner.clone(), socket);
                SLOT_EVALUATIONS.set(0);
                let result = choose_member_slot(&conn, &mux, fleet, &director, CodingAgent::Claude);
                let expected_probes = ["@1", "@7", "@9"][..probed]
                    .iter()
                    .map(|window| {
                        crate::multiplexer::test_support::argv(&[
                            "tmux",
                            "-S",
                            socket,
                            "display-message",
                            "-p",
                            "-t",
                            window,
                            "#{window_height}",
                        ])
                    })
                    .collect::<Vec<_>>();
                assert_eq!(runner.run_argvs(), expected_probes, "{name}");
                assert_eq!(
                    SLOT_EVALUATIONS.get(),
                    probed - usize::from(unreadable),
                    "{name}"
                );
                if unreadable {
                    let error = result.expect_err("the unreadable window precedes a fit");
                    assert!(
                        error.message().starts_with(&format!(
                            "window cafleet-{fleet}-1 (ordinal 1) of fleet {fleet} cannot be read:"
                        )),
                        "{name}: {error}"
                    );
                    continue;
                }
                let slot = result.unwrap();
                let target = slot_target(&slot, &director.mux_session);
                let (ordinal, side) = winner.unwrap_or((8, ColumnSide::Left));
                let window_name = if ordinal == 0 {
                    director.mux_window_name.unwrap()
                } else {
                    format!("cafleet-{fleet}-{ordinal}")
                };
                assert_eq!(target.window_ordinal, ordinal, "{name}");
                assert_eq!(target.column_side, side, "{name}");
                assert_eq!(target.window_name, window_name, "{name}");
                let expected_pane = match winner {
                    Some((0, side)) => PaneTarget::Column(ColumnTarget {
                        window_id: "@1".into(),
                        side,
                        column_panes: vec!["%2".into()],
                        other_panes: vec!["%0".into()],
                    }),
                    Some((_, side)) => {
                        let left = vec!["%12".into(), "%13".into()];
                        let right = vec!["%14".into()];
                        let (column_panes, other_panes) = match side {
                            ColumnSide::Left => (left, right),
                            ColumnSide::Right => (right, left),
                        };
                        PaneTarget::Column(ColumnTarget {
                            window_id: "@9".into(),
                            side,
                            column_panes,
                            other_panes,
                        })
                    }
                    None => PaneTarget::NewWindow {
                        session: director.mux_session.clone(),
                        window_name: format!("cafleet-{fleet}-8"),
                    },
                };
                assert_eq!(target.pane, expected_pane, "{name}");
                assert_eq!(
                    target.advances_window_ordinal_from,
                    winner.is_none().then_some(7),
                    "{name}"
                );
            }
        }

        #[test]
        fn a_busy_layout_lock_fails_member_create_and_registers_nothing() {
            let dir = crate::runtime::test_support::short_tempdir();
            let mut conn = initialized_file_conn(&dir);
            let (fleet, _) = create_fleet_fixture(&mut conn, "layout-busy");
            let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
            let _held = LayoutLock::try_acquire(&settings.database_url, fleet)
                .unwrap()
                .expect("the test holds the fleet layout");
            let before = member_rows(&conn);
            let started = Instant::now();
            let error =
                create_with_layout_wait(&mut conn, &create_args(fleet), Duration::from_millis(300))
                    .unwrap_err();
            let waited = started.elapsed();
            assert!(waited >= Duration::from_millis(300), "{waited:?}");
            assert!(waited < Duration::from_secs(3), "{waited:?}");
            assert_eq!(
                error.message(),
                format!(
                    "fleet {fleet} pane layout remained busy for 60 seconds; member was not created."
                )
            );
            assert_eq!(error.exit_code(), 1);
            assert_eq!(member_rows(&conn), before);
        }

        #[test]
        fn the_unreadable_window_error_renders_a_multi_line_cause_on_one_line() {
            let dir = crate::runtime::test_support::short_tempdir();
            let mut conn = initialized_file_conn(&dir);
            let (fleet, _) = create_fleet_fixture(&mut conn, "layout-one-line");
            let window = format!("cafleet-{fleet}-1");
            let first = register_in_slot(
                &mut conn,
                fleet,
                "first",
                1,
                ColumnSide::Left,
                Some(("w1:t3", &window, "w1:p5")),
            );
            let occupied = crate::broker::members::OccupiedWindow {
                window_ordinal: 1,
                mux_window_id: "w1:t3".into(),
                mux_window_name: window.clone(),
                left: vec![crate::broker::members::OccupiedPane {
                    pane: "w1:p5".into(),
                    coding_agent: "claude".into(),
                }],
                right: Vec::new(),
                panes: vec!["w1:p5".into()],
            };
            let stderr = r#"{"error":{"code":"pane_not_found","message":"boom"},"id":1}"#;
            let cause = crate::multiplexer::MultiplexerError::new(format!(
                "herdr command failed: herdr pane layout --pane w1:p5\nstderr: {stderr}"
            ));
            let error = crate::cli::member::unreadable_window(&conn, fleet, &occupied, &cause);
            assert_eq!(
                error.message(),
                format!(
                    "window {window} (ordinal 1) of fleet {fleet} cannot be read: herdr command failed: herdr pane layout --pane w1:p5; stderr: {stderr}. Its active members {first} may have lost their panes; run 'cafleet member delete MEMBER_ID' for each, then retry."
                )
            );
            let single = crate::multiplexer::MultiplexerError::new(
                "unexpected tmux display-message output: ''",
            );
            assert_eq!(
                crate::cli::member::unreadable_window(&conn, fleet, &occupied, &single).message(),
                format!(
                    "window {window} (ordinal 1) of fleet {fleet} cannot be read: unexpected tmux display-message output: ''. Its active members {first} may have lost their panes; run 'cafleet member delete MEMBER_ID' for each, then retry."
                )
            );
        }

        #[test]
        fn an_unreadable_overflow_window_fails_member_create_naming_its_members() {
            let dir = crate::runtime::test_support::short_tempdir();
            let mut conn = initialized_file_conn(&dir);
            let (fleet, _) = create_fleet_fixture(&mut conn, "layout-unreadable");
            let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
            conn.execute(
                "UPDATE fleets SET last_window_ordinal=1 WHERE fleet_id=?1",
                [fleet],
            )
            .unwrap();
            let window = format!("cafleet-{fleet}-1");
            register_in_slot(
                &mut conn,
                fleet,
                "director-window",
                0,
                ColumnSide::Right,
                Some(("@1", "main", "%2")),
            );
            let first = register_in_slot(
                &mut conn,
                fleet,
                "first",
                1,
                ColumnSide::Left,
                Some(("@7", &window, "%10")),
            );
            let second = register_in_slot(
                &mut conn,
                fleet,
                "second",
                1,
                ColumnSide::Right,
                Some(("@7", &window, "%11")),
            );
            let before = member_rows(&conn);
            let config = dir.path().join("claude config");
            std::fs::create_dir(&config).unwrap();
            let tmux = "printf '%s\\n' \"$*\" >> \"$CAFLEET_TEST_PANE_LOG\"\ncase \" $* \" in\n  *' -t @1 #{window_height} '*) printf '25\\n' ;;\n  *' #{window_height} '*) printf '\\n' ;;\n  *) exit 1 ;;\nesac";
            let claude = "printf '2.1.302 (Claude Code)\\n'";
            let fleet_arg = fleet.to_string();
            let (output, pane_calls) = crate::cli::test_support::isolated_cli_with(
                &settings,
                &create_arguments(&fleet_arg),
                &[("tmux", tmux), ("claude", claude)],
                &[
                    ("TMUX_PANE", "%0"),
                    ("CLAUDE_CONFIG_DIR", config.to_str().unwrap()),
                ],
            );
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.code(), Some(1), "{stderr}");
            assert!(
                stderr.starts_with(&format!(
                    "Error: window {window} (ordinal 1) of fleet {fleet} cannot be read: unexpected tmux display-message output: "
                )),
                "{stderr}"
            );
            assert!(
                stderr.ends_with(&format!(
                    ". Its active members {first}, {second} may have lost their panes; run 'cafleet member delete MEMBER_ID' for each, then retry.\n"
                )),
                "{stderr}"
            );
            assert!(
                pane_calls.contains(" -t @7 #{window_height}"),
                "{pane_calls}"
            );
            assert!(!pane_calls.contains("split-window"), "{pane_calls}");
            assert!(!pane_calls.contains("new-window"), "{pane_calls}");
            assert_eq!(member_rows(&conn), before);
        }

        #[test]
        fn a_busy_layout_lock_fails_member_delete_and_leaves_run_pane_and_row_unchanged() {
            let dir = crate::runtime::test_support::short_tempdir();
            let mut conn = initialized_file_conn(&dir);
            let settings = Settings::for_database(std::path::Path::new(conn.path().unwrap()));
            let (fleet, director) = create_fleet_fixture(&mut conn, "layout-delete-busy");
            let worker = register(&mut conn, fleet, "worker", Some("%9"));
            let spec =
                crate::broker::runtime::test_support::Fixture::spec(&conn, fleet, director, worker);
            let run = crate::broker::runtime::test_support::create_run(&mut conn, &spec).unwrap();
            let before = crate::broker::members::active_member(&conn, worker).unwrap();
            let _held = LayoutLock::try_acquire(&settings.database_url, fleet)
                .unwrap()
                .expect("the test holds the fleet layout");
            let started = Instant::now();
            let deadline = Deadline::until(started + Duration::from_secs(5));
            let mut locked = lock_member_deletion(&mut conn, &settings, worker, deadline).unwrap();
            let runner = Rc::new(CloseRunner {
                calls: Cell::new(0),
                restore: Box::new(|| panic!("restoration requires a successful close")),
                check: Box::new(|| {}),
            });
            let mux = TmuxMultiplexer::for_server(runner.clone(), CLOSE_SOCKET).bounded(deadline);
            let error = close_member_within(
                &mut conn,
                &settings,
                worker,
                &mut locked,
                &*mux,
                deadline,
                Duration::from_millis(300),
            )
            .unwrap_err();
            let waited = started.elapsed();
            drop(locked);
            assert_eq!(runner.calls.get(), 0, "a busy layout closes no pane");
            assert!(waited >= Duration::from_millis(300), "{waited:?}");
            assert!(waited < Duration::from_secs(3), "{waited:?}");
            assert_eq!(
                error.message(),
                format!(
                    "fleet {fleet} pane layout remained busy for 60 seconds; member was not deleted."
                )
            );
            assert_eq!(error.exit_code(), 1);
            let after = crate::broker::members::active_member(&conn, worker).unwrap();
            assert_eq!(after.placement, before.placement);
            let current = crate::broker::runtime::get_run(&conn, run.run_id).unwrap();
            assert_eq!(
                (current.status, current.owner_epoch, current.cleanup_state),
                (run.status, run.owner_epoch, run.cleanup_state)
            );
            assert!(
                PaneLock::acquire_released(&settings.database_url, &after.placement)
                    .unwrap()
                    .is_some(),
                "the refused deletion releases its pane lock"
            );
        }
    }

    mod observation_surface {
        use crate::broker::runtime::RunStatus;
        use crate::broker::runtime::RunnerDiagnosticEntry;
        use crate::broker::runtime::RunnerDiagnosticSource;
        use crate::broker::runtime::test_support::Fixture;
        use crate::cli::member::tests::*;
        use crate::runtime::observation::GateReason;
        use crate::runtime::observation::InputEligibility;
        use crate::runtime::observation::ObservationHealth;
        use crate::runtime::observation::PaneGeometry;
        use crate::runtime::observation::Visibility;
        use serde_json::Value;
        use serde_json::json;

        const OPENED: &str = "2026-11-21T12:04:08.000000+00:00";

        #[test]
        fn member_show_reports_diagnostics_read_failure_before_probing_in_both_modes() {
            let mut fixture = Fixture::new();
            fixture.activate();
            fixture
                .conn
                .execute("DROP TABLE member_runner_diagnostics", [])
                .unwrap();
            let expected =
                broker::runtime::latest_runner_diagnostics(&fixture.conn, fixture.run.run_id)
                    .unwrap_err()
                    .message()
                    .into_owned();
            assert!(
                expected.contains("no such table: member_runner_diagnostics"),
                "{expected}"
            );
            for (mode, json) in [("text", false), ("JSON", true)] {
                OBSERVATION_PROBES.set(0);
                let error = show(&mut fixture.conn, fixture.member, json).unwrap_err();
                assert_eq!(error.message(), expected, "{mode}");
                assert_eq!(OBSERVATION_PROBES.get(), 0, "{mode}");
            }
        }

        fn healthy() -> ObservationHealth {
            ObservationHealth {
                visibility: Visibility::NotVisible,
                eligibility: InputEligibility::ComposerEmpty,
                pending_count: 0,
                gap_count: 0,
                degraded: false,
                diagnostic: None,
                writer_diagnostic: None,
                gap_open_since: None,
                geometry: None,
            }
        }

        fn degraded() -> ObservationHealth {
            ObservationHealth {
                visibility: Visibility::Unknown,
                eligibility: InputEligibility::Hold(GateReason::Gap),
                pending_count: 2,
                gap_count: 3,
                degraded: true,
                diagnostic: Some("sink_unavailable".into()),
                writer_diagnostic: Some("database error: database is locked".into()),
                gap_open_since: Some(OPENED.into()),
                geometry: None,
            }
        }

        fn registry_runtime() -> Value {
            json!({"run_id":37,"mode":"auto","status":"running","coverage":"tested","child_pid":4242,"child_start_identity":"child-start"})
        }

        fn diagnostics() -> Vec<RunnerDiagnosticEntry> {
            vec![
                RunnerDiagnosticEntry {
                    source: RunnerDiagnosticSource::EventWriter,
                    message: "event writer diagnostic: database is locked".into(),
                    first_at: "2026-11-21T12:04:00.000000+00:00".into(),
                    last_at: "2026-11-21T12:05:00.000000+00:00".into(),
                    count: 4,
                },
                RunnerDiagnosticEntry {
                    source: RunnerDiagnosticSource::Observation,
                    message: "observation gap opened: sink_unavailable".into(),
                    first_at: OPENED.into(),
                    last_at: OPENED.into(),
                    count: 1,
                },
            ]
        }

        fn keys(value: &Value) -> Vec<&str> {
            value
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect()
        }

        struct ShowCase {
            name: &'static str,
            probe: fn() -> ObservationProbe,
            probe_name: &'static str,
            observation: fn() -> Value,
            error: Option<&'static str>,
            suffix: &'static str,
        }

        const SHOW_CASES: &[ShowCase] = &[
            ShowCase {
                name: "skipped",
                probe: || ObservationProbe::Skipped,
                probe_name: "skipped",
                observation: || Value::Null,
                error: None,
                suffix: " observation=-",
            },
            ShowCase {
                name: "failed",
                probe: || ObservationProbe::Failed("cannot connect to the runner".into()),
                probe_name: "failed",
                observation: || Value::Null,
                error: Some("cannot connect to the runner"),
                suffix: " observation=unavailable",
            },
            ShowCase {
                name: "answered before the child started",
                probe: || ObservationProbe::Answered(None),
                probe_name: "answered",
                observation: || Value::Null,
                error: None,
                suffix: " observation=pending",
            },
            ShowCase {
                name: "answered healthy",
                probe: || ObservationProbe::Answered(Some(healthy())),
                probe_name: "answered",
                observation: || json!({"visibility":"not_visible","eligibility":"composer_empty","degraded":false,"diagnostic":null,"writer_diagnostic":null,"pending_count":0,"gap_count":0,"gap_open_since":null,"geometry":null}),
                error: None,
                suffix: " observation=composer_empty",
            },
            ShowCase {
                name: "answered degraded",
                probe: || ObservationProbe::Answered(Some(degraded())),
                probe_name: "answered",
                observation: || json!({"visibility":"unknown","eligibility":"hold:gap","degraded":true,"diagnostic":"sink_unavailable","writer_diagnostic":"database error: database is locked","pending_count":2,"gap_count":3,"gap_open_since":OPENED,"geometry":null}),
                error: None,
                suffix: " observation=hold:gap degraded",
            },
            ShowCase {
                name: "answered with its pane geometry",
                probe: || ObservationProbe::Answered(Some(sized(24, 120, false))),
                probe_name: "answered",
                observation: || json!({"visibility":"not_visible","eligibility":"composer_empty","degraded":false,"diagnostic":null,"writer_diagnostic":null,"pending_count":0,"gap_count":0,"gap_open_since":null,"geometry":{"rows":24,"columns":120,"min_rows":9,"min_columns":80,"below_minimum":false}}),
                error: None,
                suffix: " observation=composer_empty",
            },
            ShowCase {
                name: "answered below the minimum",
                probe: || ObservationProbe::Answered(Some(below())),
                probe_name: "answered",
                observation: || json!({"visibility":"unknown","eligibility":"hold:geometry","degraded":false,"diagnostic":null,"writer_diagnostic":null,"pending_count":0,"gap_count":0,"gap_open_since":null,"geometry":{"rows":5,"columns":40,"min_rows":9,"min_columns":80,"below_minimum":true}}),
                error: None,
                suffix: " observation=hold:geometry geometry=5x40 below_minimum",
            },
        ];

        fn sized(rows: u16, columns: u16, below_minimum: bool) -> ObservationHealth {
            ObservationHealth {
                geometry: Some(PaneGeometry {
                    rows,
                    columns,
                    min_rows: 9,
                    min_columns: 80,
                    below_minimum,
                }),
                ..healthy()
            }
        }

        fn below() -> ObservationHealth {
            ObservationHealth {
                visibility: Visibility::Unknown,
                eligibility: InputEligibility::Hold(GateReason::Geometry),
                ..sized(5, 40, true)
            }
        }

        #[test]
        fn member_show_runtime_appends_the_probe_keys_for_each_outcome() {
            for case in SHOW_CASES {
                let name = case.name;
                let runtime = show_runtime(registry_runtime(), &(case.probe)(), &diagnostics());
                let mut expected_keys = keys(&registry_runtime())
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                expected_keys.extend(
                    [
                        "observation_probe",
                        "observation",
                        "observation_error",
                        "diagnostics",
                    ]
                    .map(str::to_owned),
                );
                assert_eq!(keys(&runtime), expected_keys, "{name}");
                for key in keys(&registry_runtime()) {
                    assert_eq!(runtime[key], registry_runtime()[key], "{name}: {key}");
                }
                assert_eq!(runtime["observation_probe"], case.probe_name, "{name}");
                let observation = (case.observation)();
                assert_eq!(runtime["observation"], observation, "{name}");
                if !observation.is_null() {
                    assert_eq!(
                        keys(&runtime["observation"]),
                        [
                            "visibility",
                            "eligibility",
                            "degraded",
                            "diagnostic",
                            "writer_diagnostic",
                            "pending_count",
                            "gap_count",
                            "gap_open_since",
                            "geometry"
                        ],
                        "{name}"
                    );
                }
                assert_eq!(
                    runtime["observation_error"],
                    case.error.map_or(Value::Null, |error| json!(error)),
                    "{name}"
                );
                assert_eq!(
                    runtime["diagnostics"],
                    json!([
                        {"source":"event_writer","message":"event writer diagnostic: database is locked","first_at":"2026-11-21T12:04:00.000000+00:00","last_at":"2026-11-21T12:05:00.000000+00:00","count":4},
                        {"source":"observation","message":"observation gap opened: sink_unavailable","first_at":OPENED,"last_at":OPENED,"count":1},
                    ]),
                    "{name}"
                );
                for row in runtime["diagnostics"].as_array().unwrap() {
                    assert_eq!(
                        keys(row),
                        ["source", "message", "first_at", "last_at", "count"],
                        "{name}"
                    );
                }
            }
        }

        #[test]
        fn member_show_text_suffix_names_the_observation_state_and_degradation() {
            for case in SHOW_CASES {
                assert_eq!(
                    observation_suffix(&(case.probe)()),
                    case.suffix,
                    "{}",
                    case.name
                );
            }
        }

        #[test]
        fn member_show_runtime_without_diagnostics_reports_an_empty_list() {
            let runtime = show_runtime(registry_runtime(), &ObservationProbe::Skipped, &[]);
            assert_eq!(runtime["diagnostics"], json!([]));
        }

        #[test]
        fn probe_observation_skips_unprobed_statuses_and_fails_without_a_runner() {
            for (status, probed) in [
                ("starting", false),
                ("prepared", false),
                ("recovering", false),
                ("exited", false),
                ("failed", false),
                ("running", true),
                ("degraded", true),
            ] {
                let fixture = Fixture::new();
                fixture
                    .conn
                    .execute(
                        "UPDATE member_runs SET status=?1 WHERE run_id=?2",
                        rusqlite::params![status, fixture.run.run_id],
                    )
                    .unwrap();
                let run =
                    crate::broker::runtime::get_run(&fixture.conn, fixture.run.run_id).unwrap();
                assert_eq!(run.status, RunStatus::try_from(status).unwrap(), "{status}");
                let started = Instant::now();
                let probe = probe_observation(&run, &crate::time::SystemClock);
                assert!(
                    started.elapsed() < Duration::from_secs(2),
                    "{status}: the probe is bounded by its 1 s deadline"
                );
                match probe {
                    ObservationProbe::Skipped => assert!(!probed, "{status}"),
                    ObservationProbe::Failed(message) => {
                        assert!(probed, "{status}");
                        assert!(!message.trim().is_empty(), "{status}");
                    }
                    ObservationProbe::Answered(_) => {
                        panic!("{status}: no runner answers in this fixture")
                    }
                }
            }
        }
    }
}
