use crate::broker::runtime::RunnerDiagnosticEntry;
use crate::broker::runtime::RunnerDiagnosticSource;
use crate::broker::runtime::diagnostic_text;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;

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
#[derive(Clone, Default)]
pub(crate) struct RunnerDiagnostics(Arc<Mutex<Buffer>>);

impl RunnerDiagnostics {
    fn buffer(&self) -> std::sync::MutexGuard<'_, Buffer> {
        self.0.lock().expect("runner diagnostics buffer")
    }

    pub(crate) fn record(&self, source: RunnerDiagnosticSource, message: &str, at: &str) {
        if echo_to_stderr(
            source,
            cafleet_terminal::attached::is_terminal(&std::io::stderr()),
        ) {
            eprintln!("member runtime: {message}");
        }
        let mut buffer = self.buffer();
        buffer.merge(RunnerDiagnosticEntry {
            source,
            message: diagnostic_text(message),
            first_at: at.to_owned(),
            last_at: at.to_owned(),
            count: 1,
        });
        buffer.evict_beyond_capacity();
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
}
