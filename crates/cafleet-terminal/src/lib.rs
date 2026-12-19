pub mod input;
pub mod screen;

#[cfg(all(feature = "pty", not(any(target_os = "linux", target_os = "macos"))))]
compile_error!("The pty feature supports Linux and macOS");

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Size {
    pub rows: u16,
    pub cols: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidSize(pub Size);

impl std::fmt::Display for InvalidSize {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "invalid terminal dimensions {}x{}",
            self.0.rows, self.0.cols
        )
    }
}

impl std::error::Error for InvalidSize {}
