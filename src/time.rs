use crate::error::CafleetError;
use jiff::SignedDuration;
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use nix::sys::signal::SigSet;
use nix::sys::signal::SigmaskHow;
use nix::sys::signal::Signal;
use nix::sys::signal::pthread_sigmask;
use std::time::Duration;
use std::time::Instant;

pub(crate) fn now_stamp() -> String {
    format_utc(Timestamp::now())
}

/// Emit the canonical storage form: fixed-width 6-digit microseconds and the
/// literal `+00:00` offset, so rows sort lexicographically.
pub(crate) fn format_utc(timestamp: Timestamp) -> String {
    assert!(
        (0..=9999).contains(&TimeZone::UTC.to_datetime(timestamp).year()),
        "canonical timestamps require a four-digit UTC year"
    );
    timestamp
        .strftime("%Y-%m-%dT%H:%M:%S%.6f+00:00")
        .to_string()
}

#[derive(Debug)]
pub(crate) struct TimestampParseError;

#[derive(Debug)]
pub(crate) struct ParsedTimestamp {
    pub(crate) offset_seconds: i32,
    pub(crate) utc_since_epoch: SignedDuration,
}

pub(crate) fn parse_rfc3339(value: &str) -> Result<ParsedTimestamp, TimestampParseError> {
    let (civil, suffix) = value
        .as_bytes()
        .split_at_checked(19)
        .ok_or(TimestampParseError)?;
    let separators = (civil[4], civil[7], civil[10], civil[13], civil[16]);
    if !matches!(separators, (b'-', b'-', b'T' | b't' | b' ', b':', b':')) {
        return Err(TimestampParseError);
    };
    let (nanoseconds, offset) = match suffix.strip_prefix(b".") {
        Some(fraction) => {
            let width = fraction
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            let kept = width.min(9);
            let nanoseconds = decimal(&fraction[..kept])? * 10_i32.pow((9 - kept) as u32);
            (nanoseconds, &fraction[width..])
        }
        None => (0, suffix),
    };
    let offset_seconds = rfc3339_offset(offset)?;
    let second = decimal(&civil[17..19])?;
    if second > 60 {
        return Err(TimestampParseError);
    }
    let local = DateTime::new(
        decimal(&civil[..4])? as i16,
        decimal(&civil[5..7])? as i8,
        decimal(&civil[8..10])? as i8,
        decimal(&civil[11..13])? as i8,
        decimal(&civil[14..16])? as i8,
        second.min(59) as i8,
        nanoseconds,
    )
    .map_err(|_| TimestampParseError)?;
    const EPOCH: DateTime = jiff::civil::date(1970, 1, 1).at(0, 0, 0, 0);
    let utc_since_epoch = local
        .duration_since(EPOCH)
        .checked_sub(SignedDuration::from_secs(i64::from(offset_seconds)))
        .expect("the four-digit civil range and a sub-day offset fit in a signed duration");
    Ok(ParsedTimestamp {
        offset_seconds,
        utc_since_epoch,
    })
}

fn decimal(digits: &[u8]) -> Result<i32, TimestampParseError> {
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return Err(TimestampParseError);
    }
    Ok(digits
        .iter()
        .fold(0, |value, digit| value * 10 + i32::from(digit - b'0')))
}

fn rfc3339_offset(offset: &[u8]) -> Result<i32, TimestampParseError> {
    let (sign, time) = match offset {
        [b'Z' | b'z'] => return Ok(0),
        [b'+', time @ ..] => (1, time),
        [b'-', time @ ..] => (-1, time),
        _ => (
            -1,
            offset
                .strip_prefix("−".as_bytes())
                .ok_or(TimestampParseError)?,
        ),
    };
    let [_, _, b':', _, _] = time else {
        return Err(TimestampParseError);
    };
    let hours = decimal(&time[..2])?;
    let minutes = decimal(&time[3..])?;
    if hours > 23 || minutes > 59 {
        return Err(TimestampParseError);
    }
    Ok(sign * (hours * 3600 + minutes * 60))
}

/// Blocks SIGINT, SIGTERM and SIGHUP for the calling thread until dropped;
/// a signal received meanwhile takes its default action when the previous mask is restored.
pub(crate) struct DeferTermination {
    previous: SigSet,
}

impl DeferTermination {
    pub(crate) fn begin() -> Result<Self, CafleetError> {
        let mut deferred = SigSet::empty();
        for signal in [Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP] {
            deferred.add(signal);
        }
        let mut previous = SigSet::empty();
        pthread_sigmask(SigmaskHow::SIG_BLOCK, Some(&deferred), Some(&mut previous)).map_err(
            |error| CafleetError::App(format!("cannot defer termination signals: {error}")),
        )?;
        Ok(Self { previous })
    }
}

impl Drop for DeferTermination {
    fn drop(&mut self) {
        pthread_sigmask(SigmaskHow::SIG_SETMASK, Some(&self.previous), None)
            .expect("restoring a mask previously returned by pthread_sigmask succeeds");
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Deadline(Instant);

impl Deadline {
    pub(crate) fn instant(self) -> Instant {
        self.0
    }
    pub(crate) fn inherited_or_new() -> Self {
        crate::db::inherited_deadline().unwrap_or_else(Deadline::new)
    }
    pub(crate) fn new() -> Self {
        Self::until(Instant::now() + Duration::from_secs(5))
    }

    pub(crate) fn until(instant: Instant) -> Self {
        Self(instant)
    }

    pub(crate) fn remaining(self) -> Result<Duration, CafleetError> {
        self.remaining_at(Instant::now())
    }

    pub(crate) fn remaining_at(self, now: Instant) -> Result<Duration, CafleetError> {
        self.0
            .checked_duration_since(now)
            .filter(|left| !left.is_zero())
            .ok_or(CafleetError::DeadlineExceeded)
    }

    /// The deadline `reserve` earlier; already expired when less than `reserve` remains.
    pub(crate) fn reserving(self, reserve: Duration) -> Self {
        Self(
            self.0
                .checked_sub(reserve)
                .expect("a monotonic deadline lies far past the clock origin"),
        )
    }
}

/// The unit of the runner's two-, three- and four-unit shutdown boundaries.
pub(crate) const SHUTDOWN_UNIT: Duration = Duration::from_secs(1);

/// A `CLOCK_MONOTONIC` reading in nanoseconds, bracketed by two readings of [`Clock::now`].
pub(crate) struct MonotonicSample {
    pub(crate) before: Instant,
    pub(crate) monotonic_ns: u64,
    pub(crate) after: Instant,
}

impl MonotonicSample {
    pub(crate) fn validate(&self) -> Result<(), CafleetError> {
        if self.before <= self.after {
            Ok(())
        } else {
            Err(CafleetError::App("input clock bracket is reversed".into()))
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClockKind {
    Real,
    Deterministic,
}

pub(crate) trait Clock: Send + Sync {
    fn now(&self) -> Instant;
    fn wall_now(&self) -> Timestamp;
    /// The canonical storage form of [`Clock::wall_now`] (see [`format_utc`]).
    fn wall_stamp(&self) -> String {
        format_utc(self.wall_now())
    }
    fn monotonic_sample(&self) -> Result<MonotonicSample, CafleetError>;
    fn sleep(&self, duration: Duration);
    fn shutdown_unit(&self) -> Duration;
    #[cfg(test)]
    fn kind(&self) -> ClockKind;
}

pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wall_now(&self) -> Timestamp {
        Timestamp::now()
    }

    fn monotonic_sample(&self) -> Result<MonotonicSample, CafleetError> {
        let before = Instant::now();
        let time = rustix::time::clock_gettime_dynamic(rustix::time::DynamicClockId::Known(
            rustix::time::ClockId::Monotonic,
        ))
        .map_err(|cause| CafleetError::App(format!("member runtime: {cause}")))?;
        let after = Instant::now();
        let invalid = |message: &str| CafleetError::App(message.into());
        let seconds = u64::try_from(time.tv_sec)
            .map_err(|_| invalid("monotonic clock seconds must be nonnegative"))?;
        let nanoseconds = u64::try_from(time.tv_nsec)
            .map_err(|_| invalid("monotonic clock nanoseconds must be nonnegative"))?;
        if nanoseconds >= 1_000_000_000 {
            return Err(invalid("monotonic clock nanoseconds exceed their range"));
        }
        let monotonic_ns = seconds
            .checked_mul(1_000_000_000)
            .and_then(|value| value.checked_add(nanoseconds))
            .ok_or_else(|| invalid("monotonic clock nanoseconds overflow"))?;
        Ok(MonotonicSample {
            before,
            monotonic_ns,
            after,
        })
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn shutdown_unit(&self) -> Duration {
        SHUTDOWN_UNIT
    }

    #[cfg(test)]
    fn kind(&self) -> ClockKind {
        ClockKind::Real
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::error::CafleetError;
    use crate::time::Clock;
    use crate::time::ClockKind;
    use crate::time::MonotonicSample;
    use crate::time::SHUTDOWN_UNIT;
    use jiff::Timestamp;
    use std::sync::Mutex;
    use std::time::Duration;
    use std::time::Instant;

    /// A virtual clock: time moves only through `advance`, `set_elapsed` and `sleep`, and each
    /// sleep is recorded. Wall time and `CLOCK_MONOTONIC` follow elapsed time from their
    /// origins. `advance_wall` shifts the wall origin independently.
    pub(crate) struct TestClock {
        origin: Instant,
        state: Mutex<TestClockState>,
    }

    struct TestClockState {
        elapsed: Duration,
        shutdown_unit: Duration,
        wall_origin: Timestamp,
    }

    /// The `CLOCK_MONOTONIC` reading at the clock's origin.
    const MONOTONIC_ORIGIN: Duration = Duration::from_secs(1_000_000);

    impl TestClock {
        pub(crate) fn starting_at(origin: Instant) -> Self {
            Self {
                origin,
                state: Mutex::new(TestClockState {
                    elapsed: Duration::ZERO,
                    shutdown_unit: SHUTDOWN_UNIT,
                    wall_origin: "2026-01-01T00:00:00Z".parse().expect("fixed wall origin"),
                }),
            }
        }

        pub(crate) fn with_shutdown_unit(self, unit: Duration) -> Self {
            self.state().shutdown_unit = unit;
            self
        }

        /// The wall time this clock reads at its origin.
        pub(crate) fn with_wall_origin(self, origin: Timestamp) -> Self {
            self.state().wall_origin = origin;
            self
        }

        fn state(&self) -> std::sync::MutexGuard<'_, TestClockState> {
            self.state.lock().expect("test clock state")
        }

        pub(crate) fn advance(&self, duration: Duration) {
            let mut state = self.state();
            state.elapsed += duration;
        }

        pub(crate) fn advance_wall(&self, duration: Duration) {
            let mut state = self.state();
            state.wall_origin = state
                .wall_origin
                .checked_add(duration)
                .expect("test wall origin fits");
        }

        pub(crate) fn elapsed(&self) -> Duration {
            self.state().elapsed
        }

        pub(crate) fn set_elapsed(&self, elapsed: Duration) {
            self.state().elapsed = elapsed;
        }
    }

    impl Clock for TestClock {
        fn now(&self) -> Instant {
            self.origin + self.elapsed()
        }

        fn wall_now(&self) -> Timestamp {
            let state = self.state();
            state
                .wall_origin
                .checked_add(state.elapsed)
                .expect("test wall time fits")
        }

        fn monotonic_sample(&self) -> Result<MonotonicSample, CafleetError> {
            let elapsed = self.elapsed();
            let now = self.origin + elapsed;
            Ok(MonotonicSample {
                before: now,
                monotonic_ns: u64::try_from((MONOTONIC_ORIGIN + elapsed).as_nanos())
                    .expect("test monotonic reading fits"),
                after: now,
            })
        }

        fn sleep(&self, duration: Duration) {
            assert!(!duration.is_zero(), "idle checks advance the clock");
            let mut state = self.state();
            state.elapsed += duration;
        }

        fn shutdown_unit(&self) -> Duration {
            self.state().shutdown_unit
        }

        fn kind(&self) -> ClockKind {
            ClockKind::Deterministic
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Signal::{SIGHUP, SIGINT, SIGTERM, SIGUSR1};
    use super::{DeferTermination, SigSet, SignedDuration, format_utc, parse_rfc3339};

    #[test]
    fn canonical_timestamps_truncate_to_microseconds_across_the_epoch() {
        let before = "1969-12-31T23:59:59.999999999Z".parse().unwrap();
        assert_eq!(format_utc(before), "1969-12-31T23:59:59.999999+00:00");
        let epoch = format_utc(jiff::Timestamp::UNIX_EPOCH);
        assert_eq!(epoch, "1970-01-01T00:00:00.000000+00:00");
    }

    #[test]
    fn rfc3339_normalizes_leap_seconds_offsets_and_fractional_widths() {
        let cases = [
            ("0000-01-01T00:00:00+23:59", 86_340, -62_167_305_540, 0),
            ("9999-12-31T23:59:59-23:59", -86_340, 253_402_387_139, 0),
            ("1969-12-31 18:30:00.1−05:30", -19_800, 0, 100_000_000),
            ("1970-01-01t00:00:00.123456789987z", 0, 0, 123_456_789),
            ("1970-01-01T05:29:60.125+05:30", 19_800, 0, -875_000_000),
        ];
        for (input, offset, seconds, nanos) in cases {
            let parsed = parse_rfc3339(input).unwrap();
            assert_eq!(parsed.offset_seconds, offset, "{input}");
            let expected = SignedDuration::new(seconds, nanos);
            assert_eq!(parsed.utc_since_epoch, expected, "{input}");
        }
    }

    #[test]
    fn rfc3339_requires_valid_fields_and_consumes_the_entire_input() {
        let cases = [
            "2025-02-29T00:00:00Z",
            "2026-01-01T00:00:61Z",
            "2026-01-01T00:00:00",
            "2026-01-01T00:00:00.Z",
            "2026-01-01T00:00:00.123456789xZ",
            "2026-01-01T00:00:00+24:00",
            "2026-01-01T00:00:00-23:60",
            "2026-01-01T00:00:00Z[UTC]",
        ];
        for input in cases {
            assert!(parse_rfc3339(input).is_err(), "{input}");
        }
    }

    #[test]
    fn unwinding_restores_the_callers_signal_mask() {
        std::thread::spawn(|| {
            let mut previous = SigSet::empty();
            previous.add(SIGUSR1);
            previous.add(SIGTERM);
            previous.thread_set_mask().unwrap();
            let panic = std::panic::catch_unwind(|| {
                let _span = DeferTermination::begin().unwrap();
                let mask = SigSet::thread_get_mask().unwrap();
                for signal in [SIGINT, SIGTERM, SIGHUP, SIGUSR1] {
                    assert!(mask.contains(signal), "{signal:?}");
                }
                std::panic::panic_any("protected work");
            })
            .unwrap_err();
            assert_eq!(panic.downcast_ref::<&str>(), Some(&"protected work"));
            assert_eq!(SigSet::thread_get_mask().unwrap(), previous);
        })
        .join()
        .unwrap();
    }
}
