use crate::multiplexer::BackendCore;
use crate::multiplexer::ColumnTarget;
use crate::multiplexer::CommandRunner;
use crate::multiplexer::Multiplexer;
use crate::multiplexer::MultiplexerContext;
use crate::multiplexer::MultiplexerError;
use crate::multiplexer::PLACEMENT_MISMATCH;
use crate::multiplexer::PaneCleanup;
use crate::multiplexer::PaneOwnership;
use crate::multiplexer::PaneTarget;
use crate::multiplexer::SpawnedPane;
use crate::multiplexer::layout::ColumnSide;
use serde_json::Value;
use std::rc::Rc;

const PANE_NOT_FOUND: &str = "pane_not_found";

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
    let mut payload: Value = serde_json::from_str(out)
        .map_err(|_| MultiplexerError::new(format!("herdr returned non-JSON output: {out:?}")))?;
    match payload.get_mut("result") {
        Some(result) if result.is_object() => Ok(result.take()),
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

fn array_field<'a>(
    value: &'a Value,
    context: &str,
    key: &str,
) -> Result<&'a [Value], MultiplexerError> {
    value[key]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| MultiplexerError::new(format!("herdr {context} missing '{key}' field")))
}

fn layout_arrays(result: &Value) -> Result<(&[Value], &[Value]), MultiplexerError> {
    let layout = &result["layout"];
    Ok((
        array_field(layout, "pane layout", "panes")?,
        array_field(layout, "pane layout", "splits")?,
    ))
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

    fn read_tab_layout(&self, anchor: &str) -> Result<Value, MultiplexerError> {
        self.run_json(
            &self
                .core
                .argv(&["herdr", "pane", "layout", "--pane", anchor]),
        )
    }
}

impl Multiplexer for HerdrMultiplexer {
    fn core(&self) -> &BackendCore {
        &self.core
    }

    fn bounded(&self, deadline: crate::time::Deadline) -> Box<dyn Multiplexer> {
        Box::new(Self {
            core: self.core.bounded(deadline),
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
        for pane in array_field(&result, "pane list", "panes")? {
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
            .map(|result| current_context(&result, pane))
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
            let read = self.read_tab_layout(anchor).and_then(|result| {
                result["layout"]["area"]["height"]
                    .as_i64()
                    .ok_or_else(|| MultiplexerError::new("herdr pane layout missing 'area' field"))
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

    fn read_pane(&self, pane_id: &str, fetch_depth: u64) -> Result<String, MultiplexerError> {
        self.core.run(&self.core.argv(&[
            "herdr",
            "pane",
            "read",
            pane_id,
            "--format",
            "ansi",
            "--source",
            "recent-unwrapped",
            "--lines",
            &fetch_depth.to_string(),
        ]))
    }

    fn close_pane(&self, target_pane_id: &str) -> Result<(), MultiplexerError> {
        self.core.run_tolerating_missing(&self.core.argv(&[
            "herdr",
            "pane",
            "close",
            target_pane_id,
        ]))
    }

    fn restore_after_close(&self, tab_id: &str) -> Result<(), MultiplexerError> {
        let Some(anchor) = self.surviving_pane_in_tab(tab_id)? else {
            return Ok(());
        };
        let result = self.read_tab_layout(&anchor)?;
        let (panes, splits) = layout_arrays(&result)?;
        if let [pane] = panes {
            self.restore_lone_pane_full_width(pane, splits)
        } else {
            self.equalize_columns(panes, splits)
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
        let result = self.read_tab_layout(anchor)?;
        let (panes, _) = layout_arrays(&result)?;
        let chain = columns_of(panes)?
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
        let mut result = self.run_json(&self.core.argv(parts))?;
        if result["move_result"]["changed"].as_bool() != Some(true) {
            return Err(MultiplexerError::new(format!(
                "herdr pane move of {pane} changed nothing: {result}"
            )));
        }
        Ok(result["move_result"].take())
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

    /// Equalizes every column of the anchor's tab.
    fn equalize_tab(&self, anchor_pane_id: &str) -> Result<(), MultiplexerError> {
        let result = self.read_tab_layout(anchor_pane_id)?;
        let (panes, splits) = layout_arrays(&result)?;
        self.equalize_columns(panes, splits)
    }

    fn equalize_columns(&self, panes: &[Value], splits: &[Value]) -> Result<(), MultiplexerError> {
        let mut plan = Vec::new();
        for column in group_columns(panes)? {
            if column.len() >= 2 {
                self.plan_equalize_column(&column, splits, &mut plan)?;
            }
        }
        for argv in plan {
            self.core.run(&argv)?;
        }
        Ok(())
    }

    /// A column of N stacked panes is a right-leaning chain of `down` splits at the column's x
    /// and width: split_k separates pane_k from the subtree below it, so equal heights ⇔ split_k
    /// has ratio 1/(N-k). `resize --amount` is a signed delta on a split's ratio, so each split is
    /// driven to its target by one arithmetic resize.
    fn plan_equalize_column(
        &self,
        column: &[&Value],
        splits: &[Value],
        plan: &mut Vec<Vec<String>>,
    ) -> Result<(), MultiplexerError> {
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
            plan.push(self.core.argv(&[
                "herdr",
                "pane",
                "resize",
                "--pane",
                pane_id,
                "--direction",
                direction,
                "--amount",
                &amount.to_string(),
            ]));
        }
        Ok(())
    }

    fn surviving_pane_in_tab(&self, tab_id: &str) -> Result<Option<String>, MultiplexerError> {
        let result = self.run_json(&self.core.argv(&["herdr", "pane", "list"]))?;
        for pane in array_field(&result, "pane list", "panes")? {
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

fn current_context(
    result: &Value,
    requested: &str,
) -> Result<MultiplexerContext, MultiplexerError> {
    let pane = &result["pane"];
    let identity = |key| {
        let value = str_field(pane, "pane current", key)?;
        if value.trim().is_empty() {
            return Err(MultiplexerError::new(format!(
                "pane current returned blank {key}"
            )));
        }
        Ok(value.to_owned())
    };
    let pane_id = identity("pane_id")?;
    if pane_id != requested {
        return Err(MultiplexerError::new(
            "pane current returned a different pane ID",
        ));
    }
    Ok(MultiplexerContext {
        session: identity("workspace_id")?,
        window_id: identity("tab_id")?,
        pane_id,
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
    use super::*;
    use crate::multiplexer::test_support::{FakeRunner, herdr_envelope, herdr_error_stderr, words};
    use crate::multiplexer::{RunError, argv};
    use ColumnSide::{Left, Right};
    use serde_json::json;

    const TAB: &str = "w1:t1";

    fn fixture() -> (Rc<FakeRunner>, HerdrMultiplexer) {
        let runner = FakeRunner::with_binary("herdr");
        let mux = HerdrMultiplexer::for_server(runner.clone(), "work");
        (runner, mux)
    }

    fn herdr(args: &str) -> Vec<String> {
        words(&format!("herdr --session work {args}"))
    }

    fn reply(result: Value) -> Result<String, RunError> {
        Ok(herdr_envelope(result))
    }

    fn failed(code: &str) -> Result<String, RunError> {
        Err(RunError::Failed {
            stderr: herdr_error_stderr(code),
        })
    }

    #[test]
    fn only_a_missing_pane_returns_no_shell_pid() {
        let (runner, mux) = fixture();
        runner.respond(reply(json!({"process_info":{"shell_pid":47}})));
        assert_eq!(mux.pane_process("p").unwrap(), Some(47));
        assert_eq!(runner.run_argvs(), [herdr("pane process-info --pane p")]);
        runner.respond(failed("pane_not_found"));
        assert_eq!(mux.pane_process("p").unwrap(), None);
        runner.respond(reply(json!({"process_info":{"shell_pid":"47"}})));
        assert!(mux.pane_process("p").is_err());
        runner.respond(failed("server_unavailable"));
        assert!(mux.pane_process("p").is_err());
    }

    #[test]
    fn capture_keeps_crlf_but_discards_blank_rows_at_the_end() {
        let (runner, mux) = fixture();
        let raw = "old\r\nprompt\r\nstatus\r\n\r\n \r\n";
        for (lines, expected) in [
            (2, "prompt\r\nstatus\r"),
            (i64::MAX, "old\r\nprompt\r\nstatus\r"),
        ] {
            runner.respond(Ok(raw.into()));
            let captured = mux.capture_pane("p", lines).unwrap();
            assert_eq!(captured, expected, "{lines}");
            if lines == i64::MAX {
                crate::multiplexer::test_support::record_adapter_case(
                    "herdr-capture",
                    json!({
                        "raw": raw, "argv": runner.run_argvs().last().unwrap(), "output": captured,
                    }),
                );
            }
        }
        assert_eq!(
            runner.run_argvs(),
            [
                herdr("pane read p --format ansi --source recent-unwrapped --lines 1002"),
                herdr(
                    "pane read p --format ansi --source recent-unwrapped --lines 9223372036854776807"
                ),
            ]
        );
    }

    #[test]
    fn pane_context_requires_matching_nonblank_identity() {
        let (runner, mux) = fixture();
        let cases = [
            ("workspace_id", json!(" \t")),
            ("tab_id", json!("")),
            ("pane_id", json!(" ")),
            ("pane_id", json!("w1:p3")),
        ];
        for (field, value) in cases {
            let mut pane = json!({"workspace_id":"main","tab_id":TAB,"pane_id":"w1:p2"});
            pane[field] = value.clone();
            runner.respond(reply(json!({"pane":pane})));
            assert!(mux.pane_context("w1:p2").is_err(), "{field}: {value}");
        }
    }

    #[test]
    fn height_uses_the_first_readable_anchor_or_the_last_error() {
        let (runner, mux) = fixture();
        runner.respond(failed("pane_not_found"));
        runner.respond(reply(json!({"layout":{"area":{"height":57}}})));
        assert_eq!(mux.window_height(TAB, &words("a b c")).unwrap(), 57);
        assert_eq!(
            runner.run_argvs(),
            [herdr("pane layout --pane a"), herdr("pane layout --pane b")]
        );
        runner.respond(reply(json!({"layout":{}})));
        runner.respond(failed("server_unavailable"));
        let error = mux
            .window_height(TAB, &words("a b"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("server_unavailable") && error.contains("--pane b"));
    }

    #[test]
    fn tab_names_require_a_matching_id_and_a_structured_rename_reply() {
        let (runner, mux) = fixture();
        let label = " agents | left \r\n";
        let tab = |id: &str| reply(json!({"tab":{"tab_id":id,"label":label}}));
        runner.respond(tab(TAB));
        assert_eq!(mux.window_name(TAB).unwrap(), label);
        assert_eq!(runner.run_argvs(), [herdr("tab get w1:t1")]);
        runner.respond(tab("other"));
        assert!(mux.window_name(TAB).is_err());
        for invalid in ["ok", r#"{"result":null}"#] {
            runner.respond(Ok(invalid.into()));
            assert!(mux.rename_window(TAB, "name").is_err(), "{invalid}");
        }
    }

    fn pane(id: &str, x: i64, y: i64) -> Value {
        json!({"pane_id":id,"rect":{"x":x,"y":y,"width":60}})
    }

    fn layout(panes: Vec<Value>, splits: Vec<Value>) -> Result<String, RunError> {
        reply(json!({"layout":{"panes":panes,"splits":splits}}))
    }

    fn column(side: ColumnSide, members: &str) -> PaneTarget {
        PaneTarget::Column(ColumnTarget {
            window_id: TAB.into(),
            side,
            column_panes: words(members),
            other_panes: words("a"),
        })
    }

    fn spawn(mux: &HerdrMultiplexer, target: PaneTarget) -> Result<SpawnedPane, MultiplexerError> {
        mux.spawn_member_pane(&target, "worker", "/wd", &argv(&["run"]))
    }

    fn tab() -> PaneTarget {
        PaneTarget::NewWindow {
            session: "w1".into(),
            window_name: "agents".into(),
        }
    }

    fn split(runner: &FakeRunner, panes: Vec<Value>) {
        runner.respond(layout(panes, vec![]));
        runner.respond(reply(json!({"pane":{"pane_id":"new"}})));
    }

    #[test]
    fn existing_column_splits_the_live_bottom_even_when_registry_order_differs() {
        let (runner, mux) = fixture();
        split(
            &runner,
            vec![
                pane("a", 0, 0),
                pane("c", 60, 40),
                pane("b", 60, 20),
                pane("d", 60, 0),
            ],
        );
        runner.succeed(2);
        runner.respond(layout(
            vec![pane("c", 60, 40), pane("new", 60, 50)],
            vec![json!({"direction":"down","rect":{"x":60,"width":60},"ratio":0.25})],
        ));
        runner.succeed(1);
        let spawned = spawn(&mux, column(Right, "b c d")).unwrap();
        assert_eq!(spawned.window_id, TAB);
        assert_eq!(spawned.pane_id, "new");
        assert_eq!(
            runner.run_argvs(),
            [
                herdr("pane layout --pane b"),
                herdr("pane split c --direction down --no-focus --cwd /wd"),
                herdr("pane run new run"),
                herdr("pane rename new worker"),
                herdr("pane layout --pane new"),
                herdr("pane resize --pane c --direction down --amount 0.25"),
            ]
        );
    }

    #[test]
    fn equalization_validates_the_entire_plan_before_attempting_resizes() {
        let panes = vec![pane("a", 0, 0), pane("b", 0, 20), pane("c", 0, 40)];
        let first = json!({"direction":"down","rect":{"x":0,"y":0,"width":60},"ratio":0.25});
        let second = json!({"direction":"down","rect":{"x":0,"y":20,"width":60}});
        let mut recordings = Vec::new();
        for (case, ratio, host_failure, expected) in [
            ("missing later ratio", None, false, vec![]),
            (
                "second resize fails",
                Some(0.25),
                true,
                vec![
                    herdr("pane resize --pane a --direction down --amount 0.0833"),
                    herdr("pane resize --pane b --direction down --amount 0.25"),
                ],
            ),
        ] {
            let (runner, mux) = fixture();
            let mut second = second.clone();
            if let Some(ratio) = ratio {
                second["ratio"] = json!(ratio);
            }
            runner.succeed(1);
            if host_failure {
                runner.respond(failed("resize_failed"));
            }
            let splits = [first.clone(), second];
            let error = mux.equalize_columns(&panes, &splits).unwrap_err();
            assert_eq!(runner.run_argvs(), expected, "{case}: {error}");
            recordings.push(json!({
                "raw": layout(panes.clone(), splits.to_vec()).unwrap(),
                "argv": runner.run_argvs(),
                "host_error": host_failure.then(|| herdr_error_stderr("resize_failed")),
            }));
        }
        crate::multiplexer::test_support::record_adapter_case("herdr-resize", json!(recordings));
    }

    #[test]
    fn detached_tab_runs_a_shell_quoted_command_in_its_root() {
        let (runner, mux) = fixture();
        runner.respond(reply(
            json!({"tab":{"tab_id":"t2"},"root_pane":{"pane_id":"root"}}),
        ));
        runner.succeed(2);
        runner.respond(failed("layout_unavailable"));
        let command = argv(&["run", "two words", "a'b"]);
        let spawned = mux
            .spawn_member_pane(&tab(), "worker", "/wd", &command)
            .unwrap();
        assert_eq!(spawned.window_id, "t2");
        assert_eq!(spawned.pane_id, "root");
        let mut run = herdr("pane run root");
        run.push(r#"run 'two words' 'a'"'"'b'"#.into());
        assert_eq!(
            runner.run_argvs(),
            [
                herdr("tab create --workspace w1 --cwd /wd --label agents --no-focus"),
                run,
                herdr("pane rename root worker"),
                herdr("pane layout --pane root"),
            ]
        );
    }

    #[test]
    fn an_unconfirmed_move_reports_the_complete_ordered_result() {
        let (runner, mux) = fixture();
        let result = r#"{"pane":"w1:p5","move_result":{"changed":false},"id":1}"#;
        runner.respond(Ok(format!(r#"{{"result":{result}}}"#)));
        let error = mux.move_to_new_tab("w1:p5").unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("herdr pane move of w1:p5 changed nothing: {result}")
        );
    }

    fn start_moves(runner: &FakeRunner) {
        split(
            runner,
            vec![pane("a", 0, 0), pane("b", 0, 20), pane("c", 0, 40)],
        );
        runner.succeed(2);
        runner.respond(reply(
            json!({"move_result":{"changed":true,"created_tab":{"tab_id":"tmp"}}}),
        ));
    }

    #[test]
    fn empty_columns_split_right_and_move_only_the_chain_that_needs_rebuilding() {
        let cases = [
            ("lone director", Right, vec![]),
            (
                "stacked left",
                Right,
                vec![
                    "pane move b --new-tab --no-focus",
                    "pane move c --tab tmp --split down --target-pane b --no-focus",
                    "pane move b --tab w1:t1 --split down --target-pane a --no-focus",
                    "pane move c --tab w1:t1 --split down --target-pane b --no-focus",
                ],
            ),
            (
                "stacked right",
                Left,
                vec![
                    "pane move a --new-tab --no-focus",
                    "pane move b --tab tmp --split down --target-pane a --no-focus",
                    "pane move c --tab tmp --split down --target-pane b --no-focus",
                    "pane move a --tab w1:t1 --split right --target-pane new --no-focus",
                    "pane move b --tab w1:t1 --split down --target-pane a --no-focus",
                    "pane move c --tab w1:t1 --split down --target-pane b --no-focus",
                ],
            ),
        ];
        for (name, side, moves) in cases {
            let (runner, mux) = fixture();
            if moves.is_empty() {
                split(&runner, vec![pane("a", 0, 0)]);
                runner.succeed(1);
                runner.respond(failed("rename_denied"));
            } else {
                start_moves(&runner);
                for _ in 1..moves.len() {
                    runner.respond(reply(json!({"move_result":{"changed":true}})));
                }
            }
            runner.respond(failed("layout_unavailable"));
            let spawned = spawn(&mux, column(side, "")).unwrap();
            assert_eq!(spawned.pane_id, "new", "{name}");
            let mut expected = vec![
                herdr("pane layout --pane a"),
                herdr("pane split a --direction right --no-focus --cwd /wd"),
                herdr("pane run new run"),
                herdr("pane rename new worker"),
            ];
            expected.extend(moves.into_iter().map(herdr));
            expected.push(herdr("pane layout --pane new"));
            assert_eq!(runner.run_argvs(), expected, "{name}");
        }
    }

    #[test]
    fn interrupted_move_stops_reparenting_and_retains_the_new_pane() {
        let (runner, mux) = fixture();
        start_moves(&runner);
        runner.respond(Err(RunError::Timeout));
        runner.respond(failed("layout_unavailable"));
        assert_eq!(spawn(&mux, column(Left, "")).unwrap().pane_id, "new");
        assert_eq!(
            runner.run_argvs()[4..],
            [
                herdr("pane move a --new-tab --no-focus"),
                herdr("pane move b --tab tmp --split down --target-pane a --no-focus"),
                herdr("pane layout --pane new"),
            ]
        );
    }

    #[test]
    fn invalid_layout_precedes_creation_and_incomplete_replies_leave_cleanup_unknown() {
        let (runner, mux) = fixture();
        runner.respond(reply(json!({"layout":{"panes":[pane("a",0,0)]}})));
        let error = spawn(&mux, column(Right, "")).unwrap_err();
        assert!(error.to_string().contains("splits"));
        assert_eq!(error.pane_cleanup(), None);
        assert_eq!(runner.run_argvs(), [herdr("pane layout --pane a")]);
        runner.respond(layout(vec![pane("a", 0, 0)], vec![]));
        runner.respond(reply(json!({"pane":{"pane_id":" "}})));
        let split = spawn(&mux, column(Right, "")).unwrap_err();
        assert_eq!(split.pane_cleanup(), Some(&PaneCleanup::Unknown));
        runner.respond(reply(json!({"tab":{"tab_id":"t"}})));
        let root = spawn(&mux, tab()).unwrap_err();
        assert_eq!(root.pane_cleanup(), Some(&PaneCleanup::Unknown));
    }

    #[test]
    fn failed_run_attempts_only_the_owned_close_before_any_moves() {
        let (runner, mux) = fixture();
        split(&runner, vec![pane("a", 0, 0), pane("b", 0, 20)]);
        runner.respond(failed("run_denied"));
        runner.respond(failed("close_denied"));
        let error = spawn(&mux, column(Left, "")).unwrap_err();
        assert!(error.to_string().contains("run_denied"));
        assert!(
            matches!(error.pane_cleanup(), Some(PaneCleanup::Attempted{pane_id,error:Some(detail)}) if pane_id=="new" && detail.contains("close_denied"))
        );
        assert_eq!(
            runner.run_argvs()[2..],
            [herdr("pane run new run"), herdr("pane close new")]
        );
    }

    #[test]
    fn failed_run_with_a_closed_pane_retains_the_restoration_diagnostic() {
        let (runner, mux) = fixture();
        split(&runner, vec![pane("a", 0, 0), pane("b", 0, 20)]);
        runner.respond(failed("run_denied"));
        runner.succeed(1);
        runner.respond(failed("restore_denied"));
        let error = spawn(&mux, column(Left, "")).unwrap_err();
        assert!(error.to_string().contains("run_denied"), "{error}");
        assert!(
            matches!(
                error.pane_cleanup(),
                Some(PaneCleanup::ClosedWithRestorationFailure { pane_id, error })
                    if pane_id == "new" && error.contains("restore_denied")
            ),
            "{:?}",
            error.pane_cleanup()
        );
        assert_eq!(
            runner.run_argvs()[2..],
            [
                herdr("pane run new run"),
                herdr("pane close new"),
                herdr("pane list"),
            ]
        );
    }

    fn down(x: i64, y: i64, width: i64, ratio: f64) -> Value {
        json!({"direction":"down","rect":{"x":x,"y":y,"width":width},"ratio":ratio})
    }

    #[test]
    fn restoration_equalizes_every_column_of_the_requested_tab() {
        let (runner, mux) = fixture();
        runner.succeed(1);
        mux.close_pane("w1:px").unwrap();
        assert_eq!(runner.run_argvs(), [herdr("pane close w1:px")]);
        runner.respond(reply(json!({"panes":[
            {"pane_id":"w2:p1","tab_id":"w2:t1"},
            {"pane_id":"d","tab_id":TAB},
            {"pane_id":"a","tab_id":TAB},
        ]})));
        runner.respond(layout(
            vec![
                pane("e", 60, 30),
                pane("a", 0, 0),
                pane("c", 0, 40),
                pane("d", 60, 0),
                pane("b", 0, 20),
            ],
            vec![
                down(0, 20, 60, 0.5),
                down(0, 0, 60, 0.5),
                down(60, 0, 60, 0.7),
                down(60, 0, 120, 0.4),
            ],
        ));
        runner.succeed(2);
        mux.restore_after_close(TAB).unwrap();
        let calls = runner.run_argvs();
        assert_eq!(calls[1], herdr("pane list"));
        assert_eq!(calls[2], herdr("pane layout --pane d"));
        let mut resizes = calls[3..].to_vec();
        resizes.sort();
        assert_eq!(
            resizes,
            [
                herdr("pane resize --pane b --direction up --amount 0.1667"),
                herdr("pane resize --pane e --direction up --amount 0.2"),
            ]
        );
    }

    #[test]
    fn a_gone_pane_still_restores_the_lone_survivor_to_full_width() {
        let (runner, mux) = fixture();
        runner.respond(failed("pane_not_found"));
        runner.respond(reply(json!({"panes":[{"pane_id":"a","tab_id":TAB}]})));
        runner.respond(layout(
            vec![pane("a", 0, 0)],
            vec![json!({"direction":"right","ratio":0.6})],
        ));
        runner.succeed(1);
        mux.kill_pane("b", TAB).unwrap();
        assert_eq!(
            runner.run_argvs(),
            [
                herdr("pane close b"),
                herdr("pane list"),
                herdr("pane layout --pane a"),
                herdr("pane resize --pane a --direction right --amount 0.4"),
            ]
        );
        runner.respond(failed("server_unavailable"));
        assert!(mux.kill_pane("a", TAB).is_err());
    }
}
