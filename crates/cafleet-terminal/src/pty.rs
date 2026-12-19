#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::io::ErrorKind;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::time::{Duration, Instant};

    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    use super::{Command, Exit, Pty, PtyChild};
    use crate::Size;

    const SIZE: Size = Size { rows: 24, cols: 80 };
    const TIMEOUT: Duration = Duration::from_secs(5);

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    struct OwnedChild(PtyChild);

    impl Drop for OwnedChild {
        fn drop(&mut self) {
            if matches!(self.0.try_wait(), Ok(None)) {
                let pid =
                    Pid::from_raw(i32::try_from(self.0.pid()).expect("Unix child PID fits pid_t"));
                let _ = kill(pid, Signal::SIGKILL);
                let deadline = Instant::now() + TIMEOUT;
                while Instant::now() < deadline && matches!(self.0.try_wait(), Ok(None)) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }
    }

    fn reap(child: &mut OwnedChild) -> Exit {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(exit) = child.0.try_wait().unwrap() {
                return exit;
            }
            assert!(Instant::now() < deadline, "the PTY child did not exit");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn read_until(pty: &mut Pty, mut done: impl FnMut(&[u8], bool) -> bool) -> Vec<u8> {
        let deadline = Instant::now() + TIMEOUT;
        let mut output = Vec::new();
        let mut buf = [0; 256];
        loop {
            let eof = match pty.try_read(&mut buf) {
                Ok(0) => true,
                Ok(count) => {
                    output.extend_from_slice(&buf[..count]);
                    false
                }
                Err(cause)
                    if matches!(cause.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
                {
                    false
                }
                Err(cause) => panic!("reading fixture PTY: {cause}"),
            };
            if done(&output, eof) {
                return output;
            }
            assert!(
                !eof && Instant::now() < deadline,
                "waiting for fixture output: {output:?}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn read_to_eof(pty: &mut Pty) -> Vec<u8> {
        read_until(pty, |_, eof| eof)
    }

    #[test]
    fn default_working_directory_comes_from_the_caller_even_outside_home() {
        let caller = std::env::current_dir().unwrap().canonicalize().unwrap();
        let home = std::path::Path::new("/");
        assert_ne!(
            caller, home,
            "the crate test runs outside the fixture home directory"
        );
        let mut command = shell("pwd -P");
        command.env("HOME", home);
        let mut pty = Pty::prepare(SIZE).unwrap();
        let mut child = OwnedChild(pty.spawn(&command).unwrap());
        let output = read_to_eof(&mut pty);
        assert_eq!(
            String::from_utf8(output)
                .unwrap()
                .trim_end_matches(['\r', '\n']),
            caller.to_str().unwrap()
        );
        assert_eq!(reap(&mut child), Exit::Code(0));
    }

    #[test]
    fn spawn_resolves_relative_working_directory_and_passes_literal_args_and_environment() {
        let caller = std::env::current_dir().unwrap();
        let expected_cwd = caller.join("src").canonicalize().unwrap();
        let inherited = std::env::var_os("PATH").expect("the test harness inherits PATH");
        let literal = "assignment '$x' backticks 世界";
        let native = b"raw-\xff";
        let mut command = shell(
            "printf '%s\n' \"$1\" \"$CAFLEET_PTY_TEST_VALUE\" \"$3\"; [ \"$PATH\" = \"$2\" ] || exit 11; pwd -P; exit 7",
        );
        command.args([
            OsString::from("fixture"),
            literal.into(),
            inherited,
            OsString::from_vec(native.to_vec()),
        ]);
        command.current_dir("src");
        command.env("CAFLEET_PTY_TEST_VALUE", "literal-$x");

        let mut pty = Pty::prepare(SIZE).unwrap();
        assert!(pty.as_fd().is_some());
        let mut child = OwnedChild(pty.spawn(&command).unwrap());
        assert!(child.0.pid() > 0);
        assert!(pty.spawn(&command).is_err());
        let output = read_to_eof(&mut pty);
        let lines = output
            .strip_suffix(b"\n")
            .expect("the fixture prints newline-terminated output")
            .split(|&byte| byte == b'\n')
            .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
            .collect::<Vec<_>>();
        assert_eq!(
            lines,
            [
                literal.as_bytes(),
                b"literal-$x",
                native,
                expected_cwd.as_os_str().as_bytes()
            ]
        );
        assert_eq!(reap(&mut child), Exit::Code(7));
        assert_eq!(child.0.try_wait().unwrap(), Some(Exit::Code(7)));
        assert!(pty.spawn(&command).is_err());
    }

    #[test]
    fn spawn_rejects_an_invalid_working_directory_before_consuming_the_slave() {
        let missing = std::env::current_exe().unwrap().join("not-a-directory");
        let mut invalid = shell("exit 99");
        invalid.current_dir(missing);
        let mut pty = Pty::prepare(SIZE).unwrap();
        assert!(pty.spawn(&invalid).is_err());
        let mut child = OwnedChild(pty.spawn(&shell("printf 'started\n'")).unwrap());
        assert_eq!(
            String::from_utf8(read_to_eof(&mut pty)).unwrap().trim(),
            "started"
        );
        assert_eq!(reap(&mut child), Exit::Code(0));
    }

    #[test]
    fn spawn_rejects_empty_executables_and_invalid_native_arguments_or_environment() {
        let nul = OsString::from_vec(b"before\0after".to_vec());
        let mut bad_arg = shell("exit 99");
        bad_arg.args([nul.clone()]);
        let mut bad_name = shell("exit 99");
        bad_name.env("INVALID=NAME", "value");
        let mut empty_name = shell("exit 99");
        empty_name.env("", "value");
        let mut bad_value = shell("exit 99");
        bad_value.env("CAFLEET_PTY_TEST_VALUE", nul.clone());
        let mut pty = Pty::prepare(SIZE).unwrap();
        for (name, command) in [
            ("empty executable", Command::new("")),
            ("executable with NUL", Command::new(nul)),
            ("argument with NUL", bad_arg),
            ("environment name with equals", bad_name),
            ("empty environment name", empty_name),
            ("environment value with NUL", bad_value),
        ] {
            assert!(pty.spawn(&command).is_err(), "{name}");
            assert!(pty.as_fd().is_some(), "{name}");
        }
        let mut child = OwnedChild(pty.spawn(&shell("exit 0")).unwrap());
        assert_eq!(reap(&mut child), Exit::Code(0));
    }

    #[test]
    fn child_receives_exact_geometry_after_resize_and_both_streams_reach_the_master() {
        let one_column = Size { rows: 4, cols: 1 };
        let resized = Size { rows: 6, cols: 37 };
        let mut pty = Pty::prepare(one_column).unwrap();
        let mut child = OwnedChild(pty.spawn(&shell(
            "stty size; printf 'ready\n'; IFS= read -r line; stty size; printf 'stderr:%s\n' \"$line\" >&2",
        )).unwrap());

        let before = read_until(&mut pty, ready_line);
        assert!(String::from_utf8(before).unwrap().starts_with("4 1"));
        assert!(child.0.try_wait().unwrap().is_none());
        assert_eq!(
            pty.try_read(&mut [0; 16]).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        pty.resize(resized).unwrap();
        assert_eq!(pty.try_write(b"ok\n").unwrap(), 3);
        let after = String::from_utf8(read_to_eof(&mut pty)).unwrap();
        assert!(after.lines().any(|line| line == "6 37"), "{after:?}");
        assert!(after.lines().any(|line| line == "stderr:ok"), "{after:?}");
        assert_eq!(reap(&mut child), Exit::Code(0));
    }

    #[test]
    fn closing_the_master_before_reaping_preserves_exact_signal_status() {
        let mut pty = Pty::prepare(SIZE).unwrap();
        let mut child = OwnedChild(
            pty.spawn(&shell("trap '' HUP; printf 'ready\n'; exec /bin/sleep 60"))
                .unwrap(),
        );
        read_until(&mut pty, ready_line);
        assert!(child.0.try_wait().unwrap().is_none());
        pty.close();
        pty.close();
        assert!(pty.as_fd().is_none());
        assert!(pty.try_write(b"x").is_err());
        assert!(child.0.try_wait().unwrap().is_none());
        let pid = Pid::from_raw(i32::try_from(child.0.pid()).unwrap());
        kill(pid, Signal::SIGTERM).unwrap();
        assert_eq!(reap(&mut child), Exit::Signal(Signal::SIGTERM as i32));
        assert_eq!(
            child.0.try_wait().unwrap(),
            Some(Exit::Signal(Signal::SIGTERM as i32))
        );
    }

    fn ready_line(bytes: &[u8], _: bool) -> bool {
        bytes.ends_with(b"\n") && bytes.windows(5).any(|part| part == b"ready")
    }
}
