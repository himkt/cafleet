//! Terminal screen observation and input classification.
//!
//! Use the portable `screen` and `input` modules with default features. Enable
//! `pty` on Linux or macOS for attached terminal and child-process I/O.

pub mod input;
pub mod screen;

#[cfg(all(feature = "pty", any(target_os = "linux", target_os = "macos")))]
pub mod attached;
#[cfg(all(feature = "pty", any(target_os = "linux", target_os = "macos")))]
pub mod pty;
#[cfg(all(feature = "pty", any(target_os = "linux", target_os = "macos")))]
pub mod session;
#[cfg(all(feature = "pty", any(target_os = "linux", target_os = "macos")))]
pub use pty::Command;
#[cfg(all(feature = "pty", any(target_os = "linux", target_os = "macos")))]
pub use session::{Session, WaitFrom};

#[cfg(all(feature = "pty", not(any(target_os = "linux", target_os = "macos"))))]
compile_error!("The pty feature supports Linux and macOS");

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Size {
    pub rows: u16,
    pub cols: u16,
}

impl Size {
    fn validate(self) -> Result<(), InvalidSize> {
        if self.rows == 0 || self.cols == 0 {
            return Err(InvalidSize(self));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidSize(pub Size);

impl std::fmt::Display for InvalidSize {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "terminal dimensions must be positive (got {}x{})",
            self.0.rows, self.0.cols
        )
    }
}

impl std::error::Error for InvalidSize {}
