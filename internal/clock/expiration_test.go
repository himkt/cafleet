package clock

import (
	"math"
	"testing"
	"time"
)

func TestNowBracketsHostSampleWithLocalMonotonicTime(t *testing.T) {
	started := time.Now()
	sample, err := Now()
	finished := time.Now()
	if err != nil {
		t.Fatal(err)
	}
	if sample.Before == sample.Before.Round(0) || sample.After == sample.After.Round(0) {
		t.Fatalf("Now returned a bracket without local monotonic readings: %+v", sample)
	}
	if sample.Before.Before(started) || sample.After.Before(sample.Before) || sample.After.After(finished) || sample.MonotonicNS == 0 {
		t.Fatalf("Now returned an invalid sample: %+v, outside [%v, %v]", sample, started, finished)
	}
}

func TestCaptureUsesLaterBracketInstant(t *testing.T) {
	origin := time.Now()
	sample := Sample{Before: origin.Add(10 * time.Millisecond), After: origin.Add(30 * time.Millisecond), MonotonicNS: 1_000_000_000}
	got, err := Capture(origin.Add(100*time.Millisecond), sample)
	if err != nil || got != 1_070_000_000 {
		t.Fatalf("Capture = %d, %v; want 1070000000, nil", got, err)
	}
}

func TestCaptureRejectsInvalidSampleOrBudget(t *testing.T) {
	origin := time.Now()
	for _, tc := range []struct {
		name     string
		deadline time.Time
		sample   Sample
	}{
		{"reversed bracket", origin.Add(2), Sample{Before: origin.Add(1), After: origin, MonotonicNS: 100}},
		{"wall-only bracket", origin.Add(2), Sample{Before: origin.Round(0), After: origin, MonotonicNS: 100}},
		{"wall-only deadline", origin.Add(2).Round(0), Sample{Before: origin, After: origin, MonotonicNS: 100}},
		{"equal deadline", origin, Sample{Before: origin, After: origin, MonotonicNS: 100}},
		{"past deadline", origin.Add(-1), Sample{Before: origin, After: origin, MonotonicNS: 100}},
		{"wire overflow", origin.Add(6), Sample{Before: origin, After: origin, MonotonicNS: math.MaxUint64 - 5}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if got, err := Capture(tc.deadline, tc.sample); err == nil {
				t.Fatalf("Capture = %d, nil; want error", got)
			}
		})
	}
}

func TestReceiveProjectsFromEarlierBracketAndCapsAtAdmission(t *testing.T) {
	admitted := time.Now()
	sample := Sample{Before: admitted.Add(time.Second), After: admitted.Add(1100 * time.Millisecond), MonotonicNS: math.MaxUint64 - 10_000_000_000}
	for _, tc := range []struct {
		name      string
		remaining uint64
		deadline  time.Duration
	}{
		{"earlier bracket projection", 2_000_000_000, 3 * time.Second},
		{"admission cap", 10_000_000_000, 5 * time.Second},
	} {
		t.Run(tc.name, func(t *testing.T) {
			got, err := Receive(sample.MonotonicNS+tc.remaining, admitted, sample)
			want := admitted.Add(tc.deadline)
			if err != nil || !got.Equal(want) || got == got.Round(0) {
				t.Fatalf("Receive = %v, %v; want monotonic deadline %v", got, err, want)
			}
		})
	}
}

func TestReceiveRejectsInvalidSampleOrBudget(t *testing.T) {
	admitted := time.Now()
	for _, tc := range []struct {
		name     string
		expires  uint64
		admitted time.Time
		sample   Sample
	}{
		{"reversed bracket", 110, admitted, Sample{Before: admitted.Add(1), After: admitted, MonotonicNS: 100}},
		{"wall-only bracket", 110, admitted, Sample{Before: admitted, After: admitted.Round(0), MonotonicNS: 100}},
		{"wall-only admission", 110, admitted.Round(0), Sample{Before: admitted, After: admitted, MonotonicNS: 100}},
		{"wire zero", 0, admitted, Sample{Before: admitted, After: admitted, MonotonicNS: 100}},
		{"wire elapsed", 99, admitted, Sample{Before: admitted, After: admitted, MonotonicNS: 100}},
		{"wire equality", 100, admitted, Sample{Before: admitted, After: admitted, MonotonicNS: 100}},
		{"duration overflow before cap", 100 + uint64(math.MaxInt64) + 1, admitted, Sample{Before: admitted, After: admitted, MonotonicNS: 100}},
		{"budget consumed within bracket", 110, admitted, Sample{Before: admitted, After: admitted.Add(10), MonotonicNS: 100}},
		{"cap elapsed", 10_000_000_000, admitted, Sample{Before: admitted.Add(4 * time.Second), After: admitted.Add(5 * time.Second), MonotonicNS: 100}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if got, err := Receive(tc.expires, tc.admitted, tc.sample); err == nil {
				t.Fatalf("Receive = %v, nil; want error", got)
			}
		})
	}
}

func TestReceiveRetryPreservesOriginalExpiration(t *testing.T) {
	origin := time.Now()
	wire, err := Capture(origin.Add(2*time.Second), Sample{Before: origin, After: origin, MonotonicNS: 1_000_000_000})
	if err != nil {
		t.Fatal(err)
	}
	for _, delay := range []time.Duration{time.Second, 1500 * time.Millisecond, 2 * time.Second} {
		admitted := origin.Add(delay)
		sample := Sample{Before: admitted, After: admitted, MonotonicNS: 1_000_000_000 + uint64(delay)}
		got, err := Receive(wire, admitted, sample)
		if delay == 2*time.Second {
			if err == nil {
				t.Fatalf("Receive after %s = %v, nil; want expired", delay, got)
			}
			continue
		}
		if err != nil || !got.Equal(origin.Add(2*time.Second)) {
			t.Fatalf("Receive after %s = %v, %v; want original deadline", delay, got, err)
		}
	}
}
