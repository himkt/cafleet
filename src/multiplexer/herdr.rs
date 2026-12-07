use crate::coding_agent::catalog::LiteralFraming;
use crate::multiplexer::BackendCore;
use crate::multiplexer::ColumnTarget;
use crate::multiplexer::CommandRunner;
use crate::multiplexer::DirectorCaptureWindow;
use crate::multiplexer::DirectorScreenCapture;
use crate::multiplexer::LiteralWrite;
use crate::multiplexer::Multiplexer;
use crate::multiplexer::MultiplexerContext;
use crate::multiplexer::MultiplexerError;
use crate::multiplexer::PLACEMENT_MISMATCH;
use crate::multiplexer::PaneCleanup;
use crate::multiplexer::PaneOwnership;
use crate::multiplexer::PaneTarget;
use crate::multiplexer::ScreenCapture;
use crate::multiplexer::SpawnedPane;
use crate::multiplexer::bracketed_paste;
use crate::multiplexer::layout::ColumnSide;
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;

const PANE_NOT_FOUND: &str = "pane_not_found";
const SCREEN_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

#[derive(PartialEq)]
struct PaneGeometry {
    cols: u16,
    rows: u16,
    rect: Value,
}

fn is_pane_not_found(stderr: &str) -> bool {
    error_code(stderr).as_deref() == Some(PANE_NOT_FOUND)
}

/// The herdr error envelope's `error.code`, when the stderr carries one.
fn error_code(stderr: &str) -> Option<String> {
    let payload: Value = serde_json::from_str(stderr).ok()?;
    payload
        .get("error")?
        .get("code")?
        .as_str()
        .map(str::to_string)
}

fn parse_envelope(out: &str) -> Result<Value, MultiplexerError> {
    let payload: Value = serde_json::from_str(out)
        .map_err(|_| MultiplexerError::new(format!("herdr returned non-JSON output: {out:?}")))?;
    match payload.get("result") {
        Some(result) if result.is_object() => Ok(result.clone()),
        _ => Err(MultiplexerError::new(format!(
            "herdr output missing 'result' object: {out:?}"
        ))),
    }
}

fn str_field<'a>(value: &'a Value, context: &str, key: &str) -> Result<&'a str, MultiplexerError> {
    value[key]
        .as_str()
        .ok_or_else(|| MultiplexerError::new(format!("herdr {context} missing '{key}' field")))
}

fn created_pane_id(pane: &Value, context: &str) -> Result<String, MultiplexerError> {
    let id = str_field(pane, context, "pane_id")?;
    if id.trim().is_empty() {
        return Err(MultiplexerError::new(format!(
            "herdr {context} returned an empty pane ID"
        )));
    }
    Ok(id.to_owned())
}

fn f64_field(value: &Value, context: &str, key: &str) -> Result<f64, MultiplexerError> {
    value[key]
        .as_f64()
        .ok_or_else(|| MultiplexerError::new(format!("herdr {context} missing '{key}' field")))
}

fn round4(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

fn shlex_quote(token: &str) -> String {
    let safe = !token.is_empty()
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if safe {
        token.to_string()
    } else {
        format!("'{}'", token.replace('\'', "'\"'\"'"))
    }
}

fn shlex_join(command: &[String]) -> String {
    command
        .iter()
        .map(|token| shlex_quote(token))
        .collect::<Vec<_>>()
        .join(" ")
}

fn panes_of(result: &Value) -> Result<&Vec<Value>, MultiplexerError> {
    result["panes"]
        .as_array()
        .ok_or_else(|| MultiplexerError::new("herdr pane list missing 'panes' field"))
}

fn sort_by_y(panes: &mut [&Value]) {
    panes.sort_by(|a, b| {
        a["rect"]["y"]
            .as_f64()
            .partial_cmp(&b["rect"]["y"].as_f64())
            .expect("layout rects carry numeric y")
    });
}

pub(crate) struct HerdrMultiplexer {
    core: BackendCore,
    /// The tab the last `close_pane` recorded, which `restore_after_close` rebalances.
    closed_tab: RefCell<Option<String>>,
}

impl HerdrMultiplexer {
    pub(crate) fn for_server(runner: Rc<dyn CommandRunner>, session: &str) -> Self {
        HerdrMultiplexer {
            core: BackendCore {
                runner,
                name: "herdr",
                pane_gone: is_pane_not_found,
                server_flag: "--session",
                server: session.to_owned(),
            },
            closed_tab: RefCell::new(None),
        }
    }

    fn run_json(&self, argv: &[String]) -> Result<Value, MultiplexerError> {
        parse_envelope(&self.core.run(argv)?)
    }

    /// The `result` of a pane read, or `None` when herdr reports `pane_not_found`.
    fn pane_read(&self, parts: &[&str]) -> Result<Option<Value>, MultiplexerError> {
        let argv = self.core.argv(parts);
        match self.core.runner.run(&argv) {
            Ok(out) => parse_envelope(&out).map(Some),
            Err(crate::multiplexer::RunError::Failed { ref stderr })
                if is_pane_not_found(stderr) =>
            {
                Ok(None)
            }
            Err(error) => Err(self.core.map_error(&argv, error)),
        }
    }

    /// `pane`'s `rect.width` from the `api snapshot` layouts and its `scroll.viewport_rows` from
    /// the snapshot's `panes`, joined by pane id.
    fn pane_geometry(&self, pane: &str) -> Result<PaneGeometry, MultiplexerError> {
        let result = self.run_json(&self.core.argv(&["herdr", "api", "snapshot"]))?;
        let snapshot = &result["snapshot"];
        let entries = |field: &str| {
            snapshot[field].as_array().ok_or_else(|| {
                MultiplexerError::new(format!("herdr api snapshot missing '{field}' field"))
            })
        };
        let absent = || MultiplexerError::new(format!("herdr api snapshot has no pane {pane}"));
        let is_pane = |entry: &&Value| entry["pane_id"].as_str() == Some(pane);
        let layout_entry = entries("layouts")?
            .iter()
            .filter_map(|layout| layout["panes"].as_array())
            .flatten()
            .find(is_pane)
            .ok_or_else(absent)?;
        let pane_entry = entries("panes")?.iter().find(is_pane).ok_or_else(absent)?;
        let dimension = |object: &Value, field: &str| {
            let value = f64_field(object, "api snapshot", field)?;
            (value.fract() == 0.0 && value >= 1.0 && value <= f64::from(u16::MAX))
                .then_some(value as u16)
                .ok_or_else(|| {
                    MultiplexerError::new(format!("herdr api snapshot {field} {value} of {pane}"))
                })
        };
        let rect = &layout_entry["rect"];
        Ok(PaneGeometry {
            cols: dimension(rect, "width")?,
            rows: dimension(&pane_entry["scroll"], "viewport_rows")?,
            rect: rect.clone(),
        })
    }

    fn visible_body(&self, pane: &str) -> Result<String, MultiplexerError> {
        self.core.run(&self.core.argv(&[
            "herdr", "pane", "read", pane, "--source", "visible", "--format", "ansi",
        ]))
    }

    fn list_panes(&self) -> Result<Vec<Value>, MultiplexerError> {
        let result = self.run_json(&self.core.argv(&["herdr", "pane", "list"]))?;
        panes_of(&result).cloned()
    }
}

fn visible_capture(
    pane: &str,
    geometry: PaneGeometry,
    body: String,
) -> Result<ScreenCapture, MultiplexerError> {
    let PaneGeometry { cols, rows, .. } = geometry;
    let lines = body.lines().count();
    if lines > usize::from(rows) {
        return Err(MultiplexerError::new(format!(
            "herdr pane read of {pane} printed {lines} rows for a {rows}-row viewport"
        )));
    }
    Ok(ScreenCapture {
        rows,
        cols,
        cursor: None,
        alternate_screen: None,
        body,
    })
}

impl Multiplexer for HerdrMultiplexer {
    fn core(&self) -> &BackendCore {
        &self.core
    }

    fn bounded(&self, deadline: crate::time::Deadline) -> Box<dyn Multiplexer> {
        Box::new(Self {
            core: self.core.bounded(deadline),
            closed_tab: RefCell::new(None),
        })
    }

    fn check_key_target(
        &self,
        target: &str,
        placement: &crate::broker::Placement,
        deadline: crate::time::Deadline,
    ) -> Result<(), MultiplexerError> {
        let result = parse_envelope(&self.core.press_run(
            &self.core.argv(&["herdr", "pane", "list"]),
            deadline,
            false,
        )?)?;
        let mut matches = 0;
        for pane in panes_of(&result)? {
            let pane_id = str_field(pane, "pane list", "pane_id")?;
            let workspace = str_field(pane, "pane list", "workspace_id")?;
            let tab = str_field(pane, "pane list", "tab_id")?;
            if pane_id == target {
                if workspace != placement.mux_session || tab != placement.concrete_window_id() {
                    return Err(MultiplexerError::new(PLACEMENT_MISMATCH));
                }
                matches += 1;
            }
        }
        if matches != 1 {
            return Err(MultiplexerError::new(PLACEMENT_MISMATCH));
        }
        Ok(())
    }

    fn send_keys(
        &self,
        pane_id: &str,
        keys: &crate::multiplexer::PressKeys,
        deadline: crate::time::Deadline,
    ) -> Result<(), MultiplexerError> {
        let mut argv = self.core.argv(&["herdr", "pane", "send-keys", pane_id]);
        argv.extend(keys.herdr_arguments());
        self.core.send_keys(&argv, deadline)
    }

    fn pane_context(&self, pane: &str) -> Result<Option<MultiplexerContext>, MultiplexerError> {
        self.pane_read(&["herdr", "pane", "current", "--pane", pane])?
            .map(|result| current_context(&result))
            .transpose()
    }

    fn pane_process(&self, pane: &str) -> Result<Option<i64>, MultiplexerError> {
        self.pane_read(&["herdr", "pane", "process-info", "--pane", pane])?
            .map(|result| {
                result["process_info"]["shell_pid"].as_i64().ok_or_else(|| {
                    MultiplexerError::new("herdr pane process-info missing 'shell_pid' field")
                })
            })
            .transpose()
    }

    fn rename_window(&self, window_id: &str, name: &str) -> Result<(), MultiplexerError> {
        self.run_json(&self.core.argv(&["herdr", "tab", "rename", window_id, name]))?;
        Ok(())
    }

    fn window_name(&self, window_id: &str) -> Result<String, MultiplexerError> {
        let result = self.run_json(&self.core.argv(&["herdr", "tab", "get", window_id]))?;
        let tab = &result["tab"];
        let tab_id = str_field(tab, "tab get", "tab_id")?;
        if tab_id != window_id {
            return Err(MultiplexerError::new(format!(
                "herdr tab get returned tab {tab_id:?}, expected {window_id:?}"
            )));
        }
        Ok(str_field(tab, "tab get", "label")?.to_owned())
    }

    fn window_height(&self, _window_id: &str, anchors: &[String]) -> Result<i64, MultiplexerError> {
        assert!(!anchors.is_empty(), "a window height read names an anchor");
        let mut last_error = None;
        for anchor in anchors {
            let read = self
                .run_json(
                    &self
                        .core
                        .argv(&["herdr", "pane", "layout", "--pane", anchor]),
                )
                .and_then(|result| {
                    result["layout"]["area"]["height"].as_i64().ok_or_else(|| {
                        MultiplexerError::new("herdr pane layout missing 'area' field")
                    })
                });
            match read {
                Ok(height) => return Ok(height),
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.expect("every anchor was tried"))
    }

    fn spawn_member_pane(
        &self,
        target: &PaneTarget,
        pane_name: &str,
        cwd: &str,
        command: &[String],
    ) -> Result<SpawnedPane, MultiplexerError> {
        let (spawned, reparenting) = match target {
            PaneTarget::Column(column) => self.split_into(column, cwd)?,
            PaneTarget::NewWindow {
                session,
                window_name,
            } => (self.create_tab(session, window_name, cwd)?, None),
        };
        let mut owned = PaneOwnership::new(spawned.pane_id.clone(), |id| {
            self.kill_pane(id, &spawned.window_id)
        });
        if let Err(error) = self.core.run(&self.core.argv(&[
            "herdr",
            "pane",
            "run",
            &spawned.pane_id,
            &shlex_join(command),
        ])) {
            return Err(error.with_pane_cleanup(owned.rollback()));
        }
        owned.finish();
        let _ = self.core.run(&self.core.argv(&[
            "herdr",
            "pane",
            "rename",
            &spawned.pane_id,
            pane_name,
        ]));
        if let Some(reparenting) = reparenting
            && let Err(cause) = self.reparent(&reparenting, &spawned)
        {
            eprintln!("layout re-parenting incomplete: {cause}");
        }
        let _ = self.equalize_tab(&spawned.pane_id);
        Ok(spawned)
    }

    /// `herdr pane read` prints the raw terminal buffer (no envelope); the
    /// shared capture windowing ([`crate::multiplexer::capture_window`]) enforces the last-N
    /// window client-side — the daemon may return more rows than requested.
    fn capture_pane(&self, target_pane_id: &str, lines: i64) -> Result<String, MultiplexerError> {
        crate::multiplexer::check_capture_lines(lines)?;
        let fetch_depth = lines + crate::multiplexer::CAPTURE_OVER_FETCH_LINES;
        let raw = self.core.run(&self.core.argv(&[
            "herdr",
            "pane",
            "read",
            target_pane_id,
            "--format",
            "ansi",
            "--source",
            "recent-unwrapped",
            "--lines",
            &fetch_depth.to_string(),
        ]))?;
        Ok(crate::multiplexer::capture_window(&raw, lines))
    }

    /// herdr exposes neither the cursor nor the screen mode. The visible read keeps leading and
    /// interior blank rows at their positions and drops only trailing blank rows, so its lines
    /// fill the screen from the top.
    fn capture_screen(&self, pane: &str) -> Result<ScreenCapture, MultiplexerError> {
        let geometry = self.pane_geometry(pane)?;
        visible_capture(pane, geometry, self.visible_body(pane)?)
    }

    fn capture_director_screen(
        &self,
        pane: &str,
        _window: Option<DirectorCaptureWindow>,
    ) -> Result<DirectorScreenCapture, MultiplexerError> {
        loop {
            let before = self.pane_geometry(pane)?;
            let body = self.visible_body(pane)?;
            if before == self.pane_geometry(pane)? {
                return Ok(DirectorScreenCapture {
                    first_row: 0,
                    end_row: before.rows,
                    screen: visible_capture(pane, before, body)?,
                });
            }
            std::thread::sleep(SCREEN_RETRY_INTERVAL);
        }
    }

    fn type_literal_until(
        &self,
        pane: &str,
        literal: &str,
        framing: LiteralFraming,
        _stopped: &dyn Fn() -> bool,
    ) -> Result<LiteralWrite, MultiplexerError> {
        let text = match framing {
            LiteralFraming::Plain => literal.to_owned(),
            LiteralFraming::BracketedPaste => bracketed_paste(literal),
        };
        self.core.acknowledged_run(
            &self.core.argv(&["herdr", "pane", "send-text", pane, &text]),
            "text",
        )?;
        Ok(LiteralWrite::Complete)
    }

    fn press_submit(&self, pane: &str, submit: &[u8]) -> Result<(), MultiplexerError> {
        let keys = crate::multiplexer::PressKeys::from_bytes(submit).ok_or_else(|| {
            MultiplexerError::new(format!(
                "herdr has no key mapping for the submit bytes {}",
                crate::digest::hex(submit)
            ))
        })?;
        let mut argv = self.core.argv(&["herdr", "pane", "send-keys", pane]);
        argv.extend(keys.herdr_arguments());
        self.core.acknowledged_run(&argv, "submit key")
    }

    fn close_pane(&self, target_pane_id: &str, window_id: &str) -> Result<(), MultiplexerError> {
        self.core.run_tolerating_missing(&self.core.argv(&[
            "herdr",
            "pane",
            "close",
            target_pane_id,
        ]))?;
        *self.closed_tab.borrow_mut() = Some(window_id.to_owned());
        Ok(())
    }

    fn restore_after_close(&self) -> Result<(), MultiplexerError> {
        match self.closed_tab.take() {
            Some(tab_id) => self.resize_after_close(&tab_id),
            None => Ok(()),
        }
    }
}

/// The pane moves that rebuild a full-height column after its first pane was split rightward.
enum Reparenting {
    /// The left chain `L1..Lk` (k ≥ 2) moves back under `L1` beside the new right pane.
    Right { left: Vec<String> },
    /// The right chain `R1..Rm` (m ≥ 1) moves to the right of the new left pane.
    Left { right: Vec<String> },
}

impl HerdrMultiplexer {
    fn split_pane(
        &self,
        pane_id: &str,
        direction: &str,
        cwd: &str,
    ) -> Result<String, MultiplexerError> {
        let args = self.core.argv(&[
            "herdr",
            "pane",
            "split",
            pane_id,
            "--direction",
            direction,
            "--no-focus",
            "--cwd",
            cwd,
        ]);
        let result = parse_envelope(&self.core.run_creating_pane(&args)?)
            .map_err(|error| error.with_pane_cleanup(PaneCleanup::Unknown))?;
        created_pane_id(&result["pane"], "pane split")
            .map_err(|error| error.with_pane_cleanup(PaneCleanup::Unknown))
    }

    /// Splits the live column order read from the anchor's tab: the column's bottom pane
    /// downward, or the opposite column's top pane rightward for an empty column.
    fn split_into(
        &self,
        column: &ColumnTarget,
        cwd: &str,
    ) -> Result<(SpawnedPane, Option<Reparenting>), MultiplexerError> {
        let anchor = column
            .column_panes
            .first()
            .or(column.other_panes.first())
            .expect("a column target names a pane of its window");
        let (panes, _) = self.read_tab_layout(anchor)?;
        let chain = columns_of(&panes)?
            .into_iter()
            .find(|chain| chain.iter().any(|pane| pane == anchor))
            .ok_or_else(|| {
                MultiplexerError::new(format!(
                    "herdr pane layout of {anchor} does not contain {anchor}"
                ))
            })?;
        let (split_target, direction, reparenting) = if !column.column_panes.is_empty() {
            (
                chain.last().expect("a column holds its anchor"),
                "down",
                None,
            )
        } else {
            let reparenting = match column.side {
                ColumnSide::Right if chain.len() == 1 => None,
                ColumnSide::Right => Some(Reparenting::Right {
                    left: chain.clone(),
                }),
                ColumnSide::Left => Some(Reparenting::Left {
                    right: chain.clone(),
                }),
            };
            (&chain[0], "right", reparenting)
        };
        let pane_id = self.split_pane(split_target, direction, cwd)?;
        Ok((
            SpawnedPane {
                pane_id,
                window_id: column.window_id.clone(),
            },
            reparenting,
        ))
    }

    fn create_tab(
        &self,
        session: &str,
        window_name: &str,
        cwd: &str,
    ) -> Result<SpawnedPane, MultiplexerError> {
        let unknown = |error: MultiplexerError| error.with_pane_cleanup(PaneCleanup::Unknown);
        let args = self.core.argv(&[
            "herdr",
            "tab",
            "create",
            "--workspace",
            session,
            "--cwd",
            cwd,
            "--label",
            window_name,
            "--no-focus",
        ]);
        let result = parse_envelope(&self.core.run_creating_pane(&args)?).map_err(unknown)?;
        let window_id = str_field(&result["tab"], "tab create", "tab_id").map_err(unknown)?;
        let pane_id = created_pane_id(&result["root_pane"], "tab create").map_err(unknown)?;
        Ok(SpawnedPane {
            pane_id,
            window_id: window_id.to_owned(),
        })
    }

    fn reparent(
        &self,
        reparenting: &Reparenting,
        spawned: &SpawnedPane,
    ) -> Result<(), MultiplexerError> {
        let tab = spawned.window_id.as_str();
        match reparenting {
            Reparenting::Right { left } => {
                let temporary = self.move_to_new_tab(&left[1])?;
                for i in 2..left.len() {
                    self.move_into(&left[i], &temporary, "down", &left[i - 1])?;
                }
                for i in 1..left.len() {
                    self.move_into(&left[i], tab, "down", &left[i - 1])?;
                }
            }
            Reparenting::Left { right } => {
                let temporary = self.move_to_new_tab(&right[0])?;
                for i in 1..right.len() {
                    self.move_into(&right[i], &temporary, "down", &right[i - 1])?;
                }
                self.move_into(&right[0], tab, "right", &spawned.pane_id)?;
                for i in 1..right.len() {
                    self.move_into(&right[i], tab, "down", &right[i - 1])?;
                }
            }
        }
        Ok(())
    }

    /// The `move_result` of a `pane move` that actually moved `pane`.
    fn moved(&self, pane: &str, parts: &[&str]) -> Result<Value, MultiplexerError> {
        let result = self.run_json(&self.core.argv(parts))?;
        let move_result = result["move_result"].clone();
        if move_result["changed"].as_bool() != Some(true) {
            return Err(MultiplexerError::new(format!(
                "herdr pane move of {pane} changed nothing: {result}"
            )));
        }
        Ok(move_result)
    }

    /// Moves `pane` into a new unfocused tab and returns that temporary tab's ID.
    fn move_to_new_tab(&self, pane: &str) -> Result<String, MultiplexerError> {
        let move_result = self.moved(
            pane,
            &["herdr", "pane", "move", pane, "--new-tab", "--no-focus"],
        )?;
        Ok(str_field(&move_result["created_tab"], "pane move", "tab_id")?.to_owned())
    }

    fn move_into(
        &self,
        pane: &str,
        tab: &str,
        direction: &str,
        target: &str,
    ) -> Result<(), MultiplexerError> {
        self.moved(
            pane,
            &[
                "herdr",
                "pane",
                "move",
                pane,
                "--tab",
                tab,
                "--split",
                direction,
                "--target-pane",
                target,
                "--no-focus",
            ],
        )?;
        Ok(())
    }

    fn read_tab_layout(
        &self,
        anchor_pane_id: &str,
    ) -> Result<(Vec<Value>, Vec<Value>), MultiplexerError> {
        let result =
            self.run_json(
                &self
                    .core
                    .argv(&["herdr", "pane", "layout", "--pane", anchor_pane_id]),
            )?;
        let layout = &result["layout"];
        let panes = layout["panes"]
            .as_array()
            .ok_or_else(|| MultiplexerError::new("herdr pane layout missing 'panes' field"))?;
        let splits = layout["splits"]
            .as_array()
            .ok_or_else(|| MultiplexerError::new("herdr pane layout missing 'splits' field"))?;
        Ok((panes.clone(), splits.clone()))
    }

    /// Equalizes every column of the anchor's tab.
    fn equalize_tab(&self, anchor_pane_id: &str) -> Result<(), MultiplexerError> {
        let (panes, splits) = self.read_tab_layout(anchor_pane_id)?;
        self.equalize_columns(&panes, &splits)
    }

    fn equalize_columns(&self, panes: &[Value], splits: &[Value]) -> Result<(), MultiplexerError> {
        for column in group_columns(panes)? {
            if column.len() >= 2 {
                self.equalize_column(&column, splits)?;
            }
        }
        Ok(())
    }

    /// A column of N stacked panes is a right-leaning chain of `down` splits at the column's x
    /// and width: split_k separates pane_k from the subtree below it, so equal heights ⇔ split_k
    /// has ratio 1/(N-k). `resize --amount` is a signed delta on a split's ratio, so each split is
    /// driven to its target by one arithmetic resize.
    fn equalize_column(&self, column: &[&Value], splits: &[Value]) -> Result<(), MultiplexerError> {
        let n = column.len();
        let col_x = f64_field(&column[0]["rect"], "pane layout", "x")?;
        let col_width = f64_field(&column[0]["rect"], "pane layout", "width")?;
        let mut down_splits: Vec<&Value> = Vec::new();
        for split in splits {
            if split["direction"].as_str() == Some("down")
                && f64_field(&split["rect"], "pane layout", "x")? == col_x
                && f64_field(&split["rect"], "pane layout", "width")? == col_width
            {
                down_splits.push(split);
            }
        }
        sort_by_y(&mut down_splits);
        if down_splits.len() != n - 1 {
            return Ok(());
        }
        for (i, split) in down_splits.iter().enumerate() {
            let ratio = f64_field(split, "pane layout", "ratio")?;
            let delta = round4(1.0 / (n - i) as f64 - ratio);
            if delta.abs() < 1e-3 {
                continue;
            }
            let (pane, direction, amount) = if delta > 0.0 {
                (column[i], "down", delta)
            } else {
                (column[i + 1], "up", -delta)
            };
            let pane_id = str_field(pane, "pane layout", "pane_id")?;
            self.core.run(&self.core.argv(&[
                "herdr",
                "pane",
                "resize",
                "--pane",
                pane_id,
                "--direction",
                direction,
                "--amount",
                &amount.to_string(),
            ]))?;
        }
        Ok(())
    }

    fn resize_after_close(&self, tab_id: &str) -> Result<(), MultiplexerError> {
        let Some(anchor_pane_id) = self.surviving_pane_in_tab(tab_id)? else {
            return Ok(());
        };
        let (panes, splits) = self.read_tab_layout(&anchor_pane_id)?;
        if panes.len() == 1 {
            self.restore_lone_pane_full_width(&panes[0], &splits)
        } else {
            self.equalize_columns(&panes, &splits)
        }
    }

    fn surviving_pane_in_tab(&self, tab_id: &str) -> Result<Option<String>, MultiplexerError> {
        for pane in &self.list_panes()? {
            if pane["tab_id"].as_str() == Some(tab_id) {
                return Ok(Some(str_field(pane, "pane list", "pane_id")?.to_string()));
            }
        }
        Ok(None)
    }

    /// Only exactly one residual `right` split is resized away; any other residue is left alone.
    fn restore_lone_pane_full_width(
        &self,
        pane: &Value,
        splits: &[Value],
    ) -> Result<(), MultiplexerError> {
        if splits.len() != 1 || splits[0]["direction"].as_str() != Some("right") {
            return Ok(());
        }
        let delta = round4(1.0 - f64_field(&splits[0], "pane layout", "ratio")?);
        if delta < 1e-3 {
            return Ok(());
        }
        let pane_id = str_field(pane, "pane layout", "pane_id")?;
        self.core.run(&self.core.argv(&[
            "herdr",
            "pane",
            "resize",
            "--pane",
            pane_id,
            "--direction",
            "right",
            "--amount",
            &delta.to_string(),
        ]))?;
        Ok(())
    }
}

fn current_context(result: &Value) -> Result<MultiplexerContext, MultiplexerError> {
    let pane = &result["pane"];
    Ok(MultiplexerContext {
        session: str_field(pane, "pane current", "workspace_id")?.to_string(),
        window_id: str_field(pane, "pane current", "tab_id")?.to_string(),
        pane_id: str_field(pane, "pane current", "pane_id")?.to_string(),
    })
}

/// The layout's columns (panes sharing `rect.x`) left to right, each sorted top to bottom.
fn group_columns(panes: &[Value]) -> Result<Vec<Vec<&Value>>, MultiplexerError> {
    let mut columns: Vec<(f64, Vec<&Value>)> = Vec::new();
    for pane in panes {
        let x = f64_field(&pane["rect"], "pane layout", "x")?;
        match columns.iter_mut().find(|(column_x, _)| *column_x == x) {
            Some((_, column)) => column.push(pane),
            None => columns.push((x, vec![pane])),
        }
    }
    columns.sort_by(|a, b| a.0.partial_cmp(&b.0).expect("layout rects carry numeric x"));
    Ok(columns
        .into_iter()
        .map(|(_, mut column)| {
            sort_by_y(&mut column);
            column
        })
        .collect())
}

/// [`group_columns`] as pane IDs.
fn columns_of(panes: &[Value]) -> Result<Vec<Vec<String>>, MultiplexerError> {
    group_columns(panes)?
        .into_iter()
        .map(|column| {
            column
                .into_iter()
                .map(|pane| Ok(str_field(pane, "pane layout", "pane_id")?.to_owned()))
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::multiplexer::Multiplexer;

    use crate::multiplexer::ColumnTarget;
    use crate::multiplexer::HerdrMultiplexer;
    use crate::multiplexer::PaneCleanup;
    use crate::multiplexer::PaneTarget;
    use crate::multiplexer::RunError;
    use crate::multiplexer::SpawnedPane;
    use crate::multiplexer::layout::ColumnSide;
    use crate::multiplexer::test_support::FakeRunner;
    use crate::multiplexer::test_support::argv;
    use crate::multiplexer::test_support::herdr_envelope;
    use crate::multiplexer::test_support::herdr_error_stderr;
    use std::rc::Rc;

    const SESSION: &str = "work";

    type MessageCheck<'a> = &'a dyn Fn(&str) -> bool;
    type CreationCase<'a> = (
        &'a str,
        PaneTarget,
        bool,
        Result<String, RunError>,
        MessageCheck<'a>,
    );
    type HeightCase<'a> = (
        &'a str,
        &'a [&'a str],
        Vec<Result<String, RunError>>,
        Result<i64, MessageCheck<'a>>,
    );

    fn on_server(runner: Rc<FakeRunner>) -> HerdrMultiplexer {
        HerdrMultiplexer::for_server(runner, SESSION)
    }

    /// `herdr --session <SESSION> <parts…>`.
    fn herdr(parts: &[&str]) -> Vec<String> {
        let mut command = argv(&["herdr", "--session", SESSION]);
        command.extend(argv(parts));
        command
    }

    fn assert_styled_read(runner: &FakeRunner, pane: &str, depth: &str) {
        let calls = runner.run_argvs();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0][..6], herdr(&["pane", "read", pane]));
        let options = &calls[0][6..];
        assert_eq!(options.len(), 6);
        let options: std::collections::BTreeMap<_, _> = options
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| (pair[0].as_str(), pair[1].as_str()))
            .collect();
        assert_eq!(
            options,
            std::collections::BTreeMap::from([
                ("--format", "ansi"),
                ("--source", "recent-unwrapped"),
                ("--lines", depth),
            ])
        );
    }

    #[test]
    fn structured_reads_reject_non_json_and_missing_result() {
        let runner = FakeRunner::with_binary("herdr");
        runner.respond(Ok("not json".to_string()));
        let err = on_server(runner).pane_context("w1:p1").unwrap_err();
        assert!(
            err.to_string()
                .starts_with("herdr returned non-JSON output:"),
            "got: {err}"
        );

        let runner = FakeRunner::with_binary("herdr");
        runner.respond(Ok(r#"{"id":1}"#.to_string()));
        let err = on_server(runner).pane_context("w1:p1").unwrap_err();
        assert!(
            err.to_string()
                .starts_with("herdr output missing 'result' object:"),
            "got: {err}"
        );
    }

    #[test]
    fn pane_process_reads_the_shell_pid_and_treats_only_a_missing_pane_as_none() {
        let missing = "herdr pane process-info missing 'shell_pid' field";
        for (name, reply, expected) in [
            (
                "integer shell pid",
                Ok(herdr_envelope(
                    json!({"process_info": {"shell_pid": 407363}}),
                )),
                Ok(Some(407363)),
            ),
            (
                "pane not found",
                Err(RunError::Failed {
                    stderr: herdr_error_stderr("pane_not_found"),
                }),
                Ok(None),
            ),
            (
                "no shell pid",
                Ok(herdr_envelope(json!({"process_info": {}}))),
                Err(Some(missing)),
            ),
            (
                "string shell pid",
                Ok(herdr_envelope(
                    json!({"process_info": {"shell_pid": "407363"}}),
                )),
                Err(Some(missing)),
            ),
            (
                "null shell pid",
                Ok(herdr_envelope(json!({"process_info": {"shell_pid": null}}))),
                Err(Some(missing)),
            ),
            (
                "no process info",
                Ok(herdr_envelope(json!({}))),
                Err(Some(missing)),
            ),
            (
                "unavailable server",
                Err(RunError::Failed {
                    stderr: herdr_error_stderr("server_unavailable"),
                }),
                Err(None),
            ),
            ("timeout", Err(RunError::Timeout), Err(None)),
        ] {
            let runner = FakeRunner::with_binary("herdr");
            runner.respond(reply);
            let result = on_server(runner.clone()).pane_process("w5:p1");
            match expected {
                Ok(pid) => assert_eq!(result.unwrap(), pid, "{name}"),
                Err(message) => {
                    let error = result.unwrap_err().to_string();
                    if let Some(message) = message {
                        assert_eq!(error, message, "{name}");
                    }
                }
            }
            assert_eq!(
                runner.run_argvs(),
                vec![herdr(&["pane", "process-info", "--pane", "w5:p1"])],
                "{name}"
            );
        }
    }

    #[test]
    fn capture_pane_keeps_crlf_rows_and_drops_the_crlf_blank_tail() {
        let runner = FakeRunner::with_binary("herdr");
        runner.respond(Ok(
            "scrollback\r\nprompt> ls\r\nstatus bar\r\n\r\n \r\n".to_string()
        ));
        let mux = on_server(runner.clone());
        assert_eq!(
            mux.capture_pane("w1:p2", 2).unwrap(),
            "prompt> ls\r\nstatus bar\r"
        );
        assert_styled_read(&runner, "w1:p2", "1002");
    }

    const CWD: &str = "/work/project";
    const TAB: &str = "w1:t1";
    const TEMPORARY_TAB: &str = "w1:t9";

    fn command() -> Vec<String> {
        argv(&[
            "/abs/cafleet",
            "__member-run",
            "--descriptor",
            "/run/d j.json",
        ])
    }

    const COMMAND_LINE: &str = "/abs/cafleet __member-run --descriptor '/run/d j.json'";

    fn column(side: ColumnSide, column_panes: &[&str], other_panes: &[&str]) -> PaneTarget {
        PaneTarget::Column(ColumnTarget {
            window_id: TAB.into(),
            side,
            column_panes: argv(column_panes),
            other_panes: argv(other_panes),
        })
    }

    fn failed(code: &str) -> Result<String, RunError> {
        Err(RunError::Failed {
            stderr: herdr_error_stderr(code),
        })
    }

    fn ok() -> Result<String, RunError> {
        Ok(herdr_envelope(json!({})))
    }

    /// A layout pane at `(x, y)` with the given size.
    fn pane(id: &str, x: i64, y: i64, width: i64, height: i64) -> serde_json::Value {
        json!({"pane_id": id, "rect": {"x": x, "y": y, "width": width, "height": height}})
    }

    fn split(
        direction: &str,
        (x, y, width, height): (i64, i64, i64, i64),
        ratio: f64,
    ) -> serde_json::Value {
        json!({
            "direction": direction,
            "rect": {"x": x, "y": y, "width": width, "height": height},
            "ratio": ratio,
        })
    }

    fn layout(
        panes: Vec<serde_json::Value>,
        splits: Vec<serde_json::Value>,
    ) -> Result<String, RunError> {
        Ok(herdr_envelope(json!({
            "layout": {
                "area": {"x": 0, "y": 0, "width": 120, "height": 60},
                "panes": panes,
                "splits": splits,
            }
        })))
    }

    /// A full-width single column of `ids`, stacked top to bottom.
    fn stacked(ids: &[&str]) -> Vec<serde_json::Value> {
        let height = 60 / ids.len() as i64;
        ids.iter()
            .enumerate()
            .map(|(index, id)| pane(id, 0, index as i64 * height, 120, height))
            .collect()
    }

    fn split_reply(pane_id: &str) -> Result<String, RunError> {
        Ok(herdr_envelope(json!({"pane": {"pane_id": pane_id}})))
    }

    /// herdr 0.9.5's `pane move --new-tab` reply: the new temporary tab sits at
    /// `move_result.created_tab`.
    fn moved_to_new_tab(pane_id: &str, tab: &str) -> Result<String, RunError> {
        Ok(herdr_envelope(json!({
            "type": "pane_move",
            "move_result": {
                "changed": true,
                "pane": {"pane_id": pane_id, "tab_id": tab},
                "previous_tab_id": TAB,
                "previous_pane_id": pane_id,
                "created_tab": {"tab_id": tab, "focused": false, "label": "2"},
                "target_layout": {"tab_id": tab, "panes": [], "splits": []},
            }
        })))
    }

    /// herdr 0.9.5's `pane move --tab <tab>` reply; `closed_tab` is the source tab the move emptied.
    fn moved_into(pane_id: &str, tab: &str, closed_tab: Option<&str>) -> Result<String, RunError> {
        let mut move_result = json!({
            "changed": true,
            "pane": {"pane_id": pane_id, "tab_id": tab},
            "target_layout": {"tab_id": tab, "panes": [], "splits": []},
        });
        if let Some(closed) = closed_tab {
            move_result["closed_tab_id"] = json!(closed);
        }
        Ok(herdr_envelope(
            json!({"type": "pane_move", "move_result": move_result}),
        ))
    }

    /// One reply per `pane move` in `calls`, the last move emptying the temporary tab.
    fn respond_to_moves(runner: &FakeRunner, calls: &[Vec<String>]) {
        let moves: Vec<&Vec<String>> = calls
            .iter()
            .filter(|call| call[3] == "pane" && call[4] == "move")
            .collect();
        for (index, call) in moves.iter().enumerate() {
            let pane = call[5].as_str();
            if call[6] == "--new-tab" {
                runner.respond(moved_to_new_tab(pane, TEMPORARY_TAB));
            } else {
                let last = index + 1 == moves.len();
                runner.respond(moved_into(pane, &call[7], last.then_some(TEMPORARY_TAB)));
            }
        }
    }

    fn split_call(target: &str, direction: &str) -> Vec<String> {
        herdr(&[
            "pane",
            "split",
            target,
            "--direction",
            direction,
            "--no-focus",
            "--cwd",
            CWD,
        ])
    }

    fn move_new_tab(pane: &str) -> Vec<String> {
        herdr(&["pane", "move", pane, "--new-tab", "--no-focus"])
    }

    fn move_into(pane: &str, tab: &str, direction: &str, target: &str) -> Vec<String> {
        herdr(&[
            "pane",
            "move",
            pane,
            "--tab",
            tab,
            "--split",
            direction,
            "--target-pane",
            target,
            "--no-focus",
        ])
    }

    fn resize(pane: &str, direction: &str, amount: &str) -> Vec<String> {
        herdr(&[
            "pane",
            "resize",
            "--pane",
            pane,
            "--direction",
            direction,
            "--amount",
            amount,
        ])
    }

    fn calls_named(runner: &FakeRunner, verb: &str) -> Vec<Vec<String>> {
        runner
            .run_argvs()
            .into_iter()
            .filter(|call| call[3] == "pane" && call[4] == verb)
            .collect()
    }

    mod spawn {
        use crate::multiplexer::herdr::tests::*;

        #[test]
        fn a_column_with_members_splits_its_live_bottom_pane_then_runs_names_and_equalizes() {
            let runner = FakeRunner::with_binary("herdr");
            runner.respond(layout(
                vec![
                    pane("w1:p1", 0, 0, 60, 60),
                    pane("w1:p3", 60, 30, 60, 30),
                    pane("w1:p2", 60, 0, 60, 30),
                ],
                vec![
                    split("right", (0, 0, 120, 60), 0.5),
                    split("down", (60, 0, 60, 60), 0.5),
                ],
            ));
            runner.respond(split_reply("w1:p4"));
            runner.respond(ok());
            runner.respond(ok());
            runner.respond(layout(
                vec![
                    pane("w1:p1", 0, 0, 60, 60),
                    pane("w1:p2", 60, 0, 60, 30),
                    pane("w1:p3", 60, 30, 60, 15),
                    pane("w1:p4", 60, 45, 60, 15),
                ],
                vec![
                    split("right", (0, 0, 120, 60), 0.5),
                    split("down", (60, 0, 60, 60), 0.5),
                    split("down", (60, 30, 60, 30), 0.5),
                ],
            ));
            runner.respond(ok());
            let spawned = on_server(runner.clone())
                .spawn_member_pane(
                    &column(ColumnSide::Right, &["w1:p2", "w1:p3"], &["w1:p1"]),
                    "drafter",
                    CWD,
                    &command(),
                )
                .unwrap();
            assert_eq!(
                spawned,
                SpawnedPane {
                    pane_id: "w1:p4".into(),
                    window_id: TAB.into(),
                }
            );
            assert_eq!(
                runner.run_argvs(),
                vec![
                    herdr(&["pane", "layout", "--pane", "w1:p2"]),
                    split_call("w1:p3", "down"),
                    herdr(&["pane", "run", "w1:p4", COMMAND_LINE]),
                    herdr(&["pane", "rename", "w1:p4", "drafter"]),
                    herdr(&["pane", "layout", "--pane", "w1:p4"]),
                    resize("w1:p3", "up", "0.1667"),
                ],
                "the bottom pane comes from the live layout, not the registry order"
            );
        }

        #[test]
        fn the_director_windows_first_member_splits_the_lone_left_pane_rightward() {
            let runner = FakeRunner::with_binary("herdr");
            runner.respond(layout(vec![pane("w1:p1", 0, 0, 120, 60)], vec![]));
            runner.respond(split_reply("w1:p2"));
            runner.respond(ok());
            runner.respond(ok());
            runner.respond(layout(
                vec![pane("w1:p1", 0, 0, 60, 60), pane("w1:p2", 60, 0, 60, 60)],
                vec![split("right", (0, 0, 120, 60), 0.5)],
            ));
            let spawned = on_server(runner.clone())
                .spawn_member_pane(
                    &column(ColumnSide::Right, &[], &["w1:p1"]),
                    "drafter",
                    CWD,
                    &command(),
                )
                .unwrap();
            assert_eq!(spawned.pane_id, "w1:p2");
            assert_eq!(
                runner.run_argvs(),
                vec![
                    herdr(&["pane", "layout", "--pane", "w1:p1"]),
                    split_call("w1:p1", "right"),
                    herdr(&["pane", "run", "w1:p2", COMMAND_LINE]),
                    herdr(&["pane", "rename", "w1:p2", "drafter"]),
                    herdr(&["pane", "layout", "--pane", "w1:p2"]),
                ]
            );
        }

        fn right_reparenting_calls(left: &[&str], new_pane: &str) -> Vec<Vec<String>> {
            let mut calls = vec![
                herdr(&["pane", "layout", "--pane", left[0]]),
                split_call(left[0], "right"),
                herdr(&["pane", "run", new_pane, COMMAND_LINE]),
                herdr(&["pane", "rename", new_pane, "worker"]),
                move_new_tab(left[1]),
            ];
            for i in 2..left.len() {
                calls.push(move_into(left[i], TEMPORARY_TAB, "down", left[i - 1]));
            }
            for i in 1..left.len() {
                calls.push(move_into(left[i], TAB, "down", left[i - 1]));
            }
            calls.push(herdr(&["pane", "layout", "--pane", new_pane]));
            calls
        }

        #[test]
        fn an_empty_right_column_beside_a_stacked_left_column_rebuilds_the_left_chain() {
            for left in [
                &["w1:p1", "w1:p2"][..],
                &["w1:p1", "w1:p2", "w1:p3", "w1:p4"][..],
            ] {
                let runner = FakeRunner::with_binary("herdr");
                let mut shuffled = stacked(left);
                shuffled.reverse();
                runner.respond(layout(shuffled, vec![]));
                runner.respond(split_reply("w1:p9"));
                runner.respond(ok());
                runner.respond(ok());
                let expected = right_reparenting_calls(left, "w1:p9");
                respond_to_moves(&runner, &expected);
                runner.respond(failed("layout_unavailable"));
                let spawned = on_server(runner.clone())
                    .spawn_member_pane(
                        &column(ColumnSide::Right, &[], &[left[0]]),
                        "worker",
                        CWD,
                        &command(),
                    )
                    .unwrap();
                assert_eq!(
                    spawned,
                    SpawnedPane {
                        pane_id: "w1:p9".into(),
                        window_id: TAB.into(),
                    }
                );
                assert_eq!(runner.run_argvs(), expected, "k = {}", left.len());
            }
        }

        fn left_reparenting_calls(right: &[&str], new_pane: &str) -> Vec<Vec<String>> {
            let mut calls = vec![
                herdr(&["pane", "layout", "--pane", right[0]]),
                split_call(right[0], "right"),
                herdr(&["pane", "run", new_pane, COMMAND_LINE]),
                herdr(&["pane", "rename", new_pane, "worker"]),
                move_new_tab(right[0]),
            ];
            for i in 1..right.len() {
                calls.push(move_into(right[i], TEMPORARY_TAB, "down", right[i - 1]));
            }
            calls.push(move_into(right[0], TAB, "right", new_pane));
            for i in 1..right.len() {
                calls.push(move_into(right[i], TAB, "down", right[i - 1]));
            }
            calls.push(herdr(&["pane", "layout", "--pane", new_pane]));
            calls
        }

        #[test]
        fn an_empty_left_column_moves_the_right_chain_beside_the_new_pane() {
            for right in [&["w1:p5"][..], &["w1:p5", "w1:p6", "w1:p7"][..]] {
                let runner = FakeRunner::with_binary("herdr");
                let mut shuffled = stacked(right);
                shuffled.reverse();
                runner.respond(layout(shuffled, vec![]));
                runner.respond(split_reply("w1:p9"));
                runner.respond(ok());
                runner.respond(ok());
                let expected = left_reparenting_calls(right, "w1:p9");
                respond_to_moves(&runner, &expected);
                runner.respond(failed("layout_unavailable"));
                let spawned = on_server(runner.clone())
                    .spawn_member_pane(
                        &column(ColumnSide::Left, &[], &[right[0]]),
                        "worker",
                        CWD,
                        &command(),
                    )
                    .unwrap();
                assert_eq!(spawned.pane_id, "w1:p9");
                assert_eq!(spawned.window_id, TAB);
                assert_eq!(runner.run_argvs(), expected, "m = {}", right.len());
            }
        }

        #[test]
        fn a_new_window_is_a_detached_labelled_tab_whose_root_pane_is_the_member() {
            let runner = FakeRunner::with_binary("herdr");
            runner.respond(Ok(herdr_envelope(json!({
                "tab": {"tab_id": "w1:t5", "label": "cafleet-3-1"},
                "root_pane": {"pane_id": "w1:p20"},
            }))));
            runner.respond(ok());
            runner.respond(ok());
            runner.respond(layout(vec![pane("w1:p20", 0, 0, 120, 60)], vec![]));
            let spawned = on_server(runner.clone())
                .spawn_member_pane(
                    &PaneTarget::NewWindow {
                        session: "w1".into(),
                        window_name: "cafleet-3-1".into(),
                    },
                    "tester",
                    CWD,
                    &command(),
                )
                .unwrap();
            assert_eq!(
                spawned,
                SpawnedPane {
                    pane_id: "w1:p20".into(),
                    window_id: "w1:t5".into(),
                }
            );
            assert_eq!(
                runner.run_argvs(),
                vec![
                    herdr(&[
                        "tab",
                        "create",
                        "--workspace",
                        "w1",
                        "--cwd",
                        CWD,
                        "--label",
                        "cafleet-3-1",
                        "--no-focus",
                    ]),
                    herdr(&["pane", "run", "w1:p20", COMMAND_LINE]),
                    herdr(&["pane", "rename", "w1:p20", "tester"]),
                    herdr(&["pane", "layout", "--pane", "w1:p20"]),
                ]
            );
        }

        #[test]
        fn a_failed_or_incomplete_creation_reply_leaves_pane_cleanup_unknown() {
            let tab = || PaneTarget::NewWindow {
                session: "w1".into(),
                window_name: "cafleet-3-1".into(),
            };
            let split = || column(ColumnSide::Right, &[], &["w1:p1"]);
            let missing_field = |message: &str| {
                message.starts_with("herdr tab create missing '") && message.contains("' field")
            };
            let any = |_: &str| true;
            let cases: [CreationCase<'_>; 8] = [
                (
                    "tab create without a root pane",
                    tab(),
                    false,
                    Ok(herdr_envelope(json!({"tab": {"tab_id": "w1:t5"}}))),
                    &missing_field,
                ),
                (
                    "tab create without a tab",
                    tab(),
                    false,
                    Ok(herdr_envelope(json!({"root_pane": {"pane_id": "w1:p20"}}))),
                    &missing_field,
                ),
                (
                    "tab create with empty ids",
                    tab(),
                    false,
                    Ok(herdr_envelope(json!({"tab": {}, "root_pane": {}}))),
                    &missing_field,
                ),
                (
                    "tab create timeout",
                    tab(),
                    false,
                    Err(RunError::Timeout),
                    &any,
                ),
                (
                    "tab create failure",
                    tab(),
                    false,
                    failed("workspace_not_found"),
                    &any,
                ),
                (
                    "split without a pane id",
                    split(),
                    true,
                    Ok(herdr_envelope(json!({"pane": {}}))),
                    &any,
                ),
                (
                    "split with a blank pane id",
                    split(),
                    true,
                    Ok(herdr_envelope(json!({"pane": {"pane_id": " "}}))),
                    &any,
                ),
                ("split timeout", split(), true, Err(RunError::Timeout), &any),
            ];
            for (name, target, reads_layout, reply, message) in cases {
                let runner = FakeRunner::with_binary("herdr");
                if reads_layout {
                    runner.respond(layout(vec![pane("w1:p1", 0, 0, 120, 60)], vec![]));
                }
                runner.respond(reply);
                let error = on_server(runner.clone())
                    .spawn_member_pane(&target, "worker", CWD, &command())
                    .unwrap_err();
                assert_eq!(error.pane_cleanup(), Some(&PaneCleanup::Unknown), "{name}");
                let text = error.to_string();
                assert!(message(&text), "{name}: {text}");
                assert_eq!(
                    runner.run_argvs().len(),
                    1 + usize::from(reads_layout),
                    "{name}"
                );
            }
        }

        #[test]
        fn a_failed_pane_run_closes_only_the_new_pane_and_moves_nothing() {
            for close_fails in [false, true] {
                let runner = FakeRunner::with_binary("herdr");
                runner.respond(layout(stacked(&["w1:p5", "w1:p6"]), vec![]));
                runner.respond(split_reply("w1:p9"));
                runner.respond(Err(RunError::Failed {
                    stderr: "primary run failure".into(),
                }));
                runner.respond(if close_fails {
                    Err(RunError::Failed {
                        stderr: "close failed".into(),
                    })
                } else {
                    Ok(String::new())
                });
                runner.respond(failed("server_unavailable"));
                runner.respond(failed("server_unavailable"));
                let error = on_server(runner.clone())
                    .spawn_member_pane(
                        &column(ColumnSide::Left, &[], &["w1:p5"]),
                        "worker",
                        CWD,
                        &command(),
                    )
                    .unwrap_err();
                assert!(error.to_string().contains("primary run failure"));
                assert!(
                    matches!(
                        error.pane_cleanup(),
                        Some(PaneCleanup::Attempted { pane_id, error })
                            if pane_id == "w1:p9" && error.is_some() == close_fails
                    ),
                    "{:?}",
                    error.pane_cleanup()
                );
                assert_eq!(
                    calls_named(&runner, "close"),
                    vec![herdr(&["pane", "close", "w1:p9"])]
                );
                assert!(calls_named(&runner, "move").is_empty());
                assert!(calls_named(&runner, "rename").is_empty());
            }
        }

        #[test]
        fn a_failed_move_stops_re_parenting_and_keeps_the_spawn() {
            let runner = FakeRunner::with_binary("herdr");
            runner.respond(layout(stacked(&["w1:p5", "w1:p6", "w1:p7"]), vec![]));
            runner.respond(split_reply("w1:p9"));
            runner.respond(ok());
            runner.respond(ok());
            runner.respond(moved_to_new_tab("w1:p5", TEMPORARY_TAB));
            runner.respond(Err(RunError::Failed {
                stderr: serde_json::json!({"error": {"code": "target_pane_not_found", "message": "target pane w1:p5 not found"}, "id": 1}).to_string(),
            }));
            runner.respond(failed("layout_unavailable"));
            let spawned = on_server(runner.clone())
                .spawn_member_pane(
                    &column(ColumnSide::Left, &[], &["w1:p5"]),
                    "worker",
                    CWD,
                    &command(),
                )
                .unwrap();
            assert_eq!(spawned.pane_id, "w1:p9");
            assert_eq!(
                calls_named(&runner, "move"),
                vec![
                    move_new_tab("w1:p5"),
                    move_into("w1:p6", TEMPORARY_TAB, "down", "w1:p5"),
                ],
                "the remaining panes stay where they are"
            );
            assert!(calls_named(&runner, "close").is_empty());
        }

        #[test]
        fn naming_and_equalization_failures_never_fail_the_spawn() {
            let runner = FakeRunner::with_binary("herdr");
            runner.respond(layout(vec![pane("w1:p1", 0, 0, 120, 60)], vec![]));
            runner.respond(split_reply("w1:p2"));
            runner.respond(ok());
            runner.respond(failed("pane_not_found"));
            runner.respond(failed("layout_unavailable"));
            let spawned = on_server(runner.clone())
                .spawn_member_pane(
                    &column(ColumnSide::Right, &[], &["w1:p1"]),
                    "drafter",
                    CWD,
                    &command(),
                )
                .unwrap();
            assert_eq!(spawned.pane_id, "w1:p2");
            assert!(calls_named(&runner, "close").is_empty());
        }
    }

    mod equalize {
        use crate::multiplexer::herdr::tests::*;

        fn two_columns() -> Result<String, RunError> {
            layout(
                vec![
                    pane("w1:pe", 60, 30, 60, 30),
                    pane("w1:pa", 0, 0, 60, 20),
                    pane("w1:pc", 0, 40, 60, 20),
                    pane("w1:pd", 60, 0, 60, 30),
                    pane("w1:pb", 0, 20, 60, 20),
                ],
                vec![
                    split("right", (0, 0, 120, 60), 0.5),
                    split("down", (0, 20, 60, 40), 0.5),
                    split("down", (0, 0, 60, 60), 0.5),
                    split("down", (60, 0, 60, 60), 0.7),
                ],
            )
        }

        #[test]
        fn restoration_equalizes_every_column_of_the_recorded_tab() {
            let runner = FakeRunner::with_binary("herdr");
            runner.respond(Ok(String::new()));
            let mux = on_server(runner.clone());
            mux.close_pane("w1:px", TAB).unwrap();
            assert_eq!(
                runner.run_argvs(),
                vec![herdr(&["pane", "close", "w1:px"])],
                "the close reads no pre-close tab"
            );
            runner.respond(Ok(herdr_envelope(json!({"panes": [
                {"pane_id": "w2:p1", "tab_id": "w2:t1"},
                {"pane_id": "w1:pd", "tab_id": TAB},
                {"pane_id": "w1:pa", "tab_id": TAB},
            ]}))));
            runner.respond(two_columns());
            runner.succeed(2);
            mux.restore_after_close().unwrap();
            let calls = runner.run_argvs();
            assert_eq!(calls[1], herdr(&["pane", "list"]));
            assert_eq!(calls[2], herdr(&["pane", "layout", "--pane", "w1:pd"]));
            let mut resizes = calls[3..].to_vec();
            resizes.sort();
            let mut expected = vec![
                resize("w1:pb", "up", "0.1667"),
                resize("w1:pe", "up", "0.2"),
            ];
            expected.sort();
            assert_eq!(resizes, expected);
        }

        #[test]
        fn a_column_without_its_own_down_chain_is_left_untouched() {
            let runner = FakeRunner::with_binary("herdr");
            runner.respond(Ok(String::new()));
            let mux = on_server(runner.clone());
            mux.close_pane("w1:px", TAB).unwrap();
            runner.respond(Ok(herdr_envelope(
                json!({"panes": [{"pane_id": "w1:pa", "tab_id": TAB}]}),
            )));
            runner.respond(layout(
                vec![
                    pane("w1:pa", 0, 0, 60, 60),
                    pane("w1:pd", 60, 0, 60, 30),
                    pane("w1:pe", 60, 30, 60, 30),
                ],
                vec![
                    split("right", (0, 0, 120, 60), 0.5),
                    split("down", (60, 0, 120, 60), 0.7),
                ],
            ));
            mux.restore_after_close().unwrap();
            assert_eq!(
                runner.run_argvs().len(),
                3,
                "a split of another width never matches"
            );
        }
    }

    mod close {
        use crate::multiplexer::herdr::tests::*;

        #[test]
        fn kill_pane_closes_then_restores_a_lone_pane_to_full_width_best_effort() {
            let close = |pane: &str| herdr(&["pane", "close", pane]);
            let list = || herdr(&["pane", "list"]);
            let lone_in_tab = || {
                Ok(herdr_envelope(
                    json!({"panes": [{"pane_id": "w1:p1", "tab_id": TAB}]}),
                ))
            };
            for (name, pane, tab, replies, calls) in [
                (
                    "the last pane of a tab leaves nothing to restore",
                    "w1:p20",
                    "w1:t5",
                    vec![
                        Ok(String::new()),
                        Ok(herdr_envelope(json!({"panes": [
                            {"pane_id": "w1:p1", "tab_id": "w1:t0"},
                        ]}))),
                    ],
                    vec![close("w1:p20"), list()],
                ),
                (
                    "a lone pane with one residual right split is resized to full width",
                    "w1:p2",
                    TAB,
                    vec![
                        Ok(String::new()),
                        lone_in_tab(),
                        layout(
                            vec![pane("w1:p1", 0, 0, 72, 60)],
                            vec![split("right", (0, 0, 120, 60), 0.6)],
                        ),
                        Ok(String::new()),
                    ],
                    vec![
                        close("w1:p2"),
                        list(),
                        herdr(&["pane", "layout", "--pane", "w1:p1"]),
                        resize("w1:p1", "right", "0.4"),
                    ],
                ),
                (
                    "a lone pane without residual splits needs no resize",
                    "w1:p2",
                    TAB,
                    vec![
                        Ok(String::new()),
                        lone_in_tab(),
                        layout(vec![pane("w1:p1", 0, 0, 120, 60)], vec![]),
                    ],
                    vec![
                        close("w1:p2"),
                        list(),
                        herdr(&["pane", "layout", "--pane", "w1:p1"]),
                    ],
                ),
                (
                    "a gone pane and a failed restoration still succeed",
                    "w1:p2",
                    TAB,
                    vec![failed("pane_not_found"), failed("server_unavailable")],
                    vec![close("w1:p2"), list()],
                ),
            ] {
                let runner = FakeRunner::with_binary("herdr");
                for reply in replies {
                    runner.respond(reply);
                }
                on_server(runner.clone()).kill_pane(pane, tab).unwrap();
                assert_eq!(runner.run_argvs(), calls, "{name}");
            }
        }

        #[test]
        fn a_close_failure_other_than_pane_gone_fails() {
            let refused = |close: &dyn Fn(&HerdrMultiplexer) -> bool| {
                let runner = FakeRunner::with_binary("herdr");
                runner.respond(failed("server_unavailable"));
                assert!(close(&on_server(runner.clone())));
                assert_eq!(runner.run_argvs().len(), 1);
            };
            refused(&|mux| mux.kill_pane("w1:p2", TAB).is_err());
            refused(&|mux| mux.close_pane("w1:p2", TAB).is_err());
        }

        #[test]
        fn restoration_without_a_prior_close_does_nothing() {
            let runner = FakeRunner::without_binaries();
            on_server(runner.clone()).restore_after_close().unwrap();
            assert!(runner.events().is_empty());
        }
    }

    mod window_reads {
        use crate::multiplexer::herdr::tests::*;

        fn height(value: i64) -> Result<String, RunError> {
            Ok(herdr_envelope(json!({
                "layout": {
                    "area": {"x": 0, "y": 0, "width": 200, "height": value},
                    "panes": [],
                    "splits": [],
                }
            })))
        }

        #[test]
        fn window_height_reads_the_layout_area_of_the_first_readable_anchor() {
            let layout_of = |pane: &str| herdr(&["pane", "layout", "--pane", pane]);
            let last_anchor_error = |error: &str| {
                error.contains("pane_not_found")
                    && error.contains("w1:p3")
                    && !error.contains("server_unavailable")
            };
            let missing_area = |error: &str| error == "herdr pane layout missing 'area' field";
            let cases: [HeightCase<'_>; 4] = [
                (
                    "first anchor",
                    &["w1:p2", "w1:p3"],
                    vec![height(57)],
                    Ok(57),
                ),
                (
                    "failed anchors are skipped",
                    &["w1:p2", "w1:p3", "w1:p4"],
                    vec![
                        failed("pane_not_found"),
                        failed("server_unavailable"),
                        height(122),
                    ],
                    Ok(122),
                ),
                (
                    "every anchor fails with the last error",
                    &["w1:p2", "w1:p3"],
                    vec![failed("server_unavailable"), failed("pane_not_found")],
                    Err(&last_anchor_error),
                ),
                (
                    "a layout without an area fails",
                    &["w1:p2"],
                    vec![Ok(herdr_envelope(
                        json!({"layout": {"panes": [], "splits": []}}),
                    ))],
                    Err(&missing_area),
                ),
            ];
            for (name, anchors, replies, expected) in cases {
                let runner = FakeRunner::with_binary("herdr");
                let reads = replies.len();
                for reply in replies {
                    runner.respond(reply);
                }
                let result = on_server(runner.clone()).window_height(TAB, &argv(anchors));
                match expected {
                    Ok(expected) => assert_eq!(result.unwrap(), expected, "{name}"),
                    Err(check) => {
                        let error = result.unwrap_err().to_string();
                        assert!(check(&error), "{name}: {error}");
                    }
                }
                let read = &anchors[..reads];
                assert_eq!(
                    runner.run_argvs(),
                    read.iter().map(|pane| layout_of(pane)).collect::<Vec<_>>(),
                    "{name}"
                );
            }
        }

        #[test]
        fn window_name_reads_the_string_label_of_the_requested_tab() {
            let labelled = |label: &str| json!({"tab_id": TAB, "label": label});
            let cases = [
                ("plain label", Ok(labelled("agents")), Ok("agents")),
                ("empty label", Ok(labelled("")), Ok("")),
                (
                    "label with separators and CR LF",
                    Ok(labelled(" agents | left \r\n")),
                    Ok(" agents | left \r\n"),
                ),
                (
                    "fleet label",
                    Ok(labelled("cafleet-42-0")),
                    Ok("cafleet-42-0"),
                ),
                (
                    "no label",
                    Ok(json!({"tab_id": TAB})),
                    Err("herdr tab get missing 'label' field"),
                ),
                ("missing tab", Err("tab_not_found"), Err("tab_not_found")),
                (
                    "other tab",
                    Ok(json!({"tab_id": "other", "label": "cafleet-42-0"})),
                    Err(""),
                ),
                ("no tab id", Ok(json!({"label": "cafleet-42-0"})), Err("")),
                (
                    "null tab id",
                    Ok(json!({"tab_id": null, "label": "cafleet-42-0"})),
                    Err(""),
                ),
                (
                    "integer tab id",
                    Ok(json!({"tab_id": 1, "label": "cafleet-42-0"})),
                    Err(""),
                ),
                (
                    "null label",
                    Ok(json!({"tab_id": TAB, "label": null})),
                    Err(""),
                ),
                (
                    "integer label",
                    Ok(json!({"tab_id": TAB, "label": 1})),
                    Err(""),
                ),
            ];
            for (name, tab, expected) in cases {
                let runner = FakeRunner::with_binary("herdr");
                runner.respond(match tab {
                    Ok(tab) => Ok(herdr_envelope(json!({"tab": tab}))),
                    Err(code) => failed(code),
                });
                let result = on_server(runner.clone()).window_name(TAB);
                match expected {
                    Ok(label) => assert_eq!(result.unwrap(), label, "{name}"),
                    Err(message) => {
                        let error = result.unwrap_err().to_string();
                        assert!(error.contains(message), "{name}: {error}");
                    }
                }
                assert_eq!(
                    runner.run_argvs(),
                    vec![herdr(&["tab", "get", TAB])],
                    "{name}"
                );
            }
        }

        #[test]
        fn rename_window_targets_the_recorded_server_and_concrete_tab() {
            for (name, reply, expected) in [
                ("renamed", Ok(herdr_envelope(json!({}))), Ok(())),
                ("refused", failed("rename denied"), Err("rename denied")),
                ("non-JSON reply", Ok("not json".into()), Err("")),
                ("reply without a result", Ok(r#"{"id":1}"#.into()), Err("")),
                ("null result", Ok(r#"{"result":null}"#.into()), Err("")),
            ] {
                let runner = FakeRunner::with_binary("herdr");
                runner.respond(reply);
                let result = on_server(runner.clone()).rename_window(TAB, "cafleet-42-0");
                match expected {
                    Ok(()) => result.unwrap(),
                    Err(message) => {
                        let error = result.unwrap_err().to_string();
                        assert!(error.contains(message), "{name}: {error}");
                    }
                }
                assert_eq!(
                    runner.run_argvs(),
                    vec![herdr(&["tab", "rename", TAB, "cafleet-42-0"])],
                    "{name}"
                );
            }
        }
    }

    mod director_pane {
        use crate::coding_agent::catalog::LiteralFraming;
        use crate::multiplexer::DirectorCaptureWindow;
        use crate::multiplexer::LiteralWrite;
        use crate::multiplexer::herdr::tests::*;
        use crate::time::Deadline;
        use std::time::Duration;
        use std::time::Instant;

        const PANE: &str = "w1:p2";

        /// An `api snapshot` reply in herdr 0.9.5's shape: `layouts[].panes[]` entries carry
        /// `focused`, `pane_id` and `rect`, and only the `panes[]` entries carry `scroll`.
        fn snapshot_reply(
            layouts: serde_json::Value,
            panes: serde_json::Value,
        ) -> Result<String, RunError> {
            Ok(herdr_envelope(json!({
                "snapshot": {"layouts": layouts, "panes": panes, "version": 1}
            })))
        }

        fn layout_pane(id: &str, width: i64, height: i64) -> serde_json::Value {
            json!({
                "focused": false,
                "pane_id": id,
                "rect": {"height": height, "width": width, "x": 0, "y": 0}
            })
        }

        fn pane_state(id: &str, viewport_rows: i64) -> serde_json::Value {
            json!({
                "agent_status": "unknown",
                "focused": false,
                "pane_id": id,
                "scroll": {"max_offset_from_bottom": 0, "offset_from_bottom": 0, "viewport_rows": viewport_rows},
                "workspace_id": "w2"
            })
        }

        fn director_layouts() -> serde_json::Value {
            json!([
                {"panes": [layout_pane("w1:p1", 60, 40)], "tab_id": "w1:t1"},
                {"panes": [layout_pane("w2:p1", 120, 40), layout_pane(PANE, 97, 33)], "tab_id": "w2:t1"},
            ])
        }

        /// The snapshot `panes[]` with `PANE` between two other panes, each with its own
        /// viewport row count, so only a join by `pane_id` reads `viewport_rows`.
        fn director_panes(viewport_rows: i64) -> serde_json::Value {
            json!([
                pane_state("w1:p1", 40),
                pane_state(PANE, viewport_rows),
                pane_state("w2:p1", 41),
            ])
        }

        fn assert_visible_read(call: &[String]) {
            assert_eq!(call[..6], herdr(&["pane", "read", PANE]));
            let options: std::collections::BTreeMap<_, _> = call[6..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| (pair[0].as_str(), pair[1].as_str()))
                .collect();
            assert_eq!(
                options,
                std::collections::BTreeMap::from([("--source", "visible"), ("--format", "ansi")])
            );
            assert_eq!(call.len(), 10);
        }

        #[test]
        fn director_capture_reads_the_whole_viewport_even_with_a_window() {
            let body = "\r\nfirst painted row\r\n\r\nlast painted row\r\n";
            let runner = FakeRunner::with_binary("herdr");
            runner.respond(snapshot_reply(director_layouts(), director_panes(30)));
            runner.respond(Ok(body.to_owned()));
            runner.respond(snapshot_reply(director_layouts(), director_panes(30)));
            let capture = on_server(runner.clone())
                .capture_director_screen(
                    PANE,
                    Some(DirectorCaptureWindow {
                        min_rows: 5,
                        rows_above_cursor: 3,
                    }),
                )
                .unwrap();
            assert_eq!((capture.first_row, capture.end_row), (0, 30));
            assert_eq!((capture.screen.rows, capture.screen.cols), (30, 97));
            assert_eq!(capture.screen.cursor, None);
            assert_eq!(capture.screen.alternate_screen, None);
            assert_eq!(capture.screen.body, body);
            let calls = runner.run_argvs();
            assert_eq!(calls.len(), 3);
            assert_eq!(calls[0], herdr(&["api", "snapshot"]));
            assert_visible_read(&calls[1]);
            assert_eq!(calls[2], herdr(&["api", "snapshot"]));
        }

        #[test]
        fn director_capture_discards_reads_bracketed_by_changed_metadata() {
            for (name, width, rows) in [("viewport height", 97u16, 29u16), ("layout width", 91, 30)]
            {
                let runner = FakeRunner::with_binary("herdr");
                let settled = || {
                    let mut layout = director_layouts();
                    layout[1]["panes"][1] = layout_pane(PANE, i64::from(width), 33);
                    snapshot_reply(layout, director_panes(i64::from(rows)))
                };
                runner.respond(snapshot_reply(director_layouts(), director_panes(30)));
                runner.respond(Ok("stale\r\n".to_owned()));
                runner.respond(settled());
                runner.respond(settled());
                runner.respond(Ok("settled\r\n".to_owned()));
                runner.respond(settled());
                let capture = on_server(runner.clone())
                    .capture_director_screen(PANE, None)
                    .unwrap();
                assert_eq!((capture.first_row, capture.end_row), (0, rows), "{name}");
                assert_eq!(capture.screen.cols, width, "{name}");
                assert_eq!(capture.screen.body, "settled\r\n", "{name}");
                let calls = runner.run_argvs();
                assert_eq!(calls.len(), 6, "{name}");
                let (attempts, remainder) = calls.as_chunks::<3>();
                assert!(
                    remainder.is_empty(),
                    "{name}: every attempt is a complete bracket"
                );
                for attempt in attempts {
                    assert_eq!(attempt[0], herdr(&["api", "snapshot"]), "{name}");
                    assert_visible_read(&attempt[1]);
                    assert_eq!(attempt[2], herdr(&["api", "snapshot"]), "{name}");
                }
            }
        }

        #[test]
        fn capture_screen_takes_the_width_and_rows_from_the_snapshot_and_the_body_from_the_visible_read()
         {
            let body = "› \x1b[2mAsk anything\x1b[0m\r\n\r\nstatus line\r\n";
            let runner = FakeRunner::with_binary("herdr");
            runner.respond(snapshot_reply(director_layouts(), director_panes(3)));
            runner.respond(Ok(body.to_owned()));
            let capture = on_server(runner.clone()).capture_screen(PANE).unwrap();
            assert_eq!((capture.rows, capture.cols), (3, 97));
            assert_eq!(capture.cursor, None, "herdr exposes no cursor position");
            assert_eq!(
                capture.alternate_screen, None,
                "herdr exposes no alternate-screen flag"
            );
            assert_eq!(capture.body, body);
            let calls = runner.run_argvs();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0], herdr(&["api", "snapshot"]));
            assert_visible_read(&calls[1]);
        }

        #[test]
        fn capture_screen_keeps_the_viewport_rows_when_the_visible_read_drops_trailing_blank_rows()
        {
            let body = "\r\nfirst row\r\n\r\nlast drawn row\r\n";
            let runner = FakeRunner::with_binary("herdr");
            runner.respond(snapshot_reply(director_layouts(), director_panes(30)));
            runner.respond(Ok(body.to_owned()));
            let capture = on_server(runner).capture_screen(PANE).unwrap();
            assert_eq!(
                (capture.rows, capture.cols),
                (30, 97),
                "the viewport keeps its rows below the last drawn row"
            );
            assert_eq!(
                capture.body, body,
                "leading and interior blank rows keep their positions"
            );
        }

        #[test]
        fn capture_screen_fails_for_a_pane_absent_from_the_snapshot_or_an_unreadable_reply() {
            for (name, snapshot) in [
                (
                    "pane absent from the layouts",
                    snapshot_reply(
                        json!([{"panes": [layout_pane("w1:p1", 60, 40)]}]),
                        director_panes(30),
                    ),
                ),
                (
                    "pane absent from the snapshot panes",
                    snapshot_reply(
                        director_layouts(),
                        json!([pane_state("w1:p1", 40), pane_state("w2:p1", 41)]),
                    ),
                ),
                (
                    "no snapshot panes",
                    Ok(herdr_envelope(
                        json!({"snapshot": {"layouts": director_layouts()}}),
                    )),
                ),
                (
                    "no viewport rows",
                    snapshot_reply(
                        director_layouts(),
                        json!([{"pane_id": PANE, "scroll": {"offset_from_bottom": 0}}]),
                    ),
                ),
                (
                    "scroll only on the layout entry",
                    snapshot_reply(
                        json!([{"panes": [{
                            "focused": true,
                            "pane_id": PANE,
                            "rect": {"height": 30, "width": 97, "x": 0, "y": 0},
                            "scroll": {"viewport_rows": 30}
                        }]}]),
                        json!([{"pane_id": PANE}]),
                    ),
                ),
                ("non-JSON snapshot", Ok("not json".to_owned())),
                (
                    "missing layouts",
                    Ok(herdr_envelope(json!({"snapshot": {}}))),
                ),
                (
                    "server error",
                    Err(RunError::Failed {
                        stderr: herdr_error_stderr("server_unavailable"),
                    }),
                ),
            ] {
                let runner = FakeRunner::with_binary("herdr");
                runner.respond(snapshot);
                runner.respond(Ok("body\r\n".to_owned()));
                assert!(
                    on_server(runner).capture_screen(PANE).is_err(),
                    "{name} is a capture failure"
                );
            }
        }

        #[test]
        fn type_literal_sends_the_whole_literal_in_one_send_text() {
            for literal in [
                "[cafleet msg 7 from 3 2026-11-23T10:00:00+00:00] hi".to_owned(),
                "あ".repeat(600),
            ] {
                let runner = FakeRunner::with_binary("herdr");
                runner.succeed(1);
                on_server(runner.clone())
                    .type_literal(PANE, &literal)
                    .unwrap();
                assert_eq!(
                    runner.run_argvs(),
                    [herdr(&["pane", "send-text", PANE, &literal])]
                );
            }
        }

        #[test]
        fn type_literal_until_sends_one_send_text_framed_by_the_requested_framing() {
            let short = "[cafleet msg 7 from 3 2026-11-23T10:00:00+00:00] hi".to_owned();
            let long = "あ".repeat(600);
            for (name, framing, literal, text) in [
                (
                    "a plain short literal",
                    LiteralFraming::Plain,
                    &short,
                    short.clone(),
                ),
                (
                    "a plain long literal",
                    LiteralFraming::Plain,
                    &long,
                    long.clone(),
                ),
                (
                    "a bracketed short literal",
                    LiteralFraming::BracketedPaste,
                    &short,
                    format!("\x1b[200~{short}\x1b[201~"),
                ),
                (
                    "a bracketed long literal",
                    LiteralFraming::BracketedPaste,
                    &long,
                    format!("\x1b[200~{long}\x1b[201~"),
                ),
            ] {
                let runner = FakeRunner::with_binary("herdr");
                runner.succeed(1);
                let written = on_server(runner.clone())
                    .type_literal_until(PANE, literal, framing, &|| false)
                    .unwrap_or_else(|error| panic!("{name}: {error}"));
                assert!(matches!(written, LiteralWrite::Complete), "{name}");
                assert_eq!(
                    runner.run_argvs(),
                    [herdr(&["pane", "send-text", PANE, &text])],
                    "{name}"
                );
            }
        }

        #[test]
        fn bracketed_send_text_failures_report_whether_a_process_may_have_written() {
            for (name, reply, written) in [
                (
                    "send-text failed",
                    Err(RunError::Failed {
                        stderr: herdr_error_stderr("server_unavailable"),
                    }),
                    true,
                ),
                ("send-text timed out", Err(RunError::Timeout), true),
                (
                    "send-text not started",
                    Err(RunError::NotStarted("spawn failed".into())),
                    false,
                ),
            ] {
                let runner = FakeRunner::with_binary("herdr");
                runner.respond(reply);
                let error = on_server(runner.clone())
                    .type_literal_until(PANE, "short", LiteralFraming::BracketedPaste, &|| false)
                    .err()
                    .unwrap_or_else(|| panic!("{name}: the write fails"));
                assert_eq!(error.submission_started(), written, "{name}: {error}");
                assert_eq!(runner.run_argvs().len(), 1, "{name}: one process");
            }
        }

        #[test]
        fn press_submit_maps_the_carriage_return_to_the_enter_key() {
            let runner = FakeRunner::with_binary("herdr");
            runner.succeed(1);
            on_server(runner.clone()).press_submit(PANE, b"\r").unwrap();
            assert_eq!(
                runner.run_argvs(),
                [herdr(&["pane", "send-keys", PANE, "enter"])]
            );
        }

        #[test]
        fn press_submit_refuses_bytes_without_a_key_mapping_before_any_process() {
            struct Case {
                name: &'static str,
                submit: &'static [u8],
                expected: &'static str,
            }
            let cases = [
                Case {
                    name: "one high byte",
                    submit: b"\xff",
                    expected: "herdr has no key mapping for the submit bytes ff",
                },
                Case {
                    name: "a mapped byte before an unmapped one",
                    submit: b"\r\x80",
                    expected: "herdr has no key mapping for the submit bytes 0d80",
                },
                Case {
                    name: "a NUL and a C0 control without a key",
                    submit: b"\x00\x1c\x0a",
                    expected: "herdr has no key mapping for the submit bytes 001c0a",
                },
                Case {
                    name: "UTF-8 bytes of a non-ASCII scalar",
                    submit: "é".as_bytes(),
                    expected: "herdr has no key mapping for the submit bytes c3a9",
                },
            ];
            for case in cases {
                let runner = FakeRunner::with_binary("herdr");
                let error = on_server(runner.clone())
                    .press_submit(PANE, case.submit)
                    .unwrap_err();
                assert_eq!(error.to_string(), case.expected, "{}", case.name);
                assert!(!error.submission_started(), "{}: {error}", case.name);
                assert!(runner.run_argvs().is_empty(), "{}", case.name);
            }
        }

        #[test]
        fn write_failures_report_whether_a_process_may_have_written() {
            type WriteStage =
                fn(&dyn Multiplexer) -> Result<(), crate::multiplexer::MultiplexerError>;
            let literal: WriteStage = |mux| mux.type_literal(PANE, "short");
            let submit: WriteStage = |mux| mux.press_submit(PANE, b"\r");
            for (name, write, reply, written) in [
                (
                    "send-text failed",
                    literal,
                    Err(RunError::Failed {
                        stderr: herdr_error_stderr("server_unavailable"),
                    }),
                    true,
                ),
                ("send-text timed out", literal, Err(RunError::Timeout), true),
                (
                    "send-text unreadable acknowledgment",
                    literal,
                    Ok("unexpected output".to_owned()),
                    true,
                ),
                (
                    "send-text not started",
                    literal,
                    Err(RunError::NotStarted("spawn failed".into())),
                    false,
                ),
                (
                    "send-text binary missing",
                    literal,
                    Err(RunError::BinaryNotFound("herdr".into())),
                    false,
                ),
                (
                    "send-keys failed",
                    submit,
                    Err(RunError::Failed {
                        stderr: herdr_error_stderr("server_unavailable"),
                    }),
                    true,
                ),
                (
                    "send-keys not started",
                    submit,
                    Err(RunError::NotStarted("spawn failed".into())),
                    false,
                ),
            ] {
                let runner = FakeRunner::with_binary("herdr");
                runner.respond(reply);
                let error = write(&on_server(runner)).unwrap_err();
                assert_eq!(error.submission_started(), written, "{name}: {error}");
            }
        }

        #[test]
        fn an_expired_deadline_writes_no_text_and_no_key() {
            let runner = FakeRunner::with_binary("herdr");
            let expired = Deadline::until(Instant::now() - Duration::from_millis(1));
            let mux = on_server(runner.clone()).bounded(expired);
            assert!(
                !mux.type_literal(PANE, "short")
                    .unwrap_err()
                    .submission_started()
            );
            assert!(
                !mux.press_submit(PANE, b"\r")
                    .unwrap_err()
                    .submission_started()
            );
            assert!(runner.run_argvs().is_empty());
        }
    }
}
