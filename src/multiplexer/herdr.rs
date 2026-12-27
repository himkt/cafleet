use crate::multiplexer::BackendCore;
use crate::multiplexer::ColumnSplit;
use crate::multiplexer::CommandRunner;
use crate::multiplexer::Multiplexer;
use crate::multiplexer::MultiplexerContext;
use crate::multiplexer::MultiplexerError;
use crate::multiplexer::PLACEMENT_MISMATCH;
use crate::multiplexer::PaneCleanup;
use crate::multiplexer::PaneOwnership;
use crate::multiplexer::PaneTarget;
use crate::multiplexer::SpawnedPane;
use crate::multiplexer::layout::{PaneRect, Rect, WindowLayout};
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

fn rectangle(value: &Value) -> Result<Rect, MultiplexerError> {
    let number = |key: &str| {
        value[key].as_i64().ok_or_else(|| {
            MultiplexerError::new(format!("herdr pane layout missing integer {key}"))
        })
    };
    Rect::new(
        number("x")?,
        number("y")?,
        number("width")?,
        number("height")?,
    )
}

fn geometry(layout: &Value) -> Result<WindowLayout, MultiplexerError> {
    let area = rectangle(&layout["area"])?;
    let panes = array_field(layout, "pane layout", "panes")?
        .iter()
        .map(|pane| {
            Ok(PaneRect {
                pane_id: str_field(pane, "pane layout", "pane_id")?.to_owned(),
                rect: rectangle(&pane["rect"])?,
            })
        })
        .collect::<Result<_, MultiplexerError>>()?;
    Ok(WindowLayout {
        area,
        panes,
        gap: 0,
    })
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

    fn read_tab_layout(
        &self,
        anchor: &str,
        tab_id: &str,
        workspace: Option<&str>,
    ) -> Result<Value, MultiplexerError> {
        let mut result = self.run_json(
            &self
                .core
                .argv(&["herdr", "pane", "layout", "--pane", anchor]),
        )?;
        let layout = result["layout"].take();
        let actual_workspace = str_field(&layout, "pane layout", "workspace_id")?;
        if actual_workspace.is_empty()
            || workspace.is_some_and(|expected| expected != actual_workspace)
            || str_field(&layout, "pane layout", "tab_id")? != tab_id
            || layout["zoomed"].as_bool() == Some(true)
        {
            return Err(MultiplexerError::new(format!(
                "herdr pane {anchor} returned a different or zoomed layout for tab {tab_id}"
            )));
        }
        Ok(layout)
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

    fn window_layout(
        &self,
        session: &str,
        window_id: &str,
        anchors: &[String],
    ) -> Result<WindowLayout, MultiplexerError> {
        let anchor = anchors.first().expect("an occupied tab has an anchor");
        let native = self.read_tab_layout(anchor, window_id, Some(session))?;
        let layout = geometry(&native)?;
        let splits = array_field(&native, "pane layout", "splits")?;
        if !layout.shared(anchors)? {
            self.equalization_plan(&layout, splits, None, None)?;
        }
        Ok(layout)
    }

    fn spawn_member_pane(
        &self,
        target: &PaneTarget,
        pane_name: &str,
        cwd: &str,
        command: &[String],
    ) -> Result<SpawnedPane, MultiplexerError> {
        let (spawned, session, survivors, director) = match target {
            PaneTarget::Column(column) => {
                column.validate(self, super::MuxBackend::Herdr)?;
                let (pane, direction) = match &column.split {
                    ColumnSplit::Below(pane) => (pane, "down"),
                    ColumnSplit::RightOf(pane) => (pane, "right"),
                };
                let pane_id =
                    self.split_pane(pane, direction, cwd, &column.session, &column.window_id)?;
                if column.managed_panes.contains(&pane_id) {
                    return Err(
                        MultiplexerError::new("herdr split returned a managed pane ID")
                            .with_pane_cleanup(PaneCleanup::Unknown),
                    );
                }
                (
                    SpawnedPane {
                        pane_id,
                        window_id: column.window_id.clone(),
                    },
                    &column.session,
                    column.managed_panes.as_slice(),
                    column.director_pane.as_deref(),
                )
            }
            PaneTarget::NewWindow {
                session,
                window_name,
            } => (
                self.create_tab(session, window_name, cwd)?,
                session,
                &[][..],
                None,
            ),
        };
        let mut owned = PaneOwnership::new(spawned.pane_id.clone(), |id| {
            self.close_owned_pane(id, session, &spawned.window_id)?;
            Ok(self
                .restore_managed_tab(&spawned.window_id, survivors, director, Some(session))
                .err())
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
        if matches!(target, PaneTarget::Column(_))
            && let Err(error) = self.equalize_after_spawn(&spawned, session, survivors, director)
        {
            eprintln!(
                "window {} could not be equalized: {error}",
                spawned.window_id
            );
        }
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

    fn restore_after_close(
        &self,
        tab_id: &str,
        managed: &[String],
        director: Option<&str>,
    ) -> Result<(), MultiplexerError> {
        self.restore_managed_tab(tab_id, managed, director, None)
    }
}

impl HerdrMultiplexer {
    fn restore_managed_tab(
        &self,
        tab_id: &str,
        managed: &[String],
        director: Option<&str>,
        workspace: Option<&str>,
    ) -> Result<(), MultiplexerError> {
        let Some(anchor) = managed.first() else {
            let result = self.run_json(&self.core.argv(&["herdr", "pane", "list"]))?;
            for pane in array_field(&result, "pane list", "panes")? {
                if str_field(pane, "pane list", "tab_id")? == tab_id {
                    return Err(MultiplexerError::new(
                        "live window contains unrelated panes",
                    ));
                }
            }
            return Ok(());
        };
        let native = self.read_tab_layout(anchor, tab_id, workspace)?;
        let layout = geometry(&native)?;
        layout.fully_managed(managed)?;
        let splits = array_field(&native, "pane layout", "splits")?;
        if self.restore_lone_pane_full_width(&layout, splits)? {
            let workspace = str_field(&native, "pane layout", "workspace_id")?;
            let restored = self.read_tab_layout(anchor, tab_id, Some(workspace))?;
            let restored = geometry(&restored)?;
            restored.fully_managed(managed)?;
            restored.columns(director)?;
            return Ok(());
        }
        self.equalize_columns(&layout, splits, director, None)
    }
    fn split_pane(
        &self,
        pane_id: &str,
        direction: &str,
        cwd: &str,
        session: &str,
        window_id: &str,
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
        let id = self.verify_created_pane(&result["pane"], "pane split", session, window_id)?;
        if id == pane_id {
            return Err(
                MultiplexerError::new("herdr split returned its anchor pane")
                    .with_pane_cleanup(PaneCleanup::Unknown),
            );
        }
        Ok(id)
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
        if window_id.trim().is_empty() {
            return Err(unknown(MultiplexerError::new(
                "herdr tab create returned a blank ID",
            )));
        }
        let pane_id =
            self.verify_created_pane(&result["root_pane"], "tab create", session, window_id)?;
        Ok(SpawnedPane {
            pane_id,
            window_id: window_id.to_owned(),
        })
    }

    fn verify_created_pane(
        &self,
        pane: &Value,
        context: &str,
        session: &str,
        window_id: &str,
    ) -> Result<String, MultiplexerError> {
        let verify = || {
            let id = created_pane_id(pane, context)?;
            match (pane.get("workspace_id"), pane.get("tab_id")) {
                (None, None) => self.require_pane_context(&id, session, window_id)?,
                (Some(workspace), Some(tab))
                    if workspace.as_str() == Some(session) && tab.as_str() == Some(window_id) => {}
                _ => {
                    return Err(MultiplexerError::new(format!(
                        "herdr {context} returned a pane outside window {window_id}"
                    )));
                }
            }
            Ok(id)
        };
        verify().map_err(|error: MultiplexerError| error.with_pane_cleanup(PaneCleanup::Unknown))
    }

    fn equalize_after_spawn(
        &self,
        spawned: &SpawnedPane,
        session: &str,
        survivors: &[String],
        director: Option<&str>,
    ) -> Result<(), MultiplexerError> {
        let native = self.read_tab_layout(&spawned.pane_id, &spawned.window_id, Some(session))?;
        let layout = geometry(&native)?;
        let mut managed = survivors.to_vec();
        managed.push(spawned.pane_id.clone());
        layout.fully_managed(&managed)?;
        self.equalize_columns(
            &layout,
            array_field(&native, "pane layout", "splits")?,
            director,
            Some(&spawned.pane_id),
        )
    }

    fn equalize_columns(
        &self,
        layout: &WindowLayout,
        splits: &[Value],
        director: Option<&str>,
        changed_pane: Option<&str>,
    ) -> Result<(), MultiplexerError> {
        for argv in self.equalization_plan(layout, splits, director, changed_pane)? {
            self.core.run(&argv)?;
        }
        Ok(())
    }

    fn equalization_plan(
        &self,
        layout: &WindowLayout,
        splits: &[Value],
        director: Option<&str>,
        changed_pane: Option<&str>,
    ) -> Result<Vec<Vec<String>>, MultiplexerError> {
        let columns = layout.columns(director)?;
        let splits = splits
            .iter()
            .map(LayoutSplit::parse)
            .collect::<Result<Vec<_>, _>>()?;
        let horizontal: Vec<_> = splits.iter().filter(|split| !split.down).collect();
        let supported = match (columns.as_slice(), horizontal.as_slice()) {
            ([_], []) => true,
            ([left, _], [root]) => {
                let divider = layout.area.x as f64 + layout.area.width as f64 * root.ratio;
                root.rect == layout.area && (left[0].rect.right() as f64 - divider).abs() <= 1.0
            }
            _ => false,
        };
        if !supported || splits.len() != layout.panes.len() - 1 {
            return Err(MultiplexerError::new(
                "herdr split tree does not form independent stacks",
            ));
        }
        let mut plan = Vec::new();
        for column in &columns {
            let mut column_plan = Vec::new();
            self.plan_equalize_column(column, &splits, &mut column_plan)?;
            if changed_pane.is_none_or(|changed| column.iter().any(|pane| pane.pane_id == changed))
            {
                plan.extend(column_plan);
            }
        }
        Ok(plan)
    }

    fn plan_equalize_column(
        &self,
        panes: &[&PaneRect],
        splits: &[LayoutSplit],
        plan: &mut Vec<Vec<String>>,
    ) -> Result<(), MultiplexerError> {
        let [first, _, ..] = panes else {
            return Ok(());
        };
        let last = panes.last().expect("the stack has at least two panes");
        let bounds = Rect {
            height: last.rect.bottom() - first.rect.y,
            ..first.rect
        };
        let mut matches = splits
            .iter()
            .filter(|split| split.down && split.rect == bounds);
        let split = matches
            .next()
            .filter(|_| matches.next().is_none())
            .ok_or_else(|| {
                MultiplexerError::new("herdr split tree does not match the live stack")
            })?;
        let separator = bounds.y as f64 + bounds.height as f64 * split.ratio;
        let middle = (1..panes.len())
            .min_by(|&a, &b| {
                (panes[a].rect.y as f64 - separator)
                    .abs()
                    .total_cmp(&(panes[b].rect.y as f64 - separator).abs())
            })
            .expect("the stack has a separator");
        if (panes[middle].rect.y as f64 - separator).abs() > 1.0 {
            return Err(MultiplexerError::new(
                "herdr split ratio does not match the live stack",
            ));
        }
        let delta = round4(middle as f64 / panes.len() as f64 - split.ratio);
        if delta.abs() >= 1e-3 {
            let (pane, direction) = if delta > 0.0 {
                (panes[middle - 1], "down")
            } else {
                (panes[middle], "up")
            };
            plan.push(self.resize(&pane.pane_id, direction, delta.abs()));
        }
        let (top, bottom) = panes.split_at(middle);
        self.plan_equalize_column(top, splits, plan)?;
        self.plan_equalize_column(bottom, splits, plan)
    }

    fn resize(&self, pane: &str, direction: &str, amount: f64) -> Vec<String> {
        self.core.argv(&[
            "herdr",
            "pane",
            "resize",
            "--pane",
            pane,
            "--direction",
            direction,
            "--amount",
            &amount.to_string(),
        ])
    }

    fn restore_lone_pane_full_width(
        &self,
        layout: &WindowLayout,
        splits: &[Value],
    ) -> Result<bool, MultiplexerError> {
        let ([pane], [split]) = (layout.panes.as_slice(), splits) else {
            return Ok(false);
        };
        if pane.rect == layout.area {
            return Ok(false);
        }
        let split = LayoutSplit::parse(split)?;
        let expected_right = layout.area.x as f64 + layout.area.width as f64 * split.ratio;
        if split.down
            || split.rect != layout.area
            || pane.rect.x != layout.area.x
            || pane.rect.y != layout.area.y
            || pane.rect.height != layout.area.height
            || pane.rect.width >= layout.area.width
            || (pane.rect.right() as f64 - expected_right).abs() > 1.0
        {
            return Err(MultiplexerError::new(
                "herdr sole survivor has an unsupported residual split",
            ));
        }
        let delta = round4(1.0 - split.ratio);
        if delta <= 0.0 {
            return Err(MultiplexerError::new(
                "herdr sole survivor has no resizable residual split",
            ));
        }
        self.core.run(&self.resize(&pane.pane_id, "right", delta))?;
        Ok(true)
    }
}

struct LayoutSplit {
    rect: Rect,
    down: bool,
    ratio: f64,
}

impl LayoutSplit {
    fn parse(split: &Value) -> Result<Self, MultiplexerError> {
        let down = match str_field(split, "pane layout", "direction")? {
            "down" => true,
            "right" => false,
            _ => return Err(MultiplexerError::new("unsupported herdr split direction")),
        };
        let ratio = f64_field(split, "pane layout", "ratio")?;
        if !(0.0 < ratio && ratio <= 1.0) {
            return Err(MultiplexerError::new("unsupported herdr split ratio"));
        }
        Ok(Self {
            rect: rectangle(&split["rect"])?,
            down,
            ratio,
        })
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::multiplexer::test_support::{FakeRunner, herdr_envelope, herdr_error_stderr, words};
    use crate::multiplexer::{ColumnSplit, ColumnTarget, RunError, argv};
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
    fn tab_names_require_a_matching_id_and_a_structured_read_reply() {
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
            assert!(mux.window_name(TAB).is_err(), "{invalid}");
        }
    }

    fn rect(id: &str, x: i64, y: i64, width: i64, height: i64) -> Value {
        json!({"pane_id":id,"rect":{"x":x,"y":y,"width":width,"height":height}})
    }

    fn right(ratio: f64) -> Value {
        json!({"direction":"right","ratio":ratio,"rect":{"x":0,"y":0,"width":120,"height":60}})
    }

    fn layout(panes: Vec<Value>, splits: Vec<Value>) -> Result<String, RunError> {
        reply(json!({"layout":{
            "workspace_id":"w1",
            "tab_id":TAB,
            "area":{"x":0,"y":0,"width":120,"height":60},
            "panes":panes,
            "splits":splits
        }}))
    }

    fn column(split: ColumnSplit, members: &str) -> PaneTarget {
        PaneTarget::Column(ColumnTarget {
            session: "w1".into(),
            window_id: TAB.into(),
            managed_panes: words(members),
            director_pane: Some("a".into()),
            split,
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

    fn singleton() -> Result<String, RunError> {
        layout(vec![rect("a", 0, 0, 120, 60)], vec![])
    }

    fn open_right() -> PaneTarget {
        column(ColumnSplit::RightOf("a".into()), "a")
    }

    fn split(runner: &FakeRunner) {
        runner.respond(singleton());
        runner.respond(reply(
            json!({"pane":{"pane_id":"new","workspace_id":"w1","tab_id":TAB}}),
        ));
    }

    #[test]
    fn existing_column_revalidates_the_live_pane_set_before_splitting() {
        let target = column(ColumnSplit::Below("c".into()), "a c b");
        let panes = [
            rect("a", 0, 0, 60, 60),
            rect("c", 60, 30, 60, 30),
            rect("b", 60, 0, 60, 30),
        ];
        let splits = vec![right(0.5), down(60, 0, 60, 60, 0.5)];
        let (runner, mux) = fixture();
        let mut replaced = panes.to_vec();
        replaced[1]["pane_id"] = json!("foreign");
        runner.respond(layout(replaced, splits.clone()));
        let error = spawn(&mux, target.clone()).unwrap_err();
        assert_eq!(error.pane_cleanup(), None);
        assert_eq!(runner.run_argvs(), [herdr("pane layout --pane a")]);

        let (runner, mux) = fixture();
        runner.respond(layout(panes.to_vec(), splits));
        runner.respond(reply(
            json!({"pane":{"pane_id":"new","workspace_id":"w1","tab_id":TAB}}),
        ));
        runner.succeed(2);
        runner.respond(layout(
            vec![
                rect("a", 0, 0, 60, 60),
                rect("c", 60, 30, 60, 15),
                rect("b", 60, 0, 60, 30),
                rect("new", 60, 45, 60, 15),
            ],
            vec![
                right(0.5),
                down(60, 0, 60, 60, 0.5),
                down(60, 30, 60, 30, 0.5),
            ],
        ));
        runner.succeed(1);
        let spawned = spawn(&mux, target).unwrap();
        assert_eq!(spawned.window_id, TAB);
        assert_eq!(spawned.pane_id, "new");
        assert_eq!(
            runner.run_argvs(),
            [
                herdr("pane layout --pane a"),
                herdr("pane split c --direction down --no-focus --cwd /wd"),
                herdr("pane run new run"),
                herdr("pane rename new worker"),
                herdr("pane layout --pane new"),
                herdr("pane resize --pane c --direction up --amount 0.1667"),
            ]
        );
    }

    #[test]
    fn equalization_validates_the_entire_plan_before_attempting_resizes() {
        let panes = vec![
            rect("a", 0, 0, 120, 15),
            rect("b", 0, 15, 120, 11),
            rect("c", 0, 26, 120, 34),
        ];
        let first = down(0, 0, 120, 60, 0.25);
        for (case, missing_ratio, expected) in [
            ("missing later ratio", true, vec![]),
            (
                "second resize fails",
                false,
                vec![
                    herdr("pane resize --pane a --direction down --amount 0.0833"),
                    herdr("pane resize --pane b --direction down --amount 0.25"),
                ],
            ),
        ] {
            let (runner, mux) = fixture();
            let mut second = down(0, 15, 120, 45, 0.25);
            if missing_ratio {
                second.as_object_mut().unwrap().remove("ratio");
            }
            runner.respond(layout(panes.clone(), vec![first.clone(), second]));
            if !missing_ratio {
                runner.succeed(1);
                runner.respond(failed("resize_failed"));
            }
            let error = mux
                .restore_after_close(TAB, &words("a b c"), None)
                .unwrap_err();
            let calls = runner.run_argvs();
            assert_eq!(calls[0], herdr("pane layout --pane a"));
            assert_eq!(calls[1..], expected, "{case}: {error}");
        }
    }

    #[test]
    fn detached_tab_runs_a_shell_quoted_command_in_its_root() {
        let (runner, mux) = fixture();
        runner.respond(reply(json!({
            "tab":{"tab_id":"t2"},
            "root_pane":{"pane_id":"root","workspace_id":"w1","tab_id":"t2"}
        })));
        runner.succeed(2);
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
            ]
        );
    }

    #[test]
    fn invalid_layout_precedes_creation_and_incomplete_replies_leave_cleanup_unknown() {
        let (runner, mux) = fixture();
        runner.respond(reply(json!({"layout":{"panes":[rect("a",0,0,120,60)]}})));
        let error = spawn(&mux, open_right()).unwrap_err();
        assert!(error.to_string().contains(TAB));
        assert_eq!(error.pane_cleanup(), None);
        assert_eq!(runner.run_argvs(), [herdr("pane layout --pane a")]);
        runner.respond(singleton());
        runner.respond(reply(json!({"pane":{"pane_id":" "}})));
        let split = spawn(&mux, open_right()).unwrap_err();
        assert_eq!(split.pane_cleanup(), Some(&PaneCleanup::Unknown));
        runner.respond(reply(json!({"tab":{"tab_id":"t"}})));
        let root = spawn(&mux, tab()).unwrap_err();
        assert_eq!(root.pane_cleanup(), Some(&PaneCleanup::Unknown));
    }

    #[test]
    fn failed_run_attempts_only_the_owned_close() {
        for (tab, detail) in [(TAB, "close_denied"), ("w1:t2", "changed placement")] {
            let (runner, mux) = fixture();
            split(&runner);
            runner.respond(failed("run_denied"));
            runner.respond(reply(json!({
                "pane":{"pane_id":"new","workspace_id":"w1","tab_id":tab}
            })));
            let mut expected = vec![herdr("pane run new run"), herdr("pane current --pane new")];
            if tab == TAB {
                runner.respond(failed("close_denied"));
                expected.push(herdr("pane close new"));
            }
            let error = spawn(&mux, open_right()).unwrap_err();
            assert!(error.to_string().contains("run_denied"));
            assert!(
                matches!(
                    error.pane_cleanup(),
                    Some(PaneCleanup::Attempted { pane_id, error: Some(error) })
                        if pane_id == "new" && error.contains(detail)
                ),
                "{error:?}"
            );
            assert_eq!(runner.run_argvs()[2..], expected);
        }
    }

    #[test]
    fn failed_run_with_a_closed_pane_retains_the_restoration_diagnostic() {
        let (runner, mux) = fixture();
        split(&runner);
        runner.respond(failed("run_denied"));
        runner.respond(reply(
            json!({"pane":{"pane_id":"new","workspace_id":"w1","tab_id":TAB}}),
        ));
        runner.succeed(1);
        runner.respond(failed("restore_denied"));
        let error = spawn(&mux, open_right()).unwrap_err();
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
                herdr("pane current --pane new"),
                herdr("pane close new"),
                herdr("pane layout --pane a"),
            ]
        );
    }

    fn down(x: i64, y: i64, width: i64, height: i64, ratio: f64) -> Value {
        json!({"direction":"down","rect":{"x":x,"y":y,"width":width,"height":height},"ratio":ratio})
    }

    #[test]
    fn restoration_equalizes_every_column_of_the_requested_tab() {
        let (runner, mux) = fixture();
        runner.succeed(1);
        mux.close_pane("w1:px").unwrap();
        assert_eq!(runner.run_argvs(), [herdr("pane close w1:px")]);
        runner.respond(layout(
            vec![
                rect("e", 60, 42, 60, 18),
                rect("a", 0, 0, 60, 30),
                rect("c", 0, 45, 60, 15),
                rect("d", 60, 0, 60, 42),
                rect("b", 0, 30, 60, 15),
            ],
            vec![
                right(0.5),
                down(0, 30, 60, 30, 0.5),
                down(0, 0, 60, 60, 0.5),
                down(60, 0, 60, 60, 0.7),
            ],
        ));
        runner.succeed(2);
        mux.restore_after_close(TAB, &words("d a b c e"), None)
            .unwrap();
        let calls = runner.run_argvs();
        assert_eq!(calls[1], herdr("pane layout --pane d"));
        let mut resizes = calls[2..].to_vec();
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
        mux.close_pane("b").unwrap();
        runner.respond(layout(vec![rect("a", 0, 0, 72, 60)], vec![right(0.6)]));
        runner.succeed(1);
        runner.respond(singleton());
        mux.restore_after_close(TAB, &words("a"), None).unwrap();
        assert_eq!(
            runner.run_argvs(),
            [
                herdr("pane close b"),
                herdr("pane layout --pane a"),
                herdr("pane resize --pane a --direction right --amount 0.4"),
                herdr("pane layout --pane a"),
            ]
        );
        runner.respond(failed("server_unavailable"));
        assert!(mux.close_pane("a").is_err());
    }
}
