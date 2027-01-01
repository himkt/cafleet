package runner

import (
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/detector"
)

const (
	evidenceKey     = "prompt:evidence"
	evidenceLiteral = "verify this response"
)

func TestSubmissionEvidenceBareEditorRequiresFiftyMilliseconds(t *testing.T) {
	f := startEvidenceSubmission(t)
	pressEvidenceEnter(t, f)

	paintBareEvidenceComposer(f)
	assertEvidencePending(t, f, advanceEvidence(t, f), evidenceLiteral+"\r")
	f.now = f.now.Add(49 * time.Millisecond)
	assertEvidencePending(t, f, advanceEvidence(t, f), evidenceLiteral+"\r")
	f.now = f.now.Add(time.Millisecond)
	assertEvidenceResult(t, f, advanceEvidence(t, f), "accepted", "submitted", "", evidenceLiteral+"\r")
}

func TestSubmissionEvidenceTransientClearDoesNotConfirmRetainedDraft(t *testing.T) {
	f := startEvidenceSubmission(t)
	pressEvidenceEnter(t, f)
	entered := f.now

	paintBareEvidenceComposer(f)
	assertEvidencePending(t, f, advanceEvidence(t, f), evidenceLiteral+"\r")
	f.now = entered.Add(25 * time.Millisecond)
	f.paintComposer("operator draft")
	assertEvidencePending(t, f, advanceEvidence(t, f), evidenceLiteral+"\r")
	f.now = entered.Add(50 * time.Millisecond)
	paintBareEvidenceComposer(f)
	assertEvidencePending(t, f, advanceEvidence(t, f), evidenceLiteral+"\r")

	f.now = entered.Add(75 * time.Millisecond)
	f.paintComposer(evidenceLiteral)
	assertEvidencePending(t, f, advanceEvidence(t, f), evidenceLiteral+"\r")
	f.now = entered.Add(2 * time.Second)
	assertEvidenceResult(t, f, advanceEvidence(t, f), "uncertain", "submitted", "submit_unconfirmed", evidenceLiteral+"\r")
}

func TestSubmissionEvidenceTrailingNewlineIsLiteralMismatch(t *testing.T) {
	inspection := detector.ComposerInspection{Guard: "clear", Comparison: "trailing_newline", Fits: true}
	if got := stagedLiteralObstacle(inspection); got != "literal_mismatch" {
		t.Fatalf("unexpected stop cause for a trailing newline: %q", got)
	}
}

func TestSubmissionEvidenceManualEditBeforeEnterIsPartialLiteralMismatch(t *testing.T) {
	f := startEvidenceSubmission(t)
	f.paintComposer(evidenceLiteral)
	f.now = f.now.Add(time.Second)
	turn := f.turn(t)
	f.outer.queue("x")
	reply, err := f.coordinator.Advance(turn, f.deadline())
	if err != nil {
		t.Fatal(err)
	}
	assertEvidencePending(t, f, reply, evidenceLiteral)

	reply = advanceEvidence(t, f)
	if f.native.output.bytes != evidenceLiteral+"x" {
		t.Fatalf("child bytes = %q, want staged literal followed by manual x", f.native.output.bytes)
	}
	f.paintComposer(evidenceLiteral + "x")
	for range 30 {
		if reply != nil {
			break
		}
		f.now = f.now.Add(100 * time.Millisecond)
		reply = advanceEvidence(t, f)
	}
	assertEvidenceResult(t, f, reply, "uncertain", "partial", "literal_mismatch", evidenceLiteral+"x")
}

func TestSubmissionEvidenceNewPermissionRequiresDisjointVerifiedEditor(t *testing.T) {
	for _, test := range []struct {
		name   string
		editor bool
	}{
		{"disjoint empty editor", true},
		{"permission without editor", false},
	} {
		t.Run(test.name, func(t *testing.T) {
			f := startEvidenceSubmission(t)
			observer := newEvidenceObserver(t, f)
			f.paintComposer(evidenceLiteral)
			f.now = f.now.Add(time.Second)
			for range 8 {
				if f.native.output.bytes == evidenceLiteral+"\r" {
					break
				}
				f.now = f.now.Add(10 * time.Millisecond)
				if reply := observer.advance(t); reply != nil {
					t.Fatalf("literal echo returned a submission result: %+v", reply)
				}
			}
			assertEvidencePending(t, f, nil, evidenceLiteral+"\r")
			if test.editor {
				paintBareEvidenceComposer(f)
			} else {
				f.native.input.queue("\x1b[2J")
			}
			f.native.input.queue(evidencePermissionPaint)
			assertEvidencePending(t, f, observer.advance(t), evidenceLiteral+"\r")
			if got := observer.update; got.Eligibility != "hold:candidate" || got.NextDeadline == nil {
				t.Fatalf("expected a new permission candidate, got %+v", got)
			}

			f.now = *observer.update.NextDeadline
			reply := observer.advance(t)
			if episode, class, ok := observer.ordered.ActiveEpisode(); !ok || episode != 1 || class != "permission_request" {
				t.Fatalf("active episode = %d, %q, %t, want a new permission request", episode, class, ok)
			}
			if test.editor {
				assertEvidenceResult(t, f, reply, "accepted", "submitted", "", evidenceLiteral+"\r")
			} else {
				assertEvidencePending(t, f, reply, evidenceLiteral+"\r")
			}
		})
	}
}

const evidencePermissionPaint = "\x1b[2;1H  Would you like to run the following command?\r\n\r\n" +
	"  Environment: local\r\n\r\n  Reason: private fixture\r\n\r\n  $ printf fixture\r\n\r\n\r\n" +
	"\x1b[1m›\x1b[0m 1. Yes, proceed (y)\r\n  2. Yes, and don't ask again\r\n" +
	"  3. No, and tell Codex what to do differently (esc)\r\n\r\n" +
	"  Press enter to confirm or esc to cancel\x1b[11;1H"

func startEvidenceSubmission(t *testing.T) *coordinatorFixture {
	t.Helper()
	f := newCoordinatorFixture(t)
	f.paintComposer("")
	f.admitImmediate(t, f.request("submit_prompt", evidenceKey, evidenceLiteral))
	f.until(t, func() bool { return f.native.output.bytes != "" })
	assertEvidencePending(t, f, nil, evidenceLiteral)
	return f
}

func pressEvidenceEnter(t *testing.T, f *coordinatorFixture) {
	t.Helper()
	f.paintComposer(evidenceLiteral)
	f.now = f.now.Add(time.Second)
	f.until(t, func() bool { return f.native.output.bytes == evidenceLiteral+"\r" })
	assertEvidencePending(t, f, nil, evidenceLiteral+"\r")
}

func paintBareEvidenceComposer(f *coordinatorFixture) {
	f.paintComposer("")
	f.native.input.queue("\x1b[18;1H\x1b[2K\x1b[1m›\x1b[0m \x1b[18;3H")
}

func advanceEvidence(t *testing.T, f *coordinatorFixture) *control.InputReply {
	t.Helper()
	reply, err := f.coordinator.Advance(f.turn(t), f.deadline())
	if err != nil {
		t.Fatal(err)
	}
	return reply
}

func assertEvidencePending(t *testing.T, f *coordinatorFixture, reply *control.InputReply, childBytes string) {
	t.Helper()
	row := f.input(t, evidenceKey)
	if reply != nil || row.State != "in_progress" || f.native.output.bytes != childBytes {
		t.Fatalf("pending submission = %+v, receipt %+v, child bytes %q, want in_progress and %q", reply, row, f.native.output.bytes, childBytes)
	}
}

func assertEvidenceResult(t *testing.T, f *coordinatorFixture, reply *control.InputReply, state, stage string, cause broker.StopCause, childBytes string) {
	t.Helper()
	row := f.input(t, evidenceKey)
	if reply == nil || reply.Submission == nil {
		t.Fatalf("submission = %+v, receipt state %q, child bytes %q, want %s/%s", reply, row.State, f.native.output.bytes, state, stage)
	}
	result := reply.Submission
	if result.InputID == nil || *result.InputID != row.InputID || result.Status != state || result.Stage != stage {
		t.Errorf("submission = %+v, want receipt %d with %s/%s", *result, row.InputID, state, stage)
	}
	var gotCause broker.StopCause
	if row.StopCause != nil {
		gotCause = *row.StopCause
	}
	if string(row.State) != state || gotCause != cause || f.native.output.bytes != childBytes {
		t.Errorf("receipt state %q, cause %q, child bytes %q, want %q, %q, %q", row.State, gotCause, f.native.output.bytes, state, cause, childBytes)
	}
}

type submissionEvidenceObserver struct {
	fixture *coordinatorFixture
	ordered *ObservationController
	update  EpisodeUpdate
}

func newEvidenceObserver(t *testing.T, f *coordinatorFixture) *submissionEvidenceObserver {
	t.Helper()
	starting := f.run
	starting.Status = "starting"
	starting.ChildPID, starting.ChildStartIdentity, starting.StartedAt = nil, nil, nil
	ordered, err := NewObservationController(starting)
	if err != nil {
		t.Fatal(err)
	}
	running := f.run
	running.ChildPID, running.ChildStartIdentity, running.StartedAt = new(int64(402)), new("fixture-child"), new(observationWriteStart)
	if err := ordered.Started(running); err != nil {
		t.Fatal(err)
	}
	return &submissionEvidenceObserver{fixture: f, ordered: ordered}
}

func (o *submissionEvidenceObserver) Observe(snapshot TransportSnapshot) error {
	update, err := o.ordered.Poll(ObservationFrame{View: evidenceView(snapshot), OutputSeq: snapshot.OutputSequence},
		ObservationMoment{Monotonic: o.fixture.now, ObservedAt: observationWriteStart})
	if err != nil {
		return err
	}
	o.update = update
	return nil
}

func (o *submissionEvidenceObserver) InputHealth() control.ObservationHealth {
	return o.ordered.Health(ObservationWriterStatus{})
}

func (o *submissionEvidenceObserver) advance(t *testing.T) *control.InputReply {
	t.Helper()
	f := o.fixture
	if err := o.Observe(f.transport.Snapshot()); err != nil {
		t.Fatal(err)
	}
	drain, err := f.transport.QuiesceForInput(&f.outer, &f.native, &f.display, o, f.deadline())
	if err != nil || drain.Proof == nil {
		t.Fatalf("submission evidence drain = %+v, %v, want a verified proof", drain, err)
	}
	reply, err := f.coordinator.Advance(CoordinatorTurn{Proof: drain.Proof, Outer: &f.outer, Native: &f.native,
		Observation: CoordinatorObservation{View: evidenceView(f.transport.Snapshot()), Ordered: o.ordered}}, f.deadline())
	if err != nil {
		t.Fatal(err)
	}
	return reply
}

func evidenceView(snapshot TransportSnapshot) detector.View {
	view := snapshot.Screen
	return detector.View{Screen: view, PaintedCols: view.Cols, CursorKnown: true, AlternateScreenKnown: true}
}
