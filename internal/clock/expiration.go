package clock

import (
	"errors"
	"fmt"
	"math"
	"time"

	"golang.org/x/sys/unix"
)

type Sample struct {
	Before      time.Time
	After       time.Time
	MonotonicNS uint64
}

func Now() (Sample, error) {
	var host unix.Timespec
	before := time.Now()
	err := unix.ClockGettime(unix.CLOCK_MONOTONIC, &host)
	after := time.Now()
	if err != nil {
		return Sample{}, fmt.Errorf("read CLOCK_MONOTONIC: %w", err)
	}

	const nanosecondsPerSecond = 1_000_000_000
	if host.Sec < 0 || host.Nsec < 0 || host.Nsec >= nanosecondsPerSecond {
		return Sample{}, fmt.Errorf("invalid CLOCK_MONOTONIC reading: %ds %dns", host.Sec, host.Nsec)
	}
	seconds, nanoseconds := uint64(host.Sec), uint64(host.Nsec)
	if seconds > (math.MaxUint64-nanoseconds)/nanosecondsPerSecond {
		return Sample{}, errors.New("CLOCK_MONOTONIC reading exceeds uint64 nanoseconds")
	}
	sample := Sample{Before: before, After: after, MonotonicNS: seconds*nanosecondsPerSecond + nanoseconds}
	if err := sample.validate(); err != nil {
		return Sample{}, err
	}
	return sample, nil
}

func Capture(deadline time.Time, sample Sample) (uint64, error) {
	if err := sample.validate(); err != nil {
		return 0, err
	}
	if !hasMonotonic(deadline) {
		return 0, errors.New("input deadline requires a local monotonic reading")
	}
	remaining := deadline.Sub(sample.After)
	if remaining <= 0 {
		return 0, errors.New("input deadline elapsed")
	}
	if !sample.After.Add(remaining).Equal(deadline) {
		return 0, errors.New("input deadline exceeds the local duration range")
	}
	remainingNS := uint64(remaining)
	if remainingNS > math.MaxUint64-sample.MonotonicNS {
		return 0, errors.New("input expiration overflows monotonic nanoseconds")
	}
	return sample.MonotonicNS + remainingNS, nil
}

func Receive(expires uint64, admitted time.Time, sample Sample) (time.Time, error) {
	if err := sample.validate(); err != nil {
		return time.Time{}, err
	}
	if !hasMonotonic(admitted) {
		return time.Time{}, errors.New("input admission requires a local monotonic reading")
	}
	if expires <= sample.MonotonicNS {
		return time.Time{}, errors.New("input deadline elapsed")
	}
	remainingNS := expires - sample.MonotonicNS
	if remainingNS > math.MaxInt64 {
		return time.Time{}, errors.New("input expiration exceeds the local duration range")
	}
	deadline := sample.Before.Add(time.Duration(remainingNS))
	admissionLimit := admitted.Add(5 * time.Second)
	if !hasMonotonic(deadline) || !hasMonotonic(admissionLimit) {
		return time.Time{}, errors.New("input deadline exceeds the local clock range")
	}
	if admissionLimit.Before(deadline) {
		deadline = admissionLimit
	}
	if !deadline.After(sample.After) {
		return time.Time{}, errors.New("input deadline elapsed")
	}
	return deadline, nil
}

func (sample Sample) validate() error {
	if !hasMonotonic(sample.Before) || !hasMonotonic(sample.After) {
		return errors.New("input clock bracket requires local monotonic readings")
	}
	if sample.Before.After(sample.After) {
		return errors.New("input clock bracket is reversed")
	}
	return nil
}

func hasMonotonic(instant time.Time) bool {
	return instant != instant.Round(0)
}
