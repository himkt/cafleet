package runner

import (
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
)

func TestCodexSubmitSettlingAndConfirmationDeadlines(t *testing.T) {
	const key, literal = "prompt:cutoff", "cutoff witness"
	for _, lane := range []struct {
		name     string
		deferred bool
	}{{"immediate", false}, {"deferred", true}} {
		t.Run(lane.name, func(t *testing.T) {
			for _, test := range []struct {
				name         string
				literalDelay time.Duration
				comparisonAt time.Duration
				wantEnter    bool
				wantStop     broker.StopCause
			}{
				{name: "exact echo before settle", comparisonAt: 999 * time.Millisecond},
				{name: "exact echo before comparison cutoff", comparisonAt: 1999 * time.Millisecond, wantEnter: true},
				{name: "exact echo at comparison cutoff", comparisonAt: 2 * time.Second, wantStop: "composer_unreadable"},
				{name: "less than full verification and write budget", literalDelay: 1800 * time.Millisecond,
					comparisonAt: 2751 * time.Millisecond, wantStop: "deadline_expired"},
			} {
				t.Run(test.name, func(t *testing.T) {
					f := newCoordinatorFixture(t)
					start := f.now
					expiry := start.Add(5 * time.Second)
					f.paintComposer("")
					if lane.deferred {
						f.occupied = true
						f.queue(t, key, literal)
						f.occupied = false
					} else {
						f.admitImmediate(t, f.request("submit_prompt", key, literal))
					}
					step := func() *control.InputReply {
						t.Helper()
						turn := f.turn(t)
						if lane.deferred {
							blocked, err := f.coordinator.DeferredPreflight(expiry)
							if err != nil {
								t.Fatal(err)
							}
							if blocked {
								return nil
							}
						}
						reply, err := f.coordinator.Advance(turn, expiry)
						if err != nil {
							t.Fatal(err)
						}
						return reply
					}

					if test.literalDelay != 0 {
						f.native.output.blocked = true
						if reply := step(); reply != nil || f.native.output.bytes != "" || f.input(t, key).State != "in_progress" {
							t.Fatalf("blocked literal write returned %+v and child bytes %q", reply, f.native.output.bytes)
						}
						f.now = start.Add(test.literalDelay)
						f.native.output.blocked = false
					}
					if reply := step(); reply != nil || f.native.output.bytes != literal {
						t.Fatalf("literal write returned %+v and child bytes %q, want %q", reply, f.native.output.bytes, literal)
					}

					f.now = start.Add(test.comparisonAt)
					f.paintComposer(literal)
					reply := step()
					row := f.input(t, key)
					wantBytes := literal
					if test.wantEnter {
						wantBytes += "\r"
					}
					if f.native.output.bytes != wantBytes {
						t.Errorf("child bytes = %q, want %q", f.native.output.bytes, wantBytes)
					}
					if test.wantStop == "" {
						if reply != nil || row.State != "in_progress" {
							t.Errorf("submission settled before confirmation: reply %+v, state %s", reply, row.State)
						}
						return
					}
					if row.State != "uncertain" || row.StopCause == nil || *row.StopCause != test.wantStop {
						t.Errorf("receipt = %s, cause %s, want uncertain/%s", row.State, cutoffWitnessCause(row), test.wantStop)
					}
					if !lane.deferred && (reply == nil || reply.Submission == nil || reply.Submission.Status != "uncertain" ||
						reply.Submission.Stage != "partial") {
						t.Errorf("immediate reply = %+v, want uncertain/partial", reply)
					}
				})
			}
		})
	}
}

func cutoffWitnessCause(row broker.InputOperation) broker.StopCause {
	if row.StopCause == nil {
		return ""
	}
	return *row.StopCause
}
