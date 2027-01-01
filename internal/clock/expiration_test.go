package clock

import (
	"context"
	"fmt"
	"math"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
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

type peerWire [3]uint64

type peerBudget struct {
	ordinary time.Duration
	capped   time.Duration
}

func TestRustClockParity(t *testing.T) {
	rust, configured := os.LookupEnv("CAFLEET_RUST_CLOCK_TEST")
	if !configured {
		t.Skip("mise //:go-parity supplies CAFLEET_RUST_CLOCK_TEST")
	}
	if !filepath.IsAbs(rust) {
		t.Fatal("CAFLEET_RUST_CLOCK_TEST must be an absolute executable path")
	}
	for _, direction := range []struct {
		name    string
		capture func(*testing.T) peerWire
		receive func(*testing.T, peerWire) peerBudget
	}{
		{"Rust to Go", func(t *testing.T) peerWire { return captureRustPeer(t, rust) }, receiveGoPeer},
		{"Go to Rust", captureGoPeer, func(t *testing.T, wire peerWire) peerBudget { return receiveRustPeer(t, rust, wire) }},
	} {
		t.Run(direction.name, func(t *testing.T) {
			const delay = 150 * time.Millisecond
			wire := direction.capture(t)
			first := direction.receive(t, wire)
			time.Sleep(delay)
			retry := direction.receive(t, wire)
			if first.ordinary <= 0 || first.ordinary > 4*time.Second || retry.ordinary <= 0 || first.ordinary-retry.ordinary < delay/2 {
				t.Fatalf("ordinary budget did not shrink across %s delay: first %v, retry %v", delay, first.ordinary, retry.ordinary)
			}
			if first.capped != 5*time.Second || retry.capped != 5*time.Second {
				t.Fatalf("capped budget = %v then %v; want 5s from each admission", first.capped, retry.capped)
			}
			t.Logf("ordinary budget decreased from %v to %v; cap %v; expired wire rejected", first.ordinary, retry.ordinary, first.capped)
		})
	}
}

func goSample(t *testing.T) Sample {
	t.Helper()
	sample, err := Now()
	if err != nil {
		t.Fatal(err)
	}
	return sample
}

func captureGoPeer(t *testing.T) peerWire {
	t.Helper()
	sample := goSample(t)
	var wire peerWire
	for i, duration := range []time.Duration{4 * time.Second, 30 * time.Second} {
		expires, err := Capture(sample.After.Add(duration), sample)
		if err != nil {
			t.Fatal(err)
		}
		wire[i] = expires
	}
	wire[2] = sample.MonotonicNS
	return wire
}

func receiveGoPeer(t *testing.T, wire peerWire) peerBudget {
	t.Helper()
	admitted := time.Now()
	sample := goSample(t)
	ordinary, err := Receive(wire[0], admitted, sample)
	if err != nil {
		t.Fatalf("ordinary Go receive: %v", err)
	}
	capped, err := Receive(wire[1], admitted, sample)
	if err != nil {
		t.Fatalf("capped Go receive: %v", err)
	}
	if got, err := Receive(wire[2], admitted, sample); err == nil {
		t.Fatalf("Go accepted elapsed wire deadline: %v", got)
	}
	return peerBudget{ordinary.Sub(admitted), capped.Sub(admitted)}
}

func runRustPeer(t *testing.T, rust, dir, mode string) {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, rust, "runtime::input::tests::go_clock_peer", "--ignored", "--exact")
	cmd.Dir = dir
	cmd.Env = append(cmd.Environ(), "CAFLEET_CLOCK_PEER_DIR="+dir, "CAFLEET_CLOCK_PEER_MODE="+mode)
	if output, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("Rust clock peer %s: %v\n%s", mode, err, output)
	}
}

func captureRustPeer(t *testing.T, rust string) peerWire {
	t.Helper()
	dir := t.TempDir()
	runRustPeer(t, rust, dir, "capture")
	var wire peerWire
	readPeerFile(t, filepath.Join(dir, "wire.txt"), "%d\n%d\n%d\n", &wire[0], &wire[1], &wire[2])
	return wire
}

func receiveRustPeer(t *testing.T, rust string, wire peerWire) peerBudget {
	t.Helper()
	dir := t.TempDir()
	data := fmt.Appendf(nil, "%d\n%d\n%d\n", wire[0], wire[1], wire[2])
	if err := os.WriteFile(filepath.Join(dir, "wire.txt"), data, 0600); err != nil {
		t.Fatal(err)
	}
	runRustPeer(t, rust, dir, "receive")
	var budget peerBudget
	var outcome string
	readPeerFile(t, filepath.Join(dir, "received.txt"), "%d\n%d\n%s\n", &budget.ordinary, &budget.capped, &outcome)
	if outcome != "expired" {
		t.Fatalf("Rust receive of elapsed wire deadline = %q; want expired", outcome)
	}
	return budget
}

func readPeerFile(t *testing.T, path, format string, values ...any) {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if _, err = fmt.Fscanf(strings.NewReader(string(data)), format, values...); err != nil {
		t.Fatalf("parse %s (%q): %v", path, data, err)
	}
}
