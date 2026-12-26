use crate::broker::runtime::RunnerDiagnosticEntry;
use crate::broker::runtime::RunnerDiagnosticSource;
use crate::broker::runtime::diagnostic_text;
use std::collections::VecDeque;
use std::io::Write;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc;

const RUNNER_DIAGNOSTIC_BUFFER: usize = 32;

fn echo_to_stderr(source: RunnerDiagnosticSource, terminal: bool) -> bool {
    match source {
        RunnerDiagnosticSource::PreviewSweep => !terminal,
        _ => true,
    }
}

#[derive(Default)]
struct Buffer {
    entries: VecDeque<RunnerDiagnosticEntry>,
    dropped: u64,
}

impl Buffer {
    fn merge(&mut self, entry: RunnerDiagnosticEntry) {
        match self
            .entries
            .iter_mut()
            .find(|held| held.source == entry.source && held.message == entry.message)
        {
            Some(held) => {
                held.count = held
                    .count
                    .checked_add(entry.count)
                    .expect("runner diagnostic count overflow");
                if entry.first_at < held.first_at {
                    held.first_at = entry.first_at;
                }
                if entry.last_at > held.last_at {
                    held.last_at = entry.last_at;
                }
            }
            None => self.entries.push_back(entry),
        }
    }

    fn evict_beyond_capacity(&mut self) {
        while self.entries.len() > RUNNER_DIAGNOSTIC_BUFFER {
            let evicted = self.entries.pop_front().expect("an over-full buffer");
            self.dropped = self
                .dropped
                .checked_add(u64::try_from(evicted.count).expect("positive diagnostic count"))
                .expect("dropped diagnostic count overflow");
        }
    }
}

/// The runner's shared, bounded diagnostic buffer, which the event worker flushes into
/// `member_runner_diagnostics` and shutdown drains into the cleanup transaction.
#[derive(Clone)]
pub(crate) struct RunnerDiagnostics {
    buffer: Arc<Mutex<Buffer>>,
    echo: Option<mpsc::SyncSender<String>>,
    terminal: bool,
}

impl Default for RunnerDiagnostics {
    fn default() -> Self {
        let (sender, receiver) = mpsc::sync_channel::<String>(RUNNER_DIAGNOSTIC_BUFFER);
        let terminal = cafleet_terminal::attached::is_terminal(&std::io::stderr());
        let worker = std::thread::Builder::new()
            .name("cafleet-stderr".into())
            .spawn(move || {
                let stderr = std::io::stderr();
                for message in receiver {
                    let _ = writeln!(stderr.lock(), "member runtime: {message}");
                }
            });
        Self {
            buffer: Arc::new(Mutex::new(Buffer::default())),
            echo: worker.ok().map(|_| sender),
            terminal,
        }
    }
}

impl RunnerDiagnostics {
    fn buffer(&self) -> std::sync::MutexGuard<'_, Buffer> {
        self.buffer.lock().expect("runner diagnostics buffer")
    }

    pub(crate) fn record(&self, source: RunnerDiagnosticSource, message: &str, at: &str) {
        let message = diagnostic_text(message);
        let mut buffer = self.buffer();
        buffer.merge(RunnerDiagnosticEntry {
            source,
            message: message.clone(),
            first_at: at.to_owned(),
            last_at: at.to_owned(),
            count: 1,
        });
        buffer.evict_beyond_capacity();
        drop(buffer);
        self.echo(source, message);
    }

    pub(crate) fn echo(&self, source: RunnerDiagnosticSource, sanitized_message: String) {
        if echo_to_stderr(source, self.terminal)
            && let Some(sender) = &self.echo
        {
            let _ = sender.try_send(sanitized_message);
        }
    }

    /// Takes every buffered entry, oldest first, and the dropped count, leaving the buffer empty.
    pub(crate) fn drain(&self) -> (Vec<RunnerDiagnosticEntry>, u64) {
        let mut buffer = self.buffer();
        let entries = buffer.entries.drain(..).collect();
        (entries, std::mem::take(&mut buffer.dropped))
    }

    /// Returns drained entries that a transient flush failure kept, ahead of newer records.
    pub(crate) fn restore(&self, entries: Vec<RunnerDiagnosticEntry>, dropped: u64) {
        let mut buffer = self.buffer();
        let newer = std::mem::take(&mut buffer.entries);
        for entry in entries.into_iter().chain(newer) {
            buffer.merge(entry);
        }
        buffer.dropped = buffer
            .dropped
            .checked_add(dropped)
            .expect("dropped diagnostic count overflow");
        buffer.evict_beyond_capacity();
    }

    /// Counts drained entries that a permanent flush failure lost as dropped.
    pub(crate) fn discard(&self, entries: &[RunnerDiagnosticEntry], dropped: u64) {
        let lost = entries.iter().fold(dropped, |total, entry| {
            total
                .checked_add(u64::try_from(entry.count).expect("positive diagnostic count"))
                .expect("dropped diagnostic count overflow")
        });
        let mut buffer = self.buffer();
        buffer.dropped = buffer
            .dropped
            .checked_add(lost)
            .expect("dropped diagnostic count overflow");
    }

    pub(crate) fn pending(&self) -> bool {
        let buffer = self.buffer();
        !buffer.entries.is_empty() || buffer.dropped > 0
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> (Vec<RunnerDiagnosticEntry>, u64) {
        let buffer = self.buffer();
        (buffer.entries.iter().cloned().collect(), buffer.dropped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::runtime::test_support::diagnostics::{at, entry};

    #[test]
    fn delivery_diagnostics_reach_redirected_stderr_and_stay_off_the_terminal() {
        let cases = [
            (RunnerDiagnosticSource::PreviewSweep, false),
            (RunnerDiagnosticSource::EventWriter, true),
        ];
        for (source, interactive) in cases {
            assert_eq!(echo_to_stderr(source, true), interactive, "{source:?}");
            assert!(echo_to_stderr(source, false), "{source:?}");
        }
    }

    #[test]
    fn drain_clears_the_buffer_and_restore_merges_repeats_before_eviction() {
        let diagnostics = RunnerDiagnostics::default();
        let source = RunnerDiagnosticSource::PreviewSweep;
        let sweep = |index: u32| format!("label: sweep {index:02}");
        for index in 0..=33 {
            diagnostics.record(source, &sweep(index), &at(index));
        }
        let (entries, dropped) = diagnostics.drain();
        assert_eq!(dropped, 2);
        let messages = entries.iter().map(|item| item.message.as_str());
        assert!(messages.eq((2..=33).map(sweep)));
        assert_eq!(diagnostics.drain(), (Vec::new(), 0));

        diagnostics.record(source, "new", &at(34));
        diagnostics.record(source, "label:\tsweep 02\n", &at(35));
        diagnostics.record(source, "label:\tsweep 03\n", &at(1));
        diagnostics.restore(entries, dropped);
        let (restored, dropped) = diagnostics.drain();
        assert_eq!(dropped, 4);
        assert_eq!(restored[0], entry(source, "label: sweep 03", 1, 3, 2));
    }

    #[test]
    #[ignore = "owned blocked stderr subprocess"]
    fn blocked_echo_child() {
        use std::io::Read;

        let diagnostics = RunnerDiagnostics::default();
        let source = RunnerDiagnosticSource::EventWriter;
        let prefix = format!("line one line two {}", "x".repeat(493));
        let message = format!(" line one\nline two\t{}é ", "x".repeat(493));
        for index in 0..64 {
            diagnostics.record(source, &message, &at(index % 60));
        }
        assert_eq!(
            diagnostics.drain(),
            (vec![entry(source, &prefix, 0, 59, 64)], 0)
        );
        std::fs::write(std::env::var_os("CAFLEET_TEST_ECHO_DONE").unwrap(), []).unwrap();
        std::io::stdin().read_exact(&mut [0]).unwrap();
        std::process::exit(0);
    }

    #[test]
    fn saturated_stderr_preserves_diagnostics_and_echoes_sanitized_bytes() {
        use crate::runtime::service::test_support::full_stderr;
        use crate::runtime::system::test_support::TestChild;
        use std::io::{BufRead, BufReader, Read, Write};
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("recorded");
        let (mut stderr, blocked_stderr, filled) = full_stderr();
        let mut child = TestChild::new(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    test_path!(blocked_echo_child),
                    "--ignored",
                    "--nocapture",
                ])
                .env("CAFLEET_TEST_ECHO_DONE", &marker)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(blocked_stderr)
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while !marker.exists() {
            assert!(child.try_wait().unwrap().is_none(), "recorder exited early");
            assert!(Instant::now() < deadline, "recorder waited for stderr");
            std::thread::sleep(Duration::from_millis(5));
        }
        stderr
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stderr.read_exact(&mut vec![0; filled]).unwrap();
        let mut reader = BufReader::new(stderr);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let expected = format!("member runtime: line one line two {}\n", "x".repeat(493));
        assert_eq!(line, expected);
        child.stdin.take().unwrap().write_all(b"q").unwrap();
        assert!(
            child
                .poll_until(Instant::now() + Duration::from_secs(2))
                .unwrap()
                .unwrap()
                .success()
        );
        let mut remaining = String::new();
        reader.read_to_string(&mut remaining).unwrap();
        assert!(remaining.lines().count() <= 32);
    }
}
