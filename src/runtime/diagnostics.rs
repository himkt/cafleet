use crate::broker::runtime::RunnerDiagnosticEntry;
use crate::broker::runtime::RunnerDiagnosticSource;
use crate::broker::runtime::diagnostic_text;
use std::collections::VecDeque;
use std::io::IsTerminal;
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
        if echo_to_stderr(source, std::io::stderr().is_terminal()) {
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
    use crate::broker::runtime::RunnerDiagnosticSource;
    use crate::broker::runtime::test_support::diagnostics::at;
    use crate::broker::runtime::test_support::diagnostics::entry;
    use crate::runtime::diagnostics::*;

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
    fn record_merges_a_repeat_of_the_same_source_and_sanitized_message() {
        let diagnostics = RunnerDiagnostics::default();
        diagnostics.record(RunnerDiagnosticSource::EventWriter, "label: busy\n", &at(1));
        diagnostics.record(RunnerDiagnosticSource::EventWriter, "label:\tbusy", &at(2));
        diagnostics.record(RunnerDiagnosticSource::EventWriter, "label: busy", &at(3));
        diagnostics.record(RunnerDiagnosticSource::Observation, "label: busy", &at(4));
        assert_eq!(
            diagnostics.snapshot(),
            (
                vec![
                    entry(RunnerDiagnosticSource::EventWriter, "label: busy", 1, 3, 3),
                    entry(RunnerDiagnosticSource::Observation, "label: busy", 4, 4, 1),
                ],
                0
            )
        );
    }

    #[test]
    fn record_beyond_32_entries_evicts_the_oldest_and_counts_it_dropped() {
        let diagnostics = RunnerDiagnostics::default();
        diagnostics.record(RunnerDiagnosticSource::EventWriter, "label: oldest", &at(0));
        diagnostics.record(RunnerDiagnosticSource::EventWriter, "label: oldest", &at(1));
        for index in 1..=31 {
            diagnostics.record(
                RunnerDiagnosticSource::Observation,
                &format!("label: entry {index:02}"),
                &at(index + 1),
            );
        }
        let (full, dropped) = diagnostics.snapshot();
        assert_eq!(full.len(), 32);
        assert_eq!(dropped, 0);
        diagnostics.record(RunnerDiagnosticSource::Shutdown, "label: newest", &at(40));
        let (entries, dropped) = diagnostics.snapshot();
        assert_eq!(entries.len(), 32);
        assert_eq!(dropped, 2, "the evicted entry's count is dropped");
        assert_eq!(
            entries.first().unwrap(),
            &entry(
                RunnerDiagnosticSource::Observation,
                "label: entry 01",
                2,
                2,
                1
            )
        );
        assert_eq!(
            entries.last().unwrap(),
            &entry(RunnerDiagnosticSource::Shutdown, "label: newest", 40, 40, 1)
        );
        assert!(!entries.iter().any(|entry| entry.message == "label: oldest"));
    }

    #[test]
    fn drain_returns_entries_oldest_first_and_clears_the_buffer() {
        let diagnostics = RunnerDiagnostics::default();
        for index in 0..=33 {
            diagnostics.record(
                RunnerDiagnosticSource::PreviewSweep,
                &format!("label: sweep {index:02}"),
                &at(index),
            );
        }
        let (entries, dropped) = diagnostics.drain();
        assert_eq!(dropped, 2);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.message.as_str())
                .collect::<Vec<_>>(),
            (2..=33)
                .map(|index| format!("label: sweep {index:02}"))
                .collect::<Vec<_>>()
        );
        assert_eq!(diagnostics.snapshot(), (Vec::new(), 0));
        assert_eq!(diagnostics.drain(), (Vec::new(), 0));
    }

    #[test]
    fn restore_returns_drained_entries_ahead_of_newer_records_and_merges_a_repeat() {
        let diagnostics = RunnerDiagnostics::default();
        diagnostics.record(RunnerDiagnosticSource::EventWriter, "label: busy", &at(1));
        diagnostics.record(
            RunnerDiagnosticSource::DeferredInput,
            "label: deferred",
            &at(2),
        );
        let (drained, _) = diagnostics.drain();
        diagnostics.record(RunnerDiagnosticSource::EventWriter, "label: busy", &at(5));
        diagnostics.record(
            RunnerDiagnosticSource::QueueHousekeeping,
            "label: queue",
            &at(6),
        );
        diagnostics.restore(drained, 4);
        assert_eq!(
            diagnostics.snapshot(),
            (
                vec![
                    entry(RunnerDiagnosticSource::EventWriter, "label: busy", 1, 5, 2),
                    entry(
                        RunnerDiagnosticSource::DeferredInput,
                        "label: deferred",
                        2,
                        2,
                        1
                    ),
                    entry(
                        RunnerDiagnosticSource::QueueHousekeeping,
                        "label: queue",
                        6,
                        6,
                        1
                    ),
                ],
                4
            )
        );
    }

    #[test]
    fn restore_merges_repeats_before_evicting_the_oldest_from_a_full_buffer() {
        let diagnostics = RunnerDiagnostics::default();
        let source = RunnerDiagnosticSource::Observation;
        let mut drained = vec![
            entry(source, "oldest", 1, 2, 2),
            entry(source, "retained", 10, 20, 2),
        ];
        let others = (21..=50).map(|i| entry(source, &format!("entry {i}"), i, i, 1));
        drained.extend(others.clone());
        diagnostics.record(source, "new", &at(51));
        diagnostics.record(source, "oldest", &at(52));
        diagnostics.record(source, "retained", &at(5));
        diagnostics.restore(drained, 4);

        let mut expected = vec![entry(source, "retained", 5, 20, 3)];
        expected.extend(others);
        expected.push(entry(source, "new", 51, 51, 1));
        assert_eq!(diagnostics.drain(), (expected, 7));
    }

    #[test]
    fn restore_reuses_both_timestamp_allocations_for_an_interior_repeat() {
        let diagnostics = RunnerDiagnostics::default();
        let source = RunnerDiagnosticSource::Observation;
        let original = entry(source, "repeat", 1, 3, 2);
        let first = original.first_at.as_ptr();
        let last = original.last_at.as_ptr();
        diagnostics.record(source, "repeat", &at(2));
        diagnostics.restore(vec![original], 0);
        let (entries, dropped) = diagnostics.drain();
        assert_eq!(dropped, 0);
        assert_eq!(entries, [entry(source, "repeat", 1, 3, 3)]);
        let copies = usize::from(entries[0].first_at.as_ptr() != first)
            + usize::from(entries[0].last_at.as_ptr() != last);
        assert_eq!(copies, 0, "copies of retained timestamps");
    }

    #[test]
    #[should_panic(expected = "runner diagnostic count overflow")]
    fn restore_checks_the_merged_occurrence_count() {
        let diagnostics = RunnerDiagnostics::default();
        let source = RunnerDiagnosticSource::Observation;
        diagnostics.record(source, "repeat", &at(3));
        diagnostics.restore(vec![entry(source, "repeat", 1, 2, i64::MAX)], 0);
    }

    #[test]
    #[should_panic(expected = "dropped diagnostic count overflow")]
    fn restore_checks_the_combined_dropped_count() {
        let diagnostics = RunnerDiagnostics::default();
        diagnostics.restore(Vec::new(), u64::MAX);
        diagnostics.restore(Vec::new(), 1);
    }

    #[test]
    fn clones_share_one_buffer() {
        let diagnostics = RunnerDiagnostics::default();
        let writer_side = diagnostics.clone();
        writer_side.record(RunnerDiagnosticSource::EventWriter, "label: shared", &at(1));
        assert_eq!(
            diagnostics.drain(),
            (
                vec![entry(
                    RunnerDiagnosticSource::EventWriter,
                    "label: shared",
                    1,
                    1,
                    1
                )],
                0
            )
        );
        assert_eq!(writer_side.snapshot(), (Vec::new(), 0));
    }
}
