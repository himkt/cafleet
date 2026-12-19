#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    use nix::errno::Errno;
    use nix::sys::signal::{Signal, kill};
    use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
    use nix::unistd::Pid;

    use super::{SendErrorKind, Session, SessionError, WaitError, WaitFrom};
    use crate::Size;
    use crate::pty::{Command, Exit};

    const SIZE: Size = Size { rows: 4, cols: 24 };
    const TIMEOUT: Duration = Duration::from_secs(5);

    fn deadline() -> Instant {
        Instant::now() + TIMEOUT
    }

    fn shell(script: &str, size: Size) -> Session {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        Session::spawn(command, size).unwrap()
    }

    fn reap_direct_child(session: &mut Session) -> Exit {
        let until = deadline();
        loop {
            if let Some(exit) = session.child.try_wait().unwrap() {
                return exit;
            }
            assert!(Instant::now() < until, "fixture child did not exit");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn current_checks_the_existing_screen_while_next_output_waits_for_a_new_step() {
        let mut session = shell(
            "stty -echo; printf 'ready\n'; IFS= read -r line; printf 'reply:%s\n' \"$line\"",
            SIZE,
        );
        assert_eq!(session.snapshot().view().contents(), "");
        let initial = session
            .wait_for(WaitFrom::Current, deadline(), |view| {
                view.contents() == "ready" && view.cursor_position() == (1, 0)
            })
            .unwrap();

        let calls = Cell::new(0);
        let same = session
            .wait_for(WaitFrom::Current, deadline(), |view| {
                calls.set(calls.get() + 1);
                view.contents() == "ready"
            })
            .unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(
            same.view().cursor_position(),
            initial.view().cursor_position()
        );

        let idle = session.wait_for(
            WaitFrom::NextOutput,
            Instant::now() + Duration::from_millis(60),
            |_| {
                calls.set(calls.get() + 1);
                true
            },
        );
        assert!(matches!(idle, Err(WaitError::Timeout)));
        assert_eq!(calls.get(), 1);
        assert_eq!(session.snapshot().view().contents(), "ready");

        session.send(b"hello\n", deadline()).unwrap();
        let reply = session
            .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                view.contents().contains("reply:hello")
            })
            .unwrap();
        assert!(reply.view().contents().contains("reply:hello"));
        assert_eq!(initial.view().contents(), "ready");
    }

    #[test]
    fn continuous_output_checks_the_deadline_between_steps_and_can_be_retried() {
        let mut session = shell("while :; do printf 'tick\\r'; done", SIZE);
        session
            .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                view.contents() == "tick"
            })
            .unwrap();
        let seen = Cell::new(0);
        let started = Instant::now();
        let result = session.wait_for(
            WaitFrom::NextOutput,
            started + Duration::from_millis(100),
            |view| {
                if view.contents() == "tick" {
                    seen.set(seen.get() + 1);
                }
                false
            },
        );
        assert!(matches!(result, Err(WaitError::Timeout)));
        assert!(
            seen.get() > 0,
            "the continuously writing child produced an observation"
        );
        assert!(
            started.elapsed() < TIMEOUT,
            "continuous output monopolized the wait"
        );
        assert!(session.snapshot().view().contents().starts_with("tick"));
        let matched = session
            .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                view.contents() == "tick"
            })
            .unwrap();
        assert_eq!(matched.view().contents(), "tick");
    }

    #[test]
    fn predicate_returning_after_the_deadline_cannot_claim_a_match() {
        let mut session = shell(
            "stty -echo; printf 'waiting\n'; IFS= read -r line; printf 'ready'; IFS= read -r line",
            SIZE,
        );
        session
            .wait_for(WaitFrom::Current, deadline(), |view| {
                view.contents() == "waiting" && view.cursor_position() == (1, 0)
            })
            .unwrap();
        session.send(b"go\n", deadline()).unwrap();
        let expired = Instant::now() + Duration::from_millis(400);
        let evaluated = Cell::new(false);
        let result = session.wait_for(WaitFrom::NextOutput, expired, |view| {
            if view.contents() != "waiting\nready" {
                return false;
            }
            evaluated.set(true);
            std::thread::sleep(
                expired.saturating_duration_since(Instant::now()) + Duration::from_millis(10),
            );
            true
        });
        assert!(
            evaluated.get(),
            "the child output reached the predicate before its deadline"
        );
        assert!(matches!(result, Err(WaitError::Timeout)));
        let matched = session
            .wait_for(WaitFrom::Current, deadline(), |view| {
                view.contents() == "waiting\nready"
            })
            .unwrap();
        assert_eq!(matched.view().contents(), "waiting\nready");
    }

    #[test]
    fn resize_applies_retained_output_at_the_old_width_before_resizing_the_child() {
        let initial = Size { rows: 4, cols: 12 };
        let resized = Size { rows: 6, cols: 24 };
        let mut session = shell(
            "stty -echo; printf 'ready\\rabcdefghijklZ'; IFS= read -r line; printf '\\r\\n'; stty size; printf '%s' \"$line\"",
            initial,
        );
        let ready = session
            .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                view.contents() == "ready"
            })
            .unwrap();
        assert_eq!(ready.view().cursor_position(), (0, 5));
        assert_eq!(session.snapshot().view().contents(), "ready");

        session.resize(resized).unwrap();
        let snapshot = session.snapshot();
        assert_eq!(snapshot.view().size(), resized);
        assert_eq!(
            snapshot
                .view()
                .rows(0, resized.cols)
                .take(2)
                .collect::<Vec<_>>(),
            ["abcdefghijkl", "Z"]
        );
        assert_eq!(ready.view().size(), initial);
        assert_eq!(ready.view().contents(), "ready");

        session.send(b"query\n", deadline()).unwrap();
        let reply = session
            .wait_for(WaitFrom::Current, deadline(), |view| {
                view.contents().contains("query")
            })
            .unwrap();
        assert!(reply.view().contents().contains("6 24"));
    }

    #[test]
    fn final_screen_can_match_and_remains_available_after_eof() {
        let mut session = shell("printf 'begin\\rfinal'; exit 7", SIZE);
        assert_eq!(reap_direct_child(&mut session), Exit::Code(7));
        let matched = session
            .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                view.contents() == "final"
            })
            .unwrap();
        assert_eq!(matched.view().contents(), "final");

        let result = session.wait_for(WaitFrom::NextOutput, deadline(), |_| false);
        assert!(matches!(
            result,
            Err(WaitError::Eof {
                status: Some(Exit::Code(7))
            })
        ));
        let error = session.send(b"x", deadline()).unwrap_err();
        assert_eq!(error.accepted, 0);
        assert!(matches!(error.kind, SendErrorKind::Closed));
        assert!(matches!(
            session.resize(Size { rows: 5, cols: 24 }),
            Err(SessionError::Closed)
        ));
        let frozen = session
            .wait_for(WaitFrom::Current, deadline(), |view| {
                view.contents() == "final"
            })
            .unwrap();
        assert_eq!(frozen.view().contents(), "final");
        assert_eq!(session.shutdown().unwrap(), Exit::Code(7));
    }

    #[test]
    fn a_descendant_holding_the_slave_keeps_waiting_until_the_deadline_after_child_exit() {
        let mut session = shell(
            "trap '' HUP; /bin/sleep 2 & printf 'parent done\n'; exit 17",
            SIZE,
        );
        session
            .wait_for(WaitFrom::Current, deadline(), |view| {
                view.contents() == "parent done" && view.cursor_position() == (1, 0)
            })
            .unwrap();
        assert_eq!(reap_direct_child(&mut session), Exit::Code(17));

        let held_open = session.wait_for(
            WaitFrom::NextOutput,
            Instant::now() + Duration::from_millis(100),
            |_| false,
        );
        assert!(
            matches!(held_open, Err(WaitError::Timeout)),
            "{held_open:?}"
        );
        let closed = session.wait_for(WaitFrom::NextOutput, deadline(), |_| false);
        assert!(
            matches!(
                closed,
                Err(WaitError::Eof {
                    status: Some(Exit::Code(17))
                })
            ),
            "{closed:?}"
        );
    }

    #[test]
    fn shutdown_and_drop_reap_a_direct_child_that_ignores_hangup() {
        for (case, explicit) in [("shutdown", true), ("drop", false)] {
            let mut session = shell(
                "trap '' HUP; printf '%s\\n' \"$$\"; exec /bin/sleep 60",
                SIZE,
            );
            let ready = session
                .wait_for(WaitFrom::Current, deadline(), |view| {
                    view.cursor_position() == (1, 0)
                })
                .unwrap();
            let text = ready.view().contents();
            let pid = Pid::from_raw(text.parse::<i32>().unwrap());

            if explicit {
                let status = session.shutdown().unwrap();
                assert_eq!(status, Exit::Signal(Signal::SIGKILL as i32), "{case}");
                assert_eq!(session.shutdown().unwrap(), status, "{case}");
                assert_eq!(session.snapshot().view().contents(), text, "{case}");
                let error = session.send(b"x", deadline()).unwrap_err();
                assert_eq!(error.accepted, 0, "{case}");
                assert!(matches!(error.kind, SendErrorKind::Closed), "{case}");
                assert!(
                    matches!(session.resize(SIZE), Err(SessionError::Closed)),
                    "{case}"
                );
                assert!(
                    matches!(
                        session.wait_for(WaitFrom::Current, deadline(), |_| true),
                        Err(WaitError::Closed)
                    ),
                    "{case}"
                );
            }
            drop(session);
            let observed = waitpid(pid, Some(WaitPidFlag::WNOHANG));
            if observed == Ok(WaitStatus::StillAlive) {
                kill(pid, Signal::SIGKILL).unwrap();
                waitpid(pid, None).unwrap();
            }
            assert_eq!(observed, Err(Errno::ECHILD), "{case}");
        }
    }

    mod scripted {
        use std::cell::RefCell;
        use std::collections::VecDeque;
        use std::io::{self, ErrorKind};
        use std::rc::Rc;

        use super::*;
        use crate::session::{SessionCore, SessionIo};

        type WriteStep = (&'static [u8], io::Result<usize>);

        #[derive(Default)]
        struct Script {
            reads: VecDeque<io::Result<&'static [u8]>>,
            writes: VecDeque<WriteStep>,
            resizes: VecDeque<(Size, io::Result<()>)>,
            accepted: Vec<u8>,
            read_calls: usize,
            write_calls: usize,
        }

        #[derive(Clone, Default)]
        struct ScriptedIo(Rc<RefCell<Script>>);

        impl SessionIo for ScriptedIo {
            fn try_read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                assert!(
                    bytes.len() <= 16 * 1024,
                    "read cap bounds the session buffer"
                );
                let mut script = self.0.borrow_mut();
                script.read_calls += 1;
                let read = script
                    .reads
                    .pop_front()
                    .unwrap_or_else(|| Err(ErrorKind::WouldBlock.into()))?;
                bytes[..read.len()].copy_from_slice(read);
                Ok(read.len())
            }

            fn try_write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                let mut script = self.0.borrow_mut();
                script.write_calls += 1;
                let Some((expected, result)) = script.writes.pop_front() else {
                    return Err(ErrorKind::WouldBlock.into());
                };
                assert_eq!(bytes, expected);
                let count = result?;
                script.accepted.extend_from_slice(&bytes[..count]);
                Ok(count)
            }

            fn resize(&mut self, size: Size) -> io::Result<()> {
                let (expected, result) = self
                    .0
                    .borrow_mut()
                    .resizes
                    .pop_front()
                    .expect("a tested resize has a scripted outcome");
                assert_eq!(size, expected);
                result
            }

            fn wait_ready(&mut self, read: bool, write: bool, _: Instant) -> io::Result<()> {
                assert!(read || write);
                Ok(())
            }
        }

        #[test]
        fn short_writes_advance_only_by_the_accepted_prefix() {
            for (case, suffix, expected) in [
                ("complete suffix", Ok(3), None),
                ("zero write", Ok(0), Some(ErrorKind::WriteZero)),
                (
                    "source error",
                    Err(ErrorKind::PermissionDenied.into()),
                    Some(ErrorKind::PermissionDenied),
                ),
            ] {
                let io = ScriptedIo::default();
                io.0.borrow_mut()
                    .writes
                    .extend([(b"hello".as_slice(), Ok(2)), (b"llo".as_slice(), suffix)]);
                let mut core = SessionCore::new(io.clone(), SIZE).unwrap();
                let result = core.send(b"hello", deadline());
                if let Some(expected) = expected {
                    let error = result.unwrap_err();
                    assert_eq!(error.accepted, 2, "{case}");
                    assert!(
                        matches!(error.kind, SendErrorKind::Io(cause) if cause.kind() == expected),
                        "{case}"
                    );
                    assert_eq!(io.0.borrow().accepted, b"he", "{case}");
                } else {
                    result.unwrap();
                    assert_eq!(io.0.borrow().accepted, b"hello", "{case}");
                }
                assert!(io.0.borrow().writes.is_empty(), "{case}");
                assert_eq!(io.0.borrow().write_calls, 2, "{case}");
            }
        }

        #[test]
        fn blocked_send_models_retained_output_before_reading_to_eof() {
            let io = ScriptedIo::default();
            {
                let mut script = io.0.borrow_mut();
                script.reads.extend([
                    Ok(b"ready\rretained".as_slice()),
                    Ok(b"\r\nremaining".as_slice()),
                    Ok(b"".as_slice()),
                ]);
                script.writes.extend([
                    (b"hello".as_slice(), Ok(2)),
                    (b"llo".as_slice(), Err(ErrorKind::WouldBlock.into())),
                ]);
            }
            let mut core = SessionCore::new(io.clone(), SIZE).unwrap();
            let ready = core
                .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                    view.contents() == "ready"
                })
                .unwrap()
                .expect("first screen appears before EOF");
            assert_eq!(ready.view().contents(), "ready");

            let error = core.send(b"hello", deadline()).unwrap_err();
            assert_eq!(error.accepted, 2);
            assert!(matches!(error.kind, SendErrorKind::Closed));
            assert_eq!(io.0.borrow().accepted, b"he");
            assert!(io.0.borrow().reads.is_empty());
            let after = core.snapshot();
            assert_eq!(after.view().contents(), "retained\nremaining");
            assert_eq!(ready.view().contents(), "ready");

            let error = core.send(b"llo", deadline()).unwrap_err();
            assert_eq!(error.accepted, 0);
            assert!(matches!(error.kind, SendErrorKind::Closed));
            assert!(matches!(core.resize(SIZE), Err(SessionError::Closed)));
        }

        #[test]
        fn read_io_failure_keeps_its_source_in_wait_and_after_a_blocked_send() {
            let io = ScriptedIo::default();
            io.0.borrow_mut()
                .reads
                .push_back(Err(ErrorKind::InvalidData.into()));
            let mut core = SessionCore::new(io, SIZE).unwrap();
            assert!(matches!(
                core.wait_for(WaitFrom::NextOutput, deadline(), |_| true),
                Err(WaitError::Io(cause)) if cause.kind() == ErrorKind::InvalidData
            ));

            let io = ScriptedIo::default();
            io.0.borrow_mut()
                .reads
                .push_back(Err(ErrorKind::BrokenPipe.into()));
            io.0.borrow_mut().writes.extend([
                (b"hello".as_slice(), Ok(2)),
                (b"llo".as_slice(), Err(ErrorKind::WouldBlock.into())),
            ]);
            let mut core = SessionCore::new(io.clone(), SIZE).unwrap();
            let error = core.send(b"hello", deadline()).unwrap_err();
            assert_eq!(error.accepted, 2);
            assert!(
                matches!(error.kind, SendErrorKind::Io(cause) if cause.kind() == ErrorKind::BrokenPipe)
            );
            assert_eq!(io.0.borrow().accepted, b"he");
        }

        #[test]
        fn resize_consumes_the_suffix_at_the_old_geometry_before_committing_new_size() {
            let old = Size { rows: 4, cols: 12 };
            let new = Size { rows: 5, cols: 24 };
            for (case, result, expected_size) in [
                ("success", Ok(()), new),
                (
                    "PTY resize error",
                    Err(ErrorKind::PermissionDenied.into()),
                    old,
                ),
            ] {
                let io = ScriptedIo::default();
                io.0.borrow_mut().reads.extend([
                    Ok(b"ready\rabcdefghijklZ".as_slice()),
                    Ok(b"tail".as_slice()),
                ]);
                let failed = result.is_err();
                io.0.borrow_mut().resizes.push_back((new, result));
                let mut core = SessionCore::new(io.clone(), old).unwrap();
                let ready = core
                    .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                        view.contents() == "ready"
                    })
                    .unwrap()
                    .expect("the first step matches");
                assert_eq!(ready.view().size(), old, "{case}");
                assert_eq!(io.0.borrow().read_calls, 1, "{case}");

                assert!(
                    core.resize(Size {
                        rows: 0,
                        cols: old.cols
                    })
                    .is_err(),
                    "{case}"
                );
                assert_eq!(
                    core.snapshot().view().contents(),
                    "ready",
                    "{case}: invalid dimensions preserve the suffix"
                );
                assert_eq!(io.0.borrow().resizes.len(), 1, "{case}");

                let result = core.resize(new);
                if failed {
                    assert!(
                        matches!(result, Err(SessionError::Io(cause)) if cause.kind() == ErrorKind::PermissionDenied),
                        "{case}"
                    );
                } else {
                    result.unwrap();
                }
                let resized = core.snapshot();
                assert_eq!(resized.view().size(), expected_size, "{case}");
                assert_eq!(
                    resized
                        .view()
                        .rows(0, expected_size.cols)
                        .take(2)
                        .collect::<Vec<_>>(),
                    ["abcdefghijkl", "Z"],
                    "{case}"
                );
                assert_eq!(
                    io.0.borrow().read_calls,
                    1,
                    "{case}: resize handles retained bytes"
                );
                assert!(io.0.borrow().resizes.is_empty(), "{case}");

                let next = core
                    .wait_for(WaitFrom::NextOutput, deadline(), |_| true)
                    .unwrap()
                    .expect("fresh output after resize");
                assert_eq!(
                    next.view()
                        .rows(0, expected_size.cols)
                        .take(2)
                        .collect::<Vec<_>>(),
                    ["abcdefghijkl", "Ztail"],
                    "{case}: retained suffix consumed exactly once"
                );
                assert_eq!(io.0.borrow().read_calls, 2, "{case}");
            }
        }

        #[test]
        fn next_output_can_match_the_first_retained_step_before_another_read() {
            let io = ScriptedIo::default();
            io.0.borrow_mut()
                .reads
                .extend([Ok(b"one\r\ntwo".as_slice()), Ok(b"\r\nthree".as_slice())]);
            let mut core = SessionCore::new(io.clone(), SIZE).unwrap();
            let first = core
                .wait_for(WaitFrom::Current, deadline(), |view| {
                    view.contents() == "one"
                })
                .unwrap()
                .expect("the first read matches");
            assert_eq!(first.view().cursor_position(), (0, 3));

            let next = core
                .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                    view.contents() == "one"
                })
                .unwrap()
                .expect("the retained carriage return leaves the match visible");
            assert_eq!(next.view().cursor_position(), (0, 0));
            assert_eq!(io.0.borrow().read_calls, 1);
            assert_eq!(first.view().cursor_position(), (0, 3));

            let two = core
                .wait_for(WaitFrom::NextOutput, deadline(), |view| {
                    view.contents().contains("two")
                })
                .unwrap()
                .expect("the remaining retained line matches");
            assert_eq!(two.view().contents(), "one\ntwo");
            assert_eq!(io.0.borrow().read_calls, 1);
        }

        #[test]
        fn expired_deadline_skips_io_and_predicates_but_an_empty_send_needs_no_io() {
            let io = ScriptedIo::default();
            let mut core = SessionCore::new(io.clone(), SIZE).unwrap();
            let expired = Instant::now();
            core.send(b"", expired).unwrap();
            let error = core.send(b"hello", expired).unwrap_err();
            assert_eq!(error.accepted, 0);
            assert!(matches!(error.kind, SendErrorKind::Timeout));
            let result = core.wait_for(WaitFrom::Current, expired, |_| {
                panic!("an expired deadline excludes the predicate")
            });
            assert!(matches!(result, Err(WaitError::Timeout)));
            assert_eq!(io.0.borrow().read_calls, 0);
            assert_eq!(io.0.borrow().write_calls, 0);
        }
    }
}
