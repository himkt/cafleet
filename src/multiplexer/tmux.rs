use crate::multiplexer::BackendCore;
use crate::multiplexer::ColumnTarget;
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
use crate::multiplexer::layout::ColumnSide;
use std::rc::Rc;

const PANE_GONE_MARKERS: [&str; 2] = ["can't find pane", "no such pane"];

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

    fn rename_window(&self, window_id: &str, name: &str) -> Result<(), MultiplexerError> {
        self.core.run(
            &self
                .core
                .argv(&["tmux", "rename-window", "-t", window_id, name]),
        )?;
        Ok(())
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

    fn window_height(&self, window_id: &str, _anchors: &[String]) -> Result<i64, MultiplexerError> {
        let out = self.display(window_id, "#{window_height}")?;
        out.trim()
            .parse::<i64>()
            .ok()
            .filter(|height| *height > 0)
            .ok_or_else(|| unexpected_output(&out))
    }

    fn spawn_member_pane(
        &self,
        target: &PaneTarget,
        pane_name: &str,
        cwd: &str,
        command: &[String],
    ) -> Result<SpawnedPane, MultiplexerError> {
        let spawned = match target {
            PaneTarget::Column(column) => SpawnedPane {
                pane_id: self.split_into(column, command)?,
                window_id: column.window_id.clone(),
            },
            PaneTarget::NewWindow {
                session,
                window_name,
            } => self.new_window(session, window_name, cwd, command)?,
        };
        let _ = self.core.run(&self.core.argv(&[
            "tmux",
            "select-pane",
            "-t",
            &spawned.pane_id,
            "-T",
            pane_name,
        ]));
        let _ = self.equalize_window(&spawned.window_id);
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

    fn restore_after_close(&self, window_id: &str) -> Result<(), MultiplexerError> {
        self.equalize_window(window_id)
    }
}

impl TmuxMultiplexer {
    /// The new pane's ID from a split; any failure leaves no confirmed pane to clean up.
    fn split_into(
        &self,
        column: &ColumnTarget,
        command: &[String],
    ) -> Result<String, MultiplexerError> {
        let mut args = match column.column_panes.last() {
            Some(bottom) => self
                .core
                .argv(&["tmux", "split-window", "-v", "-d", "-t", bottom]),
            None => {
                let beside = column
                    .other_panes
                    .first()
                    .expect("an empty column's window holds the opposite column");
                let mut parts = vec!["tmux", "split-window", "-h", "-f"];
                if column.side == ColumnSide::Left {
                    parts.push("-b");
                }
                parts.extend(["-l", "50%", "-d", "-t", beside]);
                self.core.argv(&parts)
            }
        };
        args.extend(argv(&["-P", "-F", "#{pane_id}"]));
        args.extend(command.iter().cloned());
        let pane_id = self.core.run_creating_pane(&args)?.trim().to_owned();
        if pane_id.is_empty() {
            return Err(
                MultiplexerError::new("tmux split-window returned an empty pane ID")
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
            Some((window_id, pane_id)) if !window_id.is_empty() && !pane_id.is_empty() => {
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

    /// Spreads each column (panes sharing `pane_left`) of `window_id` evenly; a window that no
    /// longer exists has nothing to restore.
    fn equalize_window(&self, window_id: &str) -> Result<(), MultiplexerError> {
        let argv = self.core.argv(&[
            "tmux",
            "list-panes",
            "-t",
            window_id,
            "-F",
            "#{pane_id}|#{pane_left}",
        ]);
        let listing = match self.core.runner.run(&argv) {
            Ok(listing) => listing,
            Err(RunError::Failed { ref stderr }) if stderr.contains("can't find window") => {
                return Ok(());
            }
            Err(error) => return Err(self.core.map_error(&argv, error)),
        };
        let mut columns: Vec<(&str, Vec<&str>)> = Vec::new();
        for line in listing.lines().filter(|line| !line.trim().is_empty()) {
            let (pane_id, left) = line.split_once('|').ok_or_else(|| {
                MultiplexerError::new(format!("unexpected tmux list-panes output: {listing:?}"))
            })?;
            match columns
                .iter_mut()
                .find(|(column_left, _)| *column_left == left)
            {
                Some((_, panes)) => panes.push(pane_id),
                None => columns.push((left, vec![pane_id])),
            }
        }
        for (_, panes) in columns.iter().filter(|(_, panes)| panes.len() >= 2) {
            self.core.run(
                &self
                    .core
                    .argv(&["tmux", "select-layout", "-E", "-t", panes[0]]),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::multiplexer::test_support::{FakeRunner, words};
    use ColumnSide::{Left, Right};

    const LIST_FORMAT: &str = "#{pane_id}|#{pane_left}";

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
            if lines == i64::MAX {
                crate::multiplexer::test_support::record_adapter_case(
                    "tmux-capture",
                    serde_json::json!({
                        "raw": raw, "argv": runner.run_argvs().last().unwrap(), "output": captured,
                    }),
                );
            }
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
        runner.respond(Ok("40\n".into()));
        assert_eq!(mux.window_height("@1", &argv(&["%2"])).unwrap(), 40);
        runner.respond(Ok("@1|a|b\r\nc\n".into()));
        assert_eq!(mux.window_name("@1").unwrap(), "a|b\r\nc");
        assert_eq!(
            runner.run_argvs(),
            [
                words("tmux -S /sock display-message -p -t @1 #{window_height}"),
                words("tmux -S /sock display-message -p -t @1 #{window_id}|#{window_name}"),
            ]
        );
        runner.respond(Ok("@2|a|b\r\nc\n".into()));
        assert!(mux.window_name("@1").is_err());
        let mut recordings = Vec::new();
        for (reply, expected) in [("@1\n", None), ("@1|\n", Some(""))] {
            runner.respond(Ok(reply.into()));
            let result = mux.window_name("@1").ok();
            assert_eq!(result.as_deref(), expected, "{reply:?}");
            recordings.push(serde_json::json!({"raw": reply, "output": result,
                "argv": runner.run_argvs().last().unwrap()}));
        }
        crate::multiplexer::test_support::record_adapter_case(
            "tmux-window",
            serde_json::json!(recordings),
        );
        runner.respond(Ok("0".into()));
        assert!(mux.window_height("@1", &[]).is_err());
    }

    fn new_window() -> PaneTarget {
        PaneTarget::NewWindow {
            session: "main".into(),
            window_name: "worker".into(),
        }
    }

    #[test]
    fn creation_targets_the_column_or_new_window_and_equalizes_after_title_failure() {
        let column = |side, panes| {
            PaneTarget::Column(ColumnTarget {
                window_id: "@1".into(),
                side,
                column_panes: words(panes),
                other_panes: words("%0 %9"),
            })
        };
        let cases = [
            (
                column(Right, "%1 %2"),
                "split-window -v -d -t %2 -P -F #{pane_id}",
                "%3",
                "@1",
            ),
            (
                column(Right, ""),
                "split-window -h -f -l 50% -d -t %0 -P -F #{pane_id}",
                "%3",
                "@1",
            ),
            (
                column(Left, ""),
                "split-window -h -f -b -l 50% -d -t %0 -P -F #{pane_id}",
                "%3",
                "@1",
            ),
            (
                new_window(),
                "new-window -d -t main: -n worker -c /wd -P -F #{window_id}|#{pane_id}",
                "@4|%3",
                "@4",
            ),
        ];
        for (target, create, reply, window) in cases {
            let runner = FakeRunner::with_binary("tmux");
            runner.respond(Ok(reply.into()));
            if window == "@4" {
                runner.respond(failed("title denied"));
            } else {
                runner.succeed(1);
            }
            runner.respond(Ok("%0|0\n%1|60\n%2|0\n%3|60".into()));
            runner.succeed(2);
            let spawned = on_server(runner.clone())
                .spawn_member_pane(&target, "title", "/wd", &argv(&["run", "two words"]))
                .unwrap();
            assert_eq!(spawned.pane_id, "%3", "{create}");
            assert_eq!(spawned.window_id, window, "{create}");
            let mut command = words(&format!("tmux -S /sock {create} run"));
            command.push("two words".into());
            assert_eq!(
                runner.run_argvs(),
                [
                    command,
                    words("tmux -S /sock select-pane -t %3 -T title"),
                    tmux(&["list-panes", "-t", window, "-F", LIST_FORMAT]),
                    words("tmux -S /sock select-layout -E -t %0"),
                    words("tmux -S /sock select-layout -E -t %1"),
                ],
                "{create}"
            );
        }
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
        assert!(mux.kill_pane("%7", "@4").is_err());
        runner.respond(failed("can't find window: @4"));
        mux.restore_after_close("@4").unwrap();
        runner.respond(failed("denied"));
        assert!(mux.restore_after_close("@4").is_err());
    }

    #[test]
    fn close_pane_closes_only_and_restoration_equalizes_the_requested_window_later() {
        let runner = FakeRunner::with_binary("tmux");
        runner.succeed(1);
        let mux = on_server(runner.clone());
        mux.close_pane("%7").unwrap();
        assert_eq!(runner.run_argvs(), vec![tmux(&["kill-pane", "-t", "%7"])]);
        let mixed = "%20|0\r\n%21|0\n%22|61\n";
        runner.respond(Ok(mixed.into()));
        runner.succeed(1);
        mux.restore_after_close("@4").unwrap();
        assert_eq!(
            runner.run_argvs()[1..],
            [
                tmux(&["list-panes", "-t", "@4", "-F", LIST_FORMAT]),
                tmux(&["select-layout", "-E", "-t", "%20"]),
            ]
        );
        let first = runner.run_argvs()[1..].to_vec();
        let previous = runner.run_argvs().len();
        let malformed = "%20\n%21\n";
        runner.respond(Ok(malformed.into()));
        assert!(mux.restore_after_close("@4").is_err());
        assert_eq!(
            runner.run_argvs()[previous..],
            [tmux(&["list-panes", "-t", "@4", "-F", LIST_FORMAT])]
        );
        crate::multiplexer::test_support::record_adapter_case(
            "tmux-restore",
            serde_json::json!([
                {"raw": mixed, "argv": first, "ok": true},
                {"raw": malformed, "argv": &runner.run_argvs()[previous..], "ok": false},
            ]),
        );
    }
}
