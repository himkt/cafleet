package runner

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/detector"
	"github.com/himkt/cafleet/internal/screen"
)

func TestObservationFailureUsesSharedDiagnosticCodes(t *testing.T) {
	for _, test := range []struct {
		failure ObservationFailure
		code    string
	}{
		{ObservationParserFailure, "parser_unavailable"},
		{ObservationDetectorFailure, "detector_unavailable"},
		{ObservationSinkFailure, "sink_unavailable"},
	} {
		if string(test.failure) != test.code {
			t.Errorf("observation failure = %q; want %q", test.failure, test.code)
		}
	}
}

func TestEpisodeTrackerRestartsInterruptedStabilityWindows(t *testing.T) {
	tracker := observationTestTracker(t, observationTestRun("claude", "2.1.337"))
	request := observationTestPermission("open disposable file", "Yes", "No")
	other := observationTestPermission("open another file", "Yes", "No")
	unknown := detector.Observation{Kind: "unknown", RuleID: "unknown", MatchEvidence: "none"}
	idle := detector.Observation{Kind: "composer_empty", RuleID: "claude-idle-composer", MatchEvidence: "complete", VerifiedNoninteraction: true}

	assertObservationWait(t, observeEpisode(t, tracker, request, 1, 0), "visible", "hold:candidate", 100)
	tracker.ResetObservation()
	assertObservationWait(t, observeEpisode(t, tracker, request, 1, 100), "visible", "hold:candidate", 200)
	assertObservationWait(t, observeEpisode(t, tracker, other, 2, 150), "visible", "hold:candidate", 250)
	assertObservationWait(t, observeEpisode(t, tracker, request, 3, 200), "visible", "hold:candidate", 300)
	assertObservationWait(t, observeEpisode(t, tracker, request, 3, 299), "visible", "hold:candidate", 300)
	opened := observeEpisode(t, tracker, request, 3, 300)
	assertObservationState(t, opened, "visible", "hold:interaction", nil)
	assertObservationDrafts(t, opened, observationDraftWant{"interaction_opened", "permission_request", "", 1, 300})

	assertObservationWait(t, observeEpisode(t, tracker, idle, 4, 400), "obscured", "hold:interaction", 650)
	interrupted := observeEpisode(t, tracker, unknown, 5, 500)
	assertObservationState(t, interrupted, "obscured", "hold:interaction", nil)
	assertObservationDrafts(t, interrupted)
	assertObservationWait(t, observeEpisode(t, tracker, idle, 6, 650), "obscured", "hold:interaction", 900)
	tracker.ResetObservation()
	assertObservationWait(t, observeEpisode(t, tracker, idle, 6, 900), "obscured", "hold:interaction", 1150)
	assertObservationWait(t, observeEpisode(t, tracker, idle, 6, 1149), "obscured", "hold:interaction", 1150)
	closed := observeEpisode(t, tracker, idle, 6, 1150)
	assertObservationState(t, closed, "not_visible", "composer_empty", nil)
	assertObservationDrafts(t, closed, observationDraftWant{"interaction_closed", "permission_request", "not_visible", 1, 1150})
	if _, _, active := tracker.ActiveEpisode(); active {
		t.Fatal("a verified idle boundary left the finished episode active")
	}
	observeEpisode(t, tracker, request, 7, 1200)
	assertObservationDrafts(t, observeEpisode(t, tracker, request, 7, 1300), observationDraftWant{"interaction_opened", "permission_request", "", 2, 1300})
}

func TestEpisodeTrackerSupersedesStableSemanticChangesWithPrivateEvidence(t *testing.T) {
	for _, test := range []struct {
		name  string
		next  detector.Observation
		class broker.InteractionClass
	}{
		{"operation", observationTestPermission("private replacement operation", "Yes", "No"), "permission_request"},
		{"choices", observationTestPermission("private original operation", "Yes", "No", "private alternate choice"), "permission_request"},
		{"classification", detector.Observation{Kind: "question", RuleID: "claude-ask-user-question", MatchEvidence: "complete"}, "question"},
	} {
		t.Run(test.name, func(t *testing.T) {
			run := observationTestRun("claude", "2.1.337")
			tracker := observationTestTracker(t, run)
			original := observationTestPermission("private original operation", "Yes", "No")
			observeEpisode(t, tracker, original, 1, 0)
			opening := observeEpisode(t, tracker, original, 2, 100)
			assertObservationDrafts(t, opening, observationDraftWant{"interaction_opened", "permission_request", "", 1, 100})
			assertObservationEvidence(t, opening.Transitions[0], run, original.RuleID, 2)

			assertObservationWait(t, observeEpisode(t, tracker, test.next, 3, 150), "visible", "hold:candidate", 250)
			assertObservationDrafts(t, observeEpisode(t, tracker, original, 4, 200))
			assertObservationWait(t, observeEpisode(t, tracker, test.next, 5, 250), "visible", "hold:candidate", 350)
			assertObservationWait(t, observeEpisode(t, tracker, test.next, 5, 349), "visible", "hold:candidate", 350)
			update := observeEpisode(t, tracker, test.next, 6, 350)
			assertObservationDrafts(t, update,
				observationDraftWant{"interaction_closed", "permission_request", "superseded", 1, 350},
				observationDraftWant{"interaction_opened", test.class, "", 2, 350})
			assertObservationEvidence(t, update.Transitions[0], run, original.RuleID, 2)
			assertObservationEvidence(t, update.Transitions[1], run, test.next.RuleID, 6)
			for index, draft := range update.Transitions {
				seq := int64(9 + index)
				event, err := Materialize(draft, seq)
				if err != nil || event.EventSeq != seq || event.Kind != draft.Kind || event.ObservedAt != draft.ObservedAt {
					t.Fatalf("materialized transition = %+v, %v", event, err)
				}
				if err := broker.ValidateTransition(run, event); err != nil {
					t.Fatalf("runner drafted an invalid broker transition: %v", err)
				}
			}
		})
	}
}

func TestEpisodeTrackerContinuationAndExitRemainBoundToEpisode(t *testing.T) {
	run := observationTestRun("claude", "2.1.337")
	tracker := observationTestTracker(t, run)
	request := observationTestPermission("disposable operation", "Yes", "No")
	continuation := detector.Observation{Kind: "permission_continuation", RuleID: "native-continuation", MatchEvidence: "complete", ContinuesRuleID: new(request.RuleID)}
	initial := observeEpisode(t, tracker, continuation, 1, 0)
	assertObservationState(t, initial, "not_visible", "hold:unknown", nil)
	assertObservationDrafts(t, initial)
	observeEpisode(t, tracker, request, 2, 100)
	opened := observeEpisode(t, tracker, request, 2, 200)
	assertObservationDrafts(t, opened, observationDraftWant{"interaction_opened", "permission_request", "", 1, 200})
	for _, ms := range []int{250, 600} {
		update := observeEpisode(t, tracker, continuation, 3, ms)
		assertObservationState(t, update, "visible", "hold:interaction", nil)
		assertObservationDrafts(t, update)
	}
	continuation.ContinuesRuleID = new("wrong-request-rule")
	wrong := observeEpisode(t, tracker, continuation, 4, 700)
	assertObservationState(t, wrong, "obscured", "hold:interaction", nil)
	assertObservationDrafts(t, wrong)
	if sequence, class, active := tracker.ActiveEpisode(); !active || sequence != 1 || class != "permission_request" {
		t.Fatalf("wrong continuation replaced the active episode: %d %s %t", sequence, class, active)
	}
	finished, err := tracker.Finish(observationTestMoment(900).ObservedAt)
	if err != nil {
		t.Fatal(err)
	}
	assertObservationState(t, finished, "not_visible", "hold:observer_unavailable", nil)
	assertObservationDrafts(t, finished, observationDraftWant{"interaction_closed", "permission_request", "process_exited", 1, 900})
	assertObservationEvidence(t, finished.Transitions[0], run, request.RuleID, 2)
	if _, err := tracker.Observe(request, 5, observationTestMoment(901)); err == nil {
		t.Fatal("finished tracker admitted an observation")
	}
}

func TestEpisodeTrackerKeepsClaudeReviewInTheOriginalQuestion(t *testing.T) {
	tracker := observationTestTracker(t, observationTestRun("claude", "2.1.322"))
	tab := recordedObservationFrame(t, "claude", "claude-2.1.322-ask-tabs-tmux-120-1", 1)
	review := recordedObservationFrame(t, "claude", "claude-2.1.322-ask-review-tmux-120-2", 2)
	for _, step := range []struct {
		frame ObservationFrame
		ms    int
	}{{tab, 0}, {tab, 100}, {review, 200}, {review, 300}} {
		detected, err := detector.Observe("claude", step.frame.View)
		if err != nil || detected.Kind != "question" {
			t.Fatalf("question capture did not classify: %+v, %v", detected, err)
		}
		update := observeEpisode(t, tracker, detected, step.frame.OutputSeq, step.ms)
		if step.ms == 100 {
			assertObservationDrafts(t, update, observationDraftWant{"interaction_opened", "question", "", 1, 100})
		} else {
			assertObservationDrafts(t, update)
		}
		if step.ms >= 100 {
			assertObservationState(t, update, "visible", "hold:interaction", nil)
		}
	}
}

func TestObservationControllerChecksStartupAndSuppressesSynchronizedAuthority(t *testing.T) {
	starting := observationTestRun("claude", "2.1.337")
	controller, err := NewObservationController(starting)
	if err != nil {
		t.Fatal(err)
	}
	frame := recordedObservationFrame(t, "claude", "claude-2.1.337-bash-command-pattern-tmux-130", 11)
	if got, err := controller.Observe(frame, observationTestMoment(0)); err != nil || len(got.Transitions) != 0 || controller.CurrentRequest() != nil {
		t.Fatalf("starting observation = %+v, %v", got, err)
	}
	running := observationTestStarted(starting)
	for _, mismatch := range []struct {
		name   string
		change func(*broker.RunRecord)
	}{
		{"owner epoch", func(run *broker.RunRecord) { run.OwnerEpoch++ }},
		{"launch nonce", func(run *broker.RunRecord) { run.LaunchNonce = strings.Repeat("b", 64) }},
		{"missing child generation", func(run *broker.RunRecord) { run.ChildStartIdentity = nil }},
	} {
		altered := running
		mismatch.change(&altered)
		if err := controller.Started(altered); err == nil {
			t.Fatalf("controller started with %s mismatch", mismatch.name)
		}
	}
	if err := controller.Started(running); err != nil {
		t.Fatal(err)
	}
	if err := controller.Started(running); err == nil {
		t.Fatal("duplicate startup succeeded")
	}
	first, err := controller.Observe(frame, observationTestMoment(10))
	if err != nil {
		t.Fatal(err)
	}
	assertObservationWait(t, first, "visible", "hold:candidate", 110)
	if controller.CurrentRequest() != nil {
		t.Fatal("candidate exposed answer authority before it became active")
	}
	settled, err := controller.Poll(frame, observationTestMoment(110))
	if err != nil {
		t.Fatal(err)
	}
	assertObservationDrafts(t, settled, observationDraftWant{"interaction_opened", "permission_request", "", 1, 110})
	request := controller.CurrentRequest()
	if request == nil || request.EpisodeSeq != 1 || request.OutputSeq != frame.OutputSeq || request.RuleID != "claude-bash-permission-auto-tip" {
		t.Fatalf("complete active request = %+v", request)
	}
	previous := *request
	frame.View.Screen.SynchronizedOutput = true
	frame.OutputSeq++
	if _, err := controller.Observe(frame, observationTestMoment(120)); err != nil || controller.CurrentRequest() != nil {
		t.Fatalf("synchronized paint exposed request %+v, %v", controller.CurrentRequest(), err)
	}
	frame.View.Screen.SynchronizedOutput = false
	frame.OutputSeq++
	if got, err := controller.Observe(frame, observationTestMoment(130)); err != nil || len(got.Transitions) != 0 {
		t.Fatalf("same request after synchronized paint = %+v, %v", got, err)
	}
	if current := controller.CurrentRequest(); current == nil || current.EpisodeSeq != previous.EpisodeSeq || current.Generation != previous.Generation || current.OutputSeq != frame.OutputSeq {
		t.Fatalf("same request lost its generation or fresh sequence: previous %+v, current %+v", previous, current)
	}
}

func TestObservationControllerClaudeCursorTransit(t *testing.T) {
	const noTip = "claude-2.1.322-no-tip-deny-pre-stage-tmux-120-1"
	const autoNo = "claude-2.1.346-auto-check-no-tmux-130"
	const autoYes = "claude-2.1.346-auto-check-yes-tmux-130"
	for _, name := range []string{"spinner outside dialog", "focus moves once", "changed dialog row"} {
		t.Run(name, func(t *testing.T) {
			capture, wantRule := noTip, "claude-bash-permission-no-tip"
			if name == "focus moves once" {
				capture, wantRule = autoNo, "claude-auto-check-permission"
			}
			starting := observationTestRun("claude", "2.1.358")
			controller, err := NewObservationController(starting)
			if err != nil {
				t.Fatal(err)
			}
			if err := controller.Started(observationTestStarted(starting)); err != nil {
				t.Fatal(err)
			}
			original := recordedObservationFrame(t, "claude", capture, 1)
			if _, err := controller.Observe(original, observationTestMoment(0)); err != nil {
				t.Fatal(err)
			}
			opening, err := controller.Poll(original, observationTestMoment(100))
			if err != nil {
				t.Fatal(err)
			}
			assertObservationDrafts(t, opening, observationDraftWant{"interaction_opened", "permission_request", "", 1, 100})
			opened := controller.CurrentRequest()
			if opened == nil || opened.RuleID != wantRule {
				t.Fatalf("opened request = %+v, want %s", opened, wantRule)
			}
			seq, ms := original.OutputSeq, 100
			observe := func(frame ObservationFrame) {
				t.Helper()
				seq++
				ms += 10
				frame.OutputSeq = seq
				update, err := controller.Observe(frame, observationTestMoment(ms))
				if err != nil {
					t.Fatal(err)
				}
				assertObservationDrafts(t, update)
			}
			assertHidden := func(generation uint64) {
				t.Helper()
				if current := controller.CurrentRequest(); current != nil || controller.RequestGeneration() != generation {
					t.Fatalf("transit request = %+v at generation %d, want hidden at %d", current, controller.RequestGeneration(), generation)
				}
			}
			assertCurrent := func(generation uint64) {
				t.Helper()
				current := controller.CurrentRequest()
				if current == nil || current.EpisodeSeq != opened.EpisodeSeq || current.RuleID != wantRule ||
					current.OutputSeq != seq || current.Generation != generation {
					t.Fatalf("returned request = %+v, want rule %s, episode %d, generation %d and sequence %d", current, wantRule, opened.EpisodeSeq, generation, seq)
				}
			}
			home := original
			home.View.Screen.CursorRow, home.View.Screen.CursorCol = 0, 0
			generation := opened.Generation
			switch name {
			case "spinner outside dialog":
				observe(observationReplaceCell(home, 0, 0, "✻"))
				assertHidden(generation)
				observe(original)
				assertCurrent(generation)
			case "focus moves once":
				observe(home)
				assertHidden(generation)
				observe(observationReplaceCell(home, original.View.Screen.CursorRow, 1, " "))
				assertHidden(generation)
				yes := recordedObservationFrame(t, "claude", autoYes, 0)
				observe(yes)
				assertCurrent(generation + 1)
				footer := yes
				footer.View.Screen.CursorRow, footer.View.Screen.CursorCol = yes.View.Screen.Rows-1, 0
				observe(footer)
				assertHidden(generation + 1)
				observe(yes)
				assertCurrent(generation + 1)
			case "changed dialog row":
				observe(observationReplaceCell(home, 20, 1, "x"))
				assertHidden(generation + 1)
				observe(original)
				assertCurrent(generation + 2)
			}
		})
	}
}

func observationReplaceCell(frame ObservationFrame, row, col uint16, text string) ObservationFrame {
	frame.View.Screen.Cells = slices.Clone(frame.View.Screen.Cells)
	frame.View.Screen.Cells[row] = slices.Clone(frame.View.Screen.Cells[row])
	frame.View.Screen.Cells[row][col].Contents = text
	return frame
}

func TestOrderedPermissionWaitsThroughCursorTransit(t *testing.T) {
	for _, name := range []string{"matching redraw", "manual input during transit"} {
		t.Run(name, func(t *testing.T) {
			f := newBoundPermissionFixtureFor(t, "claude", "auto", "2.1.358", 46, 130)
			starting := f.run
			starting.Status = "starting"
			starting.ChildPID, starting.ChildStartIdentity, starting.StartedAt = nil, nil, nil
			controller, err := NewObservationController(starting)
			if err != nil {
				t.Fatal(err)
			}
			if err := controller.Started(f.run); err != nil {
				t.Fatal(err)
			}
			f.ordered = controller
			observe := func(paint string) (CoordinatorTurn, EpisodeUpdate) {
				t.Helper()
				if paint != "" {
					f.native.input.queue(paint)
				}
				turn := f.turn(t)
				update, err := controller.Observe(ObservationFrame{View: turn.Observation.View, OutputSeq: turn.Proof.OutputSequence},
					ObservationMoment{Monotonic: f.now, ObservedAt: observationWriteStart})
				if err != nil {
					t.Fatal(err)
				}
				return turn, update
			}
			_, candidate := observe("\x1b[?1049h\x1b[32;1H Bash command\r\n╌╌╌\r\n printf fixture\r\n╌╌╌\r\n" +
				" Auto mode can't check actions in this session, so this one needs your approval\r\n Do you want to proceed?\r\n" +
				" ❯ No\r\n   Yes\r\n\r\n tab to amend · esc to cancel\x1b[38;2H")
			if candidate.NextDeadline == nil {
				t.Fatalf("Claude permission opening did not establish a candidate: %+v", candidate)
			}
			f.now = *candidate.NextDeadline
			turn, opening := observe("")
			if len(opening.Transitions) != 1 || opening.Transitions[0].Kind != "interaction_opened" {
				t.Fatalf("Claude permission opening = %+v", opening)
			}
			observed, err := detector.Observe("claude", turn.Observation.View)
			if err != nil || observed.RuleID != "claude-auto-check-permission" {
				t.Fatalf("Claude permission observation = %+v, %v", observed, err)
			}
			request := f.inspect(t, f.persistOpening(t, observed, turn.Proof.OutputSequence))
			request.Decision = new("allow")
			f.admit(t, request)
			f.awaitBytes(t, "\x0e")
			advance := func(paint string) *control.InputReply {
				t.Helper()
				turn, update := observe(paint)
				assertObservationDrafts(t, update)
				reply, err := f.coordinator.Advance(turn, f.deadline)
				if err != nil {
					t.Fatal(err)
				}
				return reply
			}
			if reply := advance("\x1b[H"); reply != nil || controller.CurrentRequest() != nil || f.native.output.bytes != "\x0e" {
				t.Fatalf("proof ended during transit: reply %+v, request %+v, child bytes %q", reply, controller.CurrentRequest(), f.native.output.bytes)
			}
			const focusYes = "\x1b[38;1H   No\r\n ❯ Yes\x1b[39;2H"
			wantStatus, wantStage, wantBytes := "accepted", "submitted", "\x0e\r"
			var reply *control.InputReply
			if name == "manual input during transit" {
				f.outer.queue("x")
				reply = advance("")
				if reply == nil || reply.PermissionResponse == nil || permissionValue(reply.PermissionResponse.Reason) != "manual_input" {
					t.Fatalf("manual input did not invalidate the pending answer: %+v", reply)
				}
				if resumed := advance(focusYes); resumed != nil {
					t.Fatalf("redraw resumed an invalidated answer: %+v", resumed)
				}
				wantStatus, wantStage, wantBytes = "uncertain", "partial", "\x0ex"
			} else {
				reply = advance(focusYes)
			}
			if reply == nil {
				t.Fatal("permission answer did not complete")
			}
			f.replies = append(f.replies, *reply)
			f.assertReply(t, request, wantStatus, wantStage, wantBytes)
			f.assertNoOrdinaryInput(t)
		})
	}
}

func TestObservationControllerProjectsHealthAndRejectsRegressions(t *testing.T) {
	run := observationTestRun("codex", "0.177.3")
	controller, err := NewObservationController(run)
	if err != nil {
		t.Fatal(err)
	}
	if err := controller.Started(observationTestStarted(run)); err != nil {
		t.Fatal(err)
	}
	frame := recordedObservationFrame(t, "codex", "codex-0.177.3-composer-259-tmux-member-clear-120", 4)
	if _, err := controller.Observe(frame, observationTestMoment(10)); err != nil {
		t.Fatal(err)
	}
	wantGeometry := &control.PaneGeometry{Rows: frame.View.Screen.Rows, Columns: frame.View.Screen.Cols, MinRows: 5, MinColumns: 40}
	health := controller.Health(ObservationWriterStatus{})
	if want := (control.ObservationHealth{Visibility: "not_visible", Eligibility: "composer_empty", Geometry: wantGeometry}); !reflect.DeepEqual(health, want) {
		t.Fatalf("healthy editor = %+v; want %+v", health, want)
	}
	pending := controller.Health(ObservationWriterStatus{PendingCount: 1})
	if pending.Eligibility != "hold:gap" || pending.Degraded || pending.PendingCount != 1 {
		t.Fatalf("pending writer health = %+v; want an input hold without degradation", pending)
	}
	degraded := controller.Health(ObservationWriterStatus{PendingCount: 2, GapCount: 3, Diagnostic: new("database\nbusy")})
	if degraded.Eligibility != "hold:gap" || !degraded.Degraded || degraded.PendingCount != 2 || degraded.GapCount != 3 ||
		!observationTestValue(degraded.Diagnostic, "sink_unavailable") || !observationTestValue(degraded.WriterDiagnostic, "database busy") {
		t.Fatalf("degraded writer health = %+v", degraded)
	}
	if _, err := controller.Poll(frame, observationTestMoment(9)); err == nil || !strings.Contains(err.Error(), "clock regressed") {
		t.Fatalf("regressed monotonic time = %v", err)
	}
	frame.OutputSeq--
	if _, err := controller.Observe(frame, observationTestMoment(11)); err == nil || !strings.Contains(err.Error(), "output sequence regressed") {
		t.Fatalf("regressed output sequence = %v", err)
	}
	if got := controller.Health(ObservationWriterStatus{}); !reflect.DeepEqual(got, health) {
		t.Fatalf("regression mutated the recoverable observation: %+v", got)
	}
	model, err := screen.New(2, 20, nil)
	if err != nil {
		t.Fatal(err)
	}
	narrow := ObservationFrame{View: detector.View{Screen: model.Snapshot(), PaintedCols: 20}, OutputSeq: 5}
	if _, err := controller.Observe(narrow, observationTestMoment(12)); err != nil {
		t.Fatal(err)
	}
	under := controller.Health(ObservationWriterStatus{})
	if under.Eligibility != "hold:geometry" || under.Geometry == nil || !under.Geometry.BelowMinimum || under.Geometry.Rows != 2 || under.Geometry.Columns != 20 {
		t.Fatalf("undersized pane health = %+v, geometry %+v", under, under.Geometry)
	}
}

func observationTestRun(backend, version string) broker.RunRecord {
	return broker.RunRecord{RunID: 7, MemberID: 12, FleetID: 1, DirectorMemberID: 11, Backend: backend,
		NativeVersion: new(version), LaunchNonce: strings.Repeat("a", 64), OwnerEpoch: 2, OwnerKind: "runner", OwnerPID: 400,
		OwnerStartIdentity: "observer-fixture", Status: "starting", CleanupState: "incomplete"}
}

func observationTestStarted(run broker.RunRecord) broker.RunRecord {
	run.Status = "running"
	run.ChildPID, run.ChildStartIdentity = new(int64(401)), new("fixture-child")
	run.StartedAt = new(observationTestMoment(0).ObservedAt)
	return run
}

func observationTestTracker(t *testing.T, run broker.RunRecord) *EpisodeTracker {
	t.Helper()
	tracker, err := NewEpisodeTracker(run)
	if err != nil {
		t.Fatal(err)
	}
	return tracker
}

func observationTestPermission(operation string, choices ...string) detector.Observation {
	return detector.Observation{Kind: "permission_request", RuleID: "claude-bash-permission-auto-tip", MatchEvidence: "complete", Operation: &operation, Choices: choices}
}

func observationTestMoment(ms int) ObservationMoment {
	stamp := time.Date(2026, 10, 26, 16, 40, 0, 0, time.UTC).Add(time.Duration(ms) * time.Millisecond)
	return ObservationMoment{Monotonic: stamp, ObservedAt: stamp.Format("2006-01-02T15:04:05.000000+00:00")}
}

func observeEpisode(t *testing.T, tracker *EpisodeTracker, value detector.Observation, sequence uint64, ms int) EpisodeUpdate {
	t.Helper()
	got, err := tracker.Observe(value, sequence, observationTestMoment(ms))
	if err != nil {
		t.Fatalf("observation at %d ms: %v", ms, err)
	}
	return got
}

func assertObservationWait(t *testing.T, got EpisodeUpdate, visibility, eligibility string, deadline int) {
	t.Helper()
	at := observationTestMoment(deadline).Monotonic
	assertObservationState(t, got, visibility, eligibility, &at)
	assertObservationDrafts(t, got)
}

func assertObservationState(t *testing.T, got EpisodeUpdate, visibility, eligibility string, deadline *time.Time) {
	t.Helper()
	if got.Visibility != visibility || got.Eligibility != eligibility || !reflect.DeepEqual(got.NextDeadline, deadline) {
		t.Fatalf("observation = %+v; want visibility=%s eligibility=%s deadline=%v", got, visibility, eligibility, deadline)
	}
}

type observationDraftWant struct {
	kind    broker.RuntimeEventKind
	class   broker.InteractionClass
	close   broker.InteractionCloseReason
	episode int64
	ms      int
}

func assertObservationDrafts(t *testing.T, update EpisodeUpdate, want ...observationDraftWant) {
	t.Helper()
	if len(update.Transitions) != len(want) {
		t.Fatalf("transition drafts = %+v; want %+v", update.Transitions, want)
	}
	for index, expected := range want {
		got := update.Transitions[index]
		if got.RunID != 7 || got.Kind != expected.kind || !observationTestValue(got.EpisodeSeq, expected.episode) ||
			!observationTestValue(got.Classification, expected.class) || got.ObservedAt != observationTestMoment(expected.ms).ObservedAt ||
			(expected.close == "" && got.CloseReason != nil) || (expected.close != "" && !observationTestValue(got.CloseReason, expected.close)) || len(got.CauseJSON) != 0 {
			t.Fatalf("draft %d = %+v; want %+v", index, got, expected)
		}
	}
}

func assertObservationEvidence(t *testing.T, draft TransitionDraft, run broker.RunRecord, rule string, sequence uint64) {
	t.Helper()
	want, err := broker.RunEvidence(run, rule, sequence)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(draft.EvidenceJSON, want) || bytes.Contains(draft.EvidenceJSON, []byte("private")) {
		t.Fatalf("draft exposes non-metadata or changed evidence: %s; want %s", draft.EvidenceJSON, want)
	}
}

func observationTestValue[T comparable](actual *T, expected T) bool {
	return actual != nil && *actual == expected
}

func recordedObservationFrame(t *testing.T, backend, id string, sequence uint64) ObservationFrame {
	t.Helper()
	type colorWire struct {
		Kind           string `json:"kind"`
		Index, R, G, B uint8
	}
	type paintRun struct {
		Row                  uint16     `json:"row"`
		Start                uint16     `json:"start_col"`
		End                  uint16     `json:"end_col"`
		Foreground           *colorWire `json:"foreground"`
		Background           *colorWire `json:"bg"`
		Bold, Faint, Inverse bool
	}
	type capture struct {
		Rows, Cols      uint16
		PaintedCols     *uint16    `json:"painted_cols"`
		CursorRow       *uint16    `json:"cursor_row"`
		CursorCol       *uint16    `json:"cursor_col"`
		AlternateScreen *bool      `json:"alternate_screen"`
		Lines           []string   `json:"lines"`
		Styles          []paintRun `json:"cell_styles"`
		Backgrounds     []paintRun `json:"cell_backgrounds"`
	}
	var corpus struct {
		Screens map[string]capture `json:"screens"`
	}
	data, err := os.ReadFile(filepath.Join("..", "..", "assets", "conformance", "screens", backend+".json"))
	if err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(data, &corpus); err != nil {
		t.Fatal(err)
	}
	value, ok := corpus.Screens[id]
	if !ok || len(value.Lines) != int(value.Rows) || value.CursorRow == nil || value.CursorCol == nil || value.AlternateScreen == nil {
		t.Fatalf("capture %q lacks the expected geometry and cursor metadata", id)
	}
	model, err := screen.New(value.Rows, value.Cols, nil)
	if err != nil {
		t.Fatal(err)
	}
	var paint strings.Builder
	for row, line := range value.Lines {
		if line != "" {
			fmt.Fprintf(&paint, "\x1b[%d;1H%s", row+1, line)
		}
	}
	if input := []byte(paint.String()); model.FeedObserved(input, nil) != len(input) {
		t.Fatal("observation replay did not consume the full paint")
	}
	snapshot := model.Snapshot()
	snapshot.CursorRow = *value.CursorRow
	snapshot.CursorCol = min(*value.CursorCol, value.Cols-1)
	snapshot.AlternateScreen = *value.AlternateScreen
	color := func(value *colorWire) screen.Color {
		if value == nil {
			return screen.Color{Kind: screen.ColorDefault}
		}
		switch value.Kind {
		case "indexed":
			return screen.Color{Kind: screen.ColorIndexed, Index: value.Index}
		case "rgb":
			return screen.Color{Kind: screen.ColorRGB, R: value.R, G: value.G, B: value.B}
		default:
			t.Fatalf("unknown capture color kind %q", value.Kind)
			return screen.Color{}
		}
	}
	painted := value.Cols
	if value.PaintedCols != nil {
		painted = *value.PaintedCols
	}
	apply := func(run paintRun, set func(*screen.Cell)) {
		if run.Row >= value.Rows || run.Start >= run.End || run.End > painted {
			t.Fatalf("capture attribute run outside painted geometry: row %d columns %d–%d", run.Row, run.Start, run.End)
		}
		for col := run.Start; col < run.End; col++ {
			cell := &snapshot.Cells[run.Row][col]
			if cell.WideContinuation {
				continue
			}
			if cell.Contents == "" {
				cell.Contents = " "
			}
			set(cell)
		}
	}
	for _, run := range value.Styles {
		apply(run, func(cell *screen.Cell) {
			cell.Foreground, cell.Bold, cell.Dim, cell.Inverse = color(run.Foreground), run.Bold, run.Faint, run.Inverse
		})
	}
	for _, run := range value.Backgrounds {
		if run.Background == nil {
			t.Fatal("capture background run is missing its color")
		}
		apply(run, func(cell *screen.Cell) { cell.Background = color(run.Background) })
	}
	return ObservationFrame{View: detector.View{Screen: snapshot, PaintedCols: painted, CursorKnown: true, AlternateScreenKnown: true}, OutputSeq: sequence}
}
