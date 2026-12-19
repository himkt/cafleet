#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::fs::File;
use std::os::fd::AsFd;

use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
use nix::pty::{Winsize, openpty};
use nix::sys::termios::{self, ControlFlags, InputFlags, LocalFlags, OutputFlags, SetArg};

pub fn pty_files(rows: u16, cols: u16) -> (File, File) {
    let pair = openpty(
        Some(&Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        }),
        None,
    )
    .expect("open the fixture PTY");
    for fd in [&pair.master, &pair.slave] {
        fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).expect("set fixture descriptor flags");
    }
    (File::from(pair.master), File::from(pair.slave))
}

fn status(fd: &impl AsFd) -> OFlag {
    OFlag::from_bits_retain(fcntl(fd, FcntlArg::F_GETFL).expect("read fixture file status flags"))
}

pub fn set_nonblocking(fd: &impl AsFd) {
    fcntl(fd, FcntlArg::F_SETFL(status(fd) | OFlag::O_NONBLOCK))
        .expect("set fixture file status flags");
}

pub fn is_nonblocking(fd: &impl AsFd) -> bool {
    status(fd).contains(OFlag::O_NONBLOCK)
}

pub fn disable_echo_and_canonical_input(fd: &impl AsFd) {
    let mut attributes = termios::tcgetattr(fd).expect("read fixture terminal attributes");
    attributes
        .local_flags
        .remove(LocalFlags::ECHO | LocalFlags::ICANON);
    termios::tcsetattr(fd, SetArg::TCSANOW, &attributes).expect("set fixture terminal attributes");
}

pub fn set_raw_window_size(fd: &impl AsFd, rows: u16, cols: u16) {
    rustix::termios::tcsetwinsize(
        fd,
        rustix::termios::Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .expect("set the fixture terminal window size");
}

#[derive(Debug, Eq, PartialEq)]
pub struct TerminalState {
    status: OFlag,
    input: InputFlags,
    output: OutputFlags,
    control: ControlFlags,
    local: LocalFlags,
    control_chars: [nix::libc::cc_t; nix::libc::NCCS],
    input_speed: u64,
    output_speed: u64,
    #[cfg(target_os = "linux")]
    line_discipline: nix::libc::cc_t,
}

pub fn terminal_state(fd: &impl AsFd) -> TerminalState {
    let attributes = termios::tcgetattr(fd).expect("read fixture terminal attributes");
    #[cfg(target_os = "macos")]
    let local = attributes.local_flags - LocalFlags::PENDIN;
    #[cfg(target_os = "linux")]
    let local = attributes.local_flags;
    TerminalState {
        status: status(fd) & (OFlag::O_NONBLOCK | OFlag::O_APPEND | OFlag::O_ASYNC),
        input: attributes.input_flags,
        output: attributes.output_flags,
        control: attributes.control_flags,
        local,
        control_chars: attributes.control_chars,
        input_speed: termios::cfgetispeed(&attributes) as u64,
        output_speed: termios::cfgetospeed(&attributes) as u64,
        #[cfg(target_os = "linux")]
        line_discipline: attributes.line_discipline,
    }
}
