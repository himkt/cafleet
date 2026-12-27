use crate::multiplexer::BackendCore;
use crate::multiplexer::ColumnSplit;
use crate::multiplexer::CommandRunner;
use crate::multiplexer::Multiplexer;
use crate::multiplexer::MultiplexerContext;
use crate::multiplexer::MultiplexerError;
use crate::multiplexer::PLACEMENT_MISMATCH;
use crate::multiplexer::PaneCleanup;
use crate::multiplexer::PaneTarget;
use crate::multiplexer::RunError;
use crate::multiplexer::SpawnedPane;
use crate::multiplexer::argv;
use crate::multiplexer::layout::{PaneRect, Rect, WindowLayout};
use std::rc::Rc;

const PANE_GONE_MARKERS: [&str; 2] = ["can't find pane", "no such pane"];
const LAYOUT_FORMAT: &str =
    "#{pane_id}|#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}|#{window_height}";

fn is_pane_gone(stderr: &str) -> bool {
    let lowered = stderr.to_lowercase();
    PANE_GONE_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
}

pub(crate) struct TmuxMultiplexer {
    core: BackendCore,
}

impl TmuxMultiplexer {
    pub(crate) fn for_server(runner: Rc<dyn CommandRunner>, socket: &str) -> Self {
        TmuxMultiplexer {
            core: BackendCore {
                runner,
                name: "tmux",
                pane_gone: is_pane_gone,
                server_flag: "-S",
                server: socket.to_owned(),
            },
        }
    }

    /// `format` for `pane` as `display-message` prints it.
    fn display(&self, pane: &str, format: &str) -> Result<String, MultiplexerError> {
        self.core.run(
            &self
                .core
                .argv(&["tmux", "display-message", "-p", "-t", pane, format]),
        )
    }
}

fn unexpected_output(out: &str) -> MultiplexerError {
    MultiplexerError::new(format!("unexpected tmux display-message output: {out:?}"))
}

impl Multiplexer for TmuxMultiplexer {
    fn core(&self) -> &BackendCore {
        &self.core
    }

    fn bounded(&self, deadline: crate::time::Deadline) -> Box<dyn Multiplexer> {
        Box::new(Self {
            core: self.core.bounded(deadline),
        })
    }

    /// tmux prints `||` and exits 0 for a missing pane, so an empty field or another pane id
    /// means the server has no such pane.
    fn pane_context(&self, pane: &str) -> Result<Option<MultiplexerContext>, MultiplexerError> {
        let out = self.display(pane, "#{session_name}|#{window_id}|#{pane_id}")?;
        let [session, window_id, pane_id] = out
            .trim()
            .splitn(3, '|')
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|_| unexpected_output(&out))?;
        let found = !session.is_empty() && !window_id.is_empty() && pane_id == pane;
        Ok(found.then(|| MultiplexerContext {
            session: session.to_owned(),
            window_id: window_id.to_owned(),
            pane_id: pane_id.to_owned(),
        }))
    }

    /// tmux prints an empty line for a missing window, so the echoed window ID must match.
    fn window_name(&self, window_id: &str) -> Result<String, MultiplexerError> {
        let out = self.display(window_id, "#{window_id}|#{window_name}")?;
        let (echoed, name) = out
            .strip_suffix('\n')
            .ok_or_else(|| unexpected_output(&out))?
            .split_once('|')
            .ok_or_else(|| unexpected_output(&out))?;
        if echoed != window_id {
            return Err(unexpected_output(&out));
        }
        Ok(name.to_owned())
    }

    /// A reply naming another or no pane means the server has no such pane.
    fn pane_process(&self, pane: &str) -> Result<Option<i64>, MultiplexerError> {
        let out = self.display(pane, "#{pane_id}|#{pane_pid}")?;
        let (pane_id, pid) = out
            .trim()
            .split_once('|')
            .ok_or_else(|| unexpected_output(&out))?;
        if pane_id != pane {
            return Ok(None);
        }
        let pid = pid
            .parse::<i64>()
            .ok()
            .filter(|pid| *pid > 0)
            .ok_or_else(|| unexpected_output(&out))?;
        Ok(Some(pid))
    }

    fn check_key_target(
        &self,
        pane: &str,
        placement: &crate::broker::Placement,
        deadline: crate::time::Deadline,
    ) -> Result<(), MultiplexerError> {
        let target = self.core.press_run(
            &self.core.argv(&[
                "tmux",
                "display-message",
                "-p",
                "-t",
                pane,
                "#{pane_id}|#{window_id}|#{session_name}",
            ]),
            deadline,
            false,
        )?;
        let parts: Vec<_> = target.trim().splitn(3, '|').collect();
        if parts
            != [
                pane,
                placement.concrete_window_id(),
                placement.mux_session.as_str(),
            ]
        {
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
        let mut argv = self.core.argv(&["tmux", "send-keys", "-t", pane_id]);
        argv.extend(keys.tmux_arguments());
        self.core.send_keys(&argv, deadline)
    }

    fn window_layout(
        &self,
        session: &str,
        window_id: &str,
        anchors: &[String],
    ) -> Result<WindowLayout, MultiplexerError> {
        let anchor = anchors.first().expect("an occupied window has an anchor");
        self.require_pane_context(anchor, session, window_id)?;
        self.read_window_layout(window_id)?
            .ok_or_else(|| MultiplexerError::new(format!("missing tmux window {window_id}")))
    }

    fn spawn_member_pane(
        &self,
        target: &PaneTarget,
        pane_name: &str,
        cwd: &str,
        command: &[String],
    ) -> Result<SpawnedPane, MultiplexerError> {
        let (spawned, session) = match target {
            PaneTarget::Column(column) => {
                column.validate(self, super::MuxBackend::Tmux)?;
                let pane_id = self.split_into(&column.split, command)?;
                if column.managed_panes.contains(&pane_id) {
                    return Err(
                        MultiplexerError::new("tmux split returned a managed pane ID")
                            .with_pane_cleanup(PaneCleanup::Unknown),
                    );
                }
                (
                    SpawnedPane {
                        pane_id,
                        window_id: column.window_id.clone(),
                    },
                    &column.session,
                )
            }
            PaneTarget::NewWindow {
                session,
                window_name,
            } => (
                self.new_window(session, window_name, cwd, command)?,
                session,
            ),
        };
        self.require_pane_context(&spawned.pane_id, session, &spawned.window_id)
            .map_err(|error| error.with_pane_cleanup(PaneCleanup::Unknown))?;
        let _ = self.core.run(&self.core.argv(&[
            "tmux",
            "select-pane",
            "-t",
            &spawned.pane_id,
            "-T",
            pane_name,
        ]));
        if let PaneTarget::Column(column) = target {
            let mut panes = column.managed_panes.clone();
            panes.push(spawned.pane_id.clone());
            if let Err(error) = self.equalize_window(
                &spawned.window_id,
                &panes,
                column.director_pane.as_deref(),
                Some(&spawned.pane_id),
            ) {
                eprintln!(
                    "window {} could not be equalized: {error}",
                    spawned.window_id
                );
            }
        }
        Ok(spawned)
    }

    fn read_pane(&self, pane_id: &str, fetch_depth: u64) -> Result<String, MultiplexerError> {
        self.core.run(&self.core.argv(&[
            "tmux",
            "capture-pane",
            "-p",
            "-e",
            "-t",
            pane_id,
            "-S",
            &format!("-{fetch_depth}"),
        ]))
    }

    fn close_pane(&self, target_pane_id: &str) -> Result<(), MultiplexerError> {
        self.core.run_tolerating_missing(&self.core.argv(&[
            "tmux",
            "kill-pane",
            "-t",
            target_pane_id,
        ]))
    }

    fn restore_after_close(
        &self,
        window_id: &str,
        managed_panes: &[String],
        director_pane: Option<&str>,
    ) -> Result<(), MultiplexerError> {
        self.equalize_window(window_id, managed_panes, director_pane, None)
    }
}

impl TmuxMultiplexer {
    /// The new pane's ID from a split; any failure leaves no confirmed pane to clean up.
    fn split_into(
        &self,
        split: &ColumnSplit,
        command: &[String],
    ) -> Result<String, MultiplexerError> {
        let mut args = match split {
            ColumnSplit::Below(bottom) => {
                self.core
                    .argv(&["tmux", "split-window", "-v", "-d", "-t", bottom])
            }
            ColumnSplit::RightOf(pane) => self.core.argv(&[
                "tmux",
                "split-window",
                "-h",
                "-f",
                "-l",
                "50%",
                "-d",
                "-t",
                pane,
            ]),
        };
        args.extend(argv(&["-P", "-F", "#{pane_id}"]));
        args.extend(command.iter().cloned());
        let pane_id = self.core.run_creating_pane(&args)?.trim().to_owned();
        if !tmux_id(&pane_id, '%') {
            return Err(
                MultiplexerError::new("tmux split-window returned an invalid pane ID")
                    .with_pane_cleanup(PaneCleanup::Unknown),
            );
        }
        Ok(pane_id)
    }

    fn new_window(
        &self,
        session: &str,
        window_name: &str,
        cwd: &str,
        command: &[String],
    ) -> Result<SpawnedPane, MultiplexerError> {
        let mut args = self.core.argv(&[
            "tmux",
            "new-window",
            "-d",
            "-t",
            &format!("{session}:"),
            "-n",
            window_name,
            "-c",
            cwd,
            "-P",
            "-F",
            "#{window_id}|#{pane_id}",
        ]);
        args.extend(command.iter().cloned());
        let out = self.core.run_creating_pane(&args)?;
        match out.trim().split_once('|') {
            Some((window_id, pane_id)) if tmux_id(window_id, '@') && tmux_id(pane_id, '%') => {
                Ok(SpawnedPane {
                    pane_id: pane_id.to_owned(),
                    window_id: window_id.to_owned(),
                })
            }
            _ => Err(
                MultiplexerError::new(format!("unexpected tmux new-window output: {out:?}"))
                    .with_pane_cleanup(PaneCleanup::Unknown),
            ),
        }
    }

    fn read_window_layout(
        &self,
        window_id: &str,
    ) -> Result<Option<WindowLayout>, MultiplexerError> {
        let argv = self
            .core
            .argv(&["tmux", "list-panes", "-t", window_id, "-F", LAYOUT_FORMAT]);
        let listing = match self.core.runner.run(&argv) {
            Ok(listing) => listing,
            Err(RunError::Failed { ref stderr }) if stderr.contains("can't find window") => {
                return Ok(None);
            }
            Err(error) => return Err(self.core.map_error(&argv, error)),
        };
        let invalid =
            || MultiplexerError::new(format!("unexpected tmux list-panes output: {listing:?}"));
        let mut panes = Vec::new();
        let mut window_height = None;
        for line in listing.lines() {
            let [pane_id, x, y, width, height, rows] = line.split('|').collect::<Vec<_>>()[..]
            else {
                return Err(invalid());
            };
            let number = |field: &str| field.parse::<i64>().map_err(|_| invalid());
            let rows = number(rows)?;
            if !tmux_id(pane_id, '%') || window_height.is_some_and(|previous| previous != rows) {
                return Err(invalid());
            }
            window_height = Some(rows);
            panes.push(PaneRect {
                pane_id: pane_id.to_owned(),
                rect: Rect::new(number(x)?, number(y)?, number(width)?, number(height)?)?,
            });
        }
        let width = panes
            .iter()
            .map(|pane| pane.rect.right())
            .max()
            .ok_or_else(invalid)?;
        let area = Rect::new(0, 0, width, window_height.expect("the layout has a pane"))?;
        Ok(Some(WindowLayout {
            area,
            panes,
            gap: 1,
        }))
    }

    fn equalize_window(
        &self,
        window_id: &str,
        managed: &[String],
        director: Option<&str>,
        changed_pane: Option<&str>,
    ) -> Result<(), MultiplexerError> {
        let Some(layout) = self.read_window_layout(window_id)? else {
            return if managed.is_empty() {
                Ok(())
            } else {
                Err(MultiplexerError::new(format!(
                    "missing tmux window {window_id}"
                )))
            };
        };
        layout.fully_managed(managed)?;
        let columns = layout.columns(director)?;
        for column in columns.iter().filter(|column| {
            column.len() >= 2
                && changed_pane
                    .is_none_or(|changed| column.iter().any(|pane| pane.pane_id == changed))
        }) {
            self.core.run(&self.core.argv(&[
                "tmux",
                "select-layout",
                "-E",
                "-t",
                &column[0].pane_id,
            ]))?;
        }
        Ok(())
    }
}

fn tmux_id(id: &str, prefix: char) -> bool {
    id.strip_prefix(prefix).is_some_and(|digits| {
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::multiplexer::test_support::{FakeRunner, words};
    use crate::multiplexer::{ColumnSplit, ColumnTarget};

    const LIST_FORMAT: &str =
        "#{pane_id}|#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}|#{window_height}";
    const CONTEXT_FORMAT: &str = "#{session_name}|#{window_id}|#{pane_id}";

    fn on_server(runner: Rc<FakeRunner>) -> TmuxMultiplexer {
        TmuxMultiplexer::for_server(runner, "/sock")
    }

    fn tmux(parts: &[&str]) -> Vec<String> {
        let mut command = argv(&["tmux", "-S", "/sock"]);
        command.extend(argv(parts));
        command
    }

    fn failed(stderr: &str) -> Result<String, RunError> {
        Err(RunError::Failed {
            stderr: stderr.into(),
        })
    }

    #[test]
    fn only_the_matching_pane_can_supply_a_positive_pid() {
        let runner = FakeRunner::with_binary("tmux");
        let mux = on_server(runner.clone());
        let read = |reply: &str| {
            runner.respond(Ok(reply.into()));
            mux.pane_process("%3")
        };
        assert_eq!(read("%3|47\n").unwrap(), Some(47));
        assert_eq!(
            runner.run_argvs(),
            [words(
                "tmux -S /sock display-message -p -t %3 #{pane_id}|#{pane_pid}"
            )]
        );
        assert_eq!(read("|").unwrap(), None);
        assert_eq!(read("%30|47").unwrap(), None);
        assert!(read("%3|0").is_err());
        assert!(read("%3|x").is_err());
    }

    #[test]
    fn capture_discards_the_ansi_blank_tail_before_slicing_rows() {
        let runner = FakeRunner::with_binary("tmux");
        let mux = on_server(runner.clone());
        assert!(mux.capture_pane("%5", 0).is_err());
        let raw = "old\nfirst\n\nx\rY\n\x1b[31m  \x1b[0m\n";
        for (lines, expected) in [(3, "first\n\nx\rY"), (i64::MAX, "old\nfirst\n\nx\rY")] {
            runner.respond(Ok(raw.into()));
            let captured = mux.capture_pane("%5", lines).unwrap();
            assert_eq!(captured, expected, "{lines}");
        }
        assert_eq!(
            runner.run_argvs(),
            [
                words("tmux -S /sock capture-pane -p -e -t %5 -S -1003"),
                words("tmux -S /sock capture-pane -p -e -t %5 -S -9223372036854776807"),
            ]
        );
    }

    #[test]
    fn window_reads_target_concrete_ids_and_preserve_name_bytes() {
        let runner = FakeRunner::with_binary("tmux");
        let mux = on_server(runner.clone());
        runner.respond(Ok("@1|a|b\r\nc\n".into()));
        assert_eq!(mux.window_name("@1").unwrap(), "a|b\r\nc");
        assert_eq!(
            runner.run_argvs(),
            [words(
                "tmux -S /sock display-message -p -t @1 #{window_id}|#{window_name}"
            ),]
        );
        runner.respond(Ok("@2|a|b\r\nc\n".into()));
        assert!(mux.window_name("@1").is_err());
        for (reply, expected) in [("@1\n", None), ("@1|\n", Some(""))] {
            runner.respond(Ok(reply.into()));
            let result = mux.window_name("@1").ok();
            assert_eq!(result.as_deref(), expected, "{reply:?}");
        }
    }

    fn new_window() -> PaneTarget {
        PaneTarget::NewWindow {
            session: "main".into(),
            window_name: "worker".into(),
        }
    }

    #[test]
    fn new_window_preserves_argv_and_succeeds_after_title_failure() {
        let runner = FakeRunner::with_binary("tmux");
        runner.respond(Ok("@4|%3".into()));
        runner.respond(Ok("main|@4|%3".into()));
        runner.respond(failed("title denied"));
        let spawned = on_server(runner.clone())
            .spawn_member_pane(&new_window(), "title", "/wd", &argv(&["run", "two words"]))
            .unwrap();
        assert_eq!(spawned.pane_id, "%3");
        assert_eq!(spawned.window_id, "@4");
        let mut command = words(
            "tmux -S /sock new-window -d -t main: -n worker -c /wd -P -F #{window_id}|#{pane_id} run",
        );
        command.push("two words".into());
        assert_eq!(
            runner.run_argvs(),
            [
                command,
                tmux(&["display-message", "-p", "-t", "%3", CONTEXT_FORMAT]),
                tmux(&["select-pane", "-t", "%3", "-T", "title"]),
            ]
        );
    }

    #[test]
    fn existing_column_revalidates_the_bottom_and_equalizes_only_its_stack() {
        let column = PaneTarget::Column(ColumnTarget {
            session: "main".into(),
            window_id: "@1".into(),
            managed_panes: words("%0 %2 %1"),
            director_pane: Some("%0".into()),
            split: ColumnSplit::Below("%2".into()),
        });
        let layout = tmux(&["list-panes", "-t", "@1", "-F", LIST_FORMAT]);
        let identity = tmux(&["display-message", "-p", "-t", "%0", CONTEXT_FORMAT]);
        let original = "%0|0|0|60|51|51\n%2|61|26|59|25|51\n%1|61|0|59|25|51\n";
        let changed = "%0|0|0|60|51|51\n%1|61|26|59|25|51\n%2|61|0|59|25|51\n";
        let runner = FakeRunner::with_binary("tmux");
        runner.respond(Ok("main|@1|%0".into()));
        runner.respond(Ok(changed.into()));
        let error = on_server(runner.clone())
            .spawn_member_pane(&column, "title", "/wd", &argv(&["run"]))
            .unwrap_err();
        assert_eq!(error.into_pane_cleanup(), None);
        assert_eq!(runner.run_argvs(), [identity.clone(), layout.clone()]);

        let runner = FakeRunner::with_binary("tmux");
        runner.respond(Ok("main|@1|%0".into()));
        runner.respond(Ok(original.into()));
        runner.respond(Ok("%3".into()));
        runner.respond(Ok("main|@1|%3".into()));
        runner.succeed(1);
        runner.respond(Ok(
            "%0|0|0|60|51|51\n%1|61|0|59|25|51\n%2|61|26|59|12|51\n%3|61|39|59|12|51\n".into(),
        ));
        runner.succeed(1);
        let spawned = on_server(runner.clone())
            .spawn_member_pane(&column, "title", "/wd", &argv(&["run"]))
            .unwrap();
        assert_eq!(spawned.pane_id, "%3");
        assert_eq!(
            runner.run_argvs(),
            [
                identity,
                layout.clone(),
                words("tmux -S /sock split-window -v -d -t %2 -P -F #{pane_id} run"),
                tmux(&["display-message", "-p", "-t", "%3", CONTEXT_FORMAT]),
                tmux(&["select-pane", "-t", "%3", "-T", "title"]),
                layout,
                tmux(&["select-layout", "-E", "-t", "%1"]),
            ]
        );
    }

    #[test]
    fn only_launched_creations_can_leave_an_unknown_pane() {
        let cases = [
            ("incomplete", Ok("@4|".into()), Some(PaneCleanup::Unknown)),
            ("started", failed("lost server"), Some(PaneCleanup::Unknown)),
            ("prelaunch", Err(RunError::deadline_expired()), None),
        ];
        for (name, reply, cleanup) in cases {
            let runner = FakeRunner::with_binary("tmux");
            runner.respond(reply);
            let error = on_server(runner)
                .spawn_member_pane(&new_window(), "worker", "/wd", &[])
                .unwrap_err();
            assert_eq!(error.into_pane_cleanup(), cleanup, "{name}");
        }
    }

    #[test]
    fn close_and_restore_tolerate_only_missing_targets() {
        let runner = FakeRunner::with_binary("tmux");
        let mux = on_server(runner.clone());
        runner.respond(failed("No Such Pane: %7"));
        mux.close_pane("%7").unwrap();
        runner.respond(failed("can't find pane: %7"));
        mux.close_pane("%7").unwrap();
        runner.respond(failed("denied"));
        assert!(mux.close_pane("%7").is_err());
        runner.respond(failed("can't find window: @4"));
        mux.restore_after_close("@4", &[], None).unwrap();
        runner.respond(failed("denied"));
        assert!(mux.restore_after_close("@4", &words("%20"), None).is_err());
    }

    #[test]
    fn close_pane_closes_only_and_restoration_equalizes_the_requested_window_later() {
        let runner = FakeRunner::with_binary("tmux");
        runner.succeed(1);
        let mux = on_server(runner.clone());
        mux.close_pane("%7").unwrap();
        assert_eq!(runner.run_argvs(), vec![tmux(&["kill-pane", "-t", "%7"])]);
        let mixed = "%20|0|0|60|25|51\r\n%21|0|26|60|25|51\n%22|61|0|59|51|51\n";
        runner.respond(Ok(mixed.into()));
        runner.succeed(1);
        mux.restore_after_close("@4", &words("%20 %21 %22"), None)
            .unwrap();
        assert_eq!(
            runner.run_argvs()[1..],
            [
                tmux(&["list-panes", "-t", "@4", "-F", LIST_FORMAT]),
                tmux(&["select-layout", "-E", "-t", "%20"]),
            ]
        );
        let previous = runner.run_argvs().len();
        runner.respond(Ok(mixed.into()));
        assert!(
            mux.restore_after_close("@4", &words("%20 %21"), None)
                .is_err()
        );
        assert_eq!(
            runner.run_argvs()[previous..],
            [tmux(&["list-panes", "-t", "@4", "-F", LIST_FORMAT])]
        );
    }
}
