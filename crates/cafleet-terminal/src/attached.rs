#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::panic::catch_unwind;

    use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
    use nix::pty::{Winsize, openpty};
    use nix::sys::termios::{LocalFlags, Termios, tcgetattr};

    use super::{AttachedTerminal, is_terminal, set_status, size};
    use crate::Size;

    const GEOMETRY: Size = Size { rows: 19, cols: 73 };

    fn terminal_pair() -> (File, File) {
        let pair = openpty(
            Some(&Winsize {
                ws_row: GEOMETRY.rows,
                ws_col: GEOMETRY.cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            }),
            None,
        )
        .unwrap();
        for fd in [&pair.master, &pair.slave] {
            fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).unwrap();
        }
        (File::from(pair.master), File::from(pair.slave))
    }

    fn flags(fd: &File) -> OFlag {
        OFlag::from_bits_retain(fcntl(fd, FcntlArg::F_GETFL).unwrap())
    }

    fn comparable_termios(settings: Termios) -> Termios {
        #[cfg(target_os = "macos")]
        let settings = {
            // macOS sets PENDIN when TCSANOW restores canonical input.
            let mut settings = settings;
            settings.local_flags.remove(LocalFlags::PENDIN);
            settings
        };
        settings
    }

    fn assert_restored(fd: &File, before: &Termios, status: OFlag, case: &str) {
        assert_eq!(
            comparable_termios(tcgetattr(fd).unwrap()),
            comparable_termios(before.clone()),
            "{case}: termios"
        );
        assert_eq!(flags(fd), status, "{case}: file status");
    }

    fn read_byte(mut source: impl Read) -> u8 {
        let mut byte = [0];
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match source.read(&mut byte) {
                Ok(1) => return byte[0],
                Err(cause)
                    if matches!(
                        cause.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                result => panic!("unexpected fixture read result: {result:?}"),
            }
            assert!(
                std::time::Instant::now() < deadline,
                "fixture byte did not arrive"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn construction_and_size_queries_leave_the_attached_terminal_unchanged() {
        let (_master, slave) = terminal_pair();
        let before = tcgetattr(&slave).unwrap();
        let status = flags(&slave);
        let null = File::open("/dev/null").unwrap();
        assert!(is_terminal(&slave));
        assert!(!is_terminal(&null));
        assert!(size(&null).is_err());
        assert_eq!(size(&slave).unwrap(), GEOMETRY);
        let mut attached = AttachedTerminal::new(&slave).unwrap();
        assert_eq!(attached.size().unwrap(), GEOMETRY);
        assert!(attached.endpoints().is_err());
        assert_restored(&slave, &before, status, "created owner");
        drop(attached);
        assert_restored(&slave, &before, status, "dropped owner");
    }

    #[test]
    fn explicit_restore_recovers_aliased_streams_in_either_setup_order() {
        for (case, raw_first) in [("member order", true), ("Director order", false)] {
            let (_master, slave) = terminal_pair();
            let alias = slave.try_clone().unwrap();
            let before = tcgetattr(&slave).unwrap();
            let status = flags(&slave);
            assert!(!status.contains(OFlag::O_NONBLOCK), "{case}");

            let mut attached = AttachedTerminal::new(&slave).unwrap();
            if raw_first {
                attached.enter_raw().unwrap();
                attached.configure_nonblocking(&alias).unwrap();
            } else {
                attached.configure_nonblocking(&alias).unwrap();
                attached.enter_raw().unwrap();
            }
            let raw = tcgetattr(&slave).unwrap();
            assert!(
                !raw.local_flags
                    .intersects(LocalFlags::ICANON | LocalFlags::ECHO),
                "{case}"
            );
            assert_eq!(flags(&slave), status | OFlag::O_NONBLOCK, "{case}");
            assert_eq!(flags(&alias), status | OFlag::O_NONBLOCK, "{case}");

            for _ in 0..2 {
                attached.restore().unwrap();
                assert_restored(&slave, &before, status, case);
                assert_restored(&alias, &before, status, case);
            }
            drop(attached);
            assert_restored(&alias, &before, status, case);
        }
    }

    #[test]
    fn configured_endpoints_lend_both_streams_for_nonblocking_io() {
        let (mut master, slave) = terminal_pair();
        let alias = slave.try_clone().unwrap();
        let mut attached = AttachedTerminal::new(&slave).unwrap();
        attached.enter_raw().unwrap();
        attached.configure_nonblocking(&alias).unwrap();
        let (mut input, mut output) = attached.endpoints().unwrap();
        assert_eq!(
            input.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        master.write_all(b"i").unwrap();
        assert_eq!(read_byte(input), b'i');
        output.write_all(b"o").unwrap();
        output.flush().unwrap();
        set_status(&master, flags(&master) | OFlag::O_NONBLOCK).unwrap();
        assert_eq!(read_byte(master), b'o');
    }

    #[test]
    fn partial_nonblocking_setup_restores_both_original_statuses() {
        for (case, alias_streams) in [
            ("aliased descriptions", true),
            ("independent descriptions", false),
        ] {
            let (_master, slave) = terminal_pair();
            let (_other_master, other_slave) = terminal_pair();
            let output = if alias_streams {
                slave.try_clone().unwrap()
            } else {
                other_slave
            };
            let input_status = flags(&slave);
            let output_status = flags(&output);
            let original = tcgetattr(&slave).unwrap();
            let mut attached = AttachedTerminal::new(&slave).unwrap();
            attached.enter_raw().unwrap();

            let mut attempted_nonblocking = 0;
            let configured = attached.configure_with(&output, |file, status| {
                if status.contains(OFlag::O_NONBLOCK) {
                    attempted_nonblocking += 1;
                    if attempted_nonblocking == 2 {
                        assert!(
                            flags(&slave).contains(OFlag::O_NONBLOCK),
                            "{case}: input changes first"
                        );
                        return Err(io::Error::from_raw_os_error(nix::libc::EIO));
                    }
                }
                set_status(file, status)
            });
            assert!(configured.is_err(), "{case}");
            assert_eq!(attempted_nonblocking, 2, "{case}");
            assert!(attached.endpoints().is_err(), "{case}");
            assert_eq!(flags(&slave), input_status, "{case}: input rollback");
            assert_eq!(flags(&output), output_status, "{case}: output rollback");
            drop(attached);
            assert_restored(&slave, &original, input_status, case);
        }
    }

    #[test]
    fn drop_restores_aliased_streams_on_scope_exit_and_unwind() {
        for (case, unwind) in [("normal scope exit", false), ("unwind", true)] {
            let (_master, slave) = terminal_pair();
            let alias = slave.try_clone().unwrap();
            let before = tcgetattr(&slave).unwrap();
            let status = flags(&slave);

            let outcome = catch_unwind(|| {
                let mut attached = AttachedTerminal::new(&slave).unwrap();
                attached.configure_nonblocking(&alias).unwrap();
                attached.enter_raw().unwrap();
                assert!(flags(&alias).contains(OFlag::O_NONBLOCK), "{case}");
                if unwind {
                    std::panic::panic_any("fixture unwind");
                }
            });
            match outcome {
                Ok(()) => assert!(!unwind, "{case}"),
                Err(panic) => assert_eq!(
                    panic.downcast_ref::<&str>(),
                    Some(&"fixture unwind"),
                    "{case}"
                ),
            }
            assert_restored(&slave, &before, status, case);
            assert_restored(&alias, &before, status, case);
        }
    }
}
