package runner

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/detector"
	"github.com/himkt/cafleet/internal/screen"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const (
	boundPermissionRule  = "opencode-shell-permission"
	boundContinuation    = "opencode-reject-reason"
	boundPermissionMenu  = "\x1b[48;2;32;32;32m"
	boundPermissionFocus = "\x1b[48;2;35;52;75m"
)

func TestBoundPermissionOpenCodeWritesDenyOnlyAfterFocusAndContinuation(t *testing.T) {
	f := newBoundPermissionFixture(t)
	request := f.openAndInspect(t)
	f.admit(t, request)
	f.awaitBytes(t, "h")
	f.assertWaiting(t, "h")

	f.focus("deny-once")
	f.assertDetected(t, "permission_request", boundPermissionRule)
	f.awaitBytes(t, "h\r")
	f.assertWaiting(t, "h\r")

	f.continuation("")
	continuation := f.assertDetected(t, "permission_continuation", boundContinuation)
	if continuation.ContinuesRuleID == nil || *continuation.ContinuesRuleID != boundPermissionRule {
		t.Fatalf("wrong detected continuation binding: %+v", continuation)
	}
	f.assertReply(t, request, "accepted", "submitted", "h\r\r")
	if replay := f.reply(t, request); replay == nil {
		t.Fatal("replayed permission response became pending again")
	} else {
		f.replies = append(f.replies, *replay)
	}
	f.assertReply(t, request, "rejected", "zero_bytes", "h\r\r")
	f.assertNoOrdinaryInput(t)
}

func TestBoundPermissionStopsAtChangedFocusOrInterruptedContinuation(t *testing.T) {
	for _, scenario := range []struct{ name, bytes string }{
		{"untested focus", "h"},
		{"nonempty rejection reason", "h\r"},
		{"manual input before continuation", "h\rx"},
	} {
		t.Run(scenario.name, func(t *testing.T) {
			f := newBoundPermissionFixture(t)
			request := f.openAndInspect(t)
			f.admit(t, request)
			f.awaitBytes(t, "h")
			if scenario.name == "untested focus" {
				f.focus("persistent")
			} else {
				f.focus("deny-once")
				f.awaitBytes(t, "h\r")
				if scenario.name == "manual input before continuation" {
					f.outer.queue("x")
					f.continuation("")
				} else {
					f.continuation("operator draft")
				}
			}
			for range 4 {
				if len(f.replies) != 0 {
					break
				}
				f.advance(t)
			}
			if len(f.replies) == 0 {
				f.now = f.deadline.Add(time.Millisecond)
			}
			f.assertReply(t, request, "uncertain", "partial", scenario.bytes)
			f.assertNoOrdinaryInput(t)
		})
	}
}

func TestBoundPermissionRechecksOpeningMessageLinkBeforeFirstWrite(t *testing.T) {
	f := newBoundPermissionFixture(t)
	request := f.openAndInspect(t)
	f.admit(t, request)
	observationWriteSQL(t, f.reader, fmt.Sprintf(`UPDATE member_runtime_events SET message_id=NULL, archive_reason='head_not_ready' WHERE event_id=%d`, request.EventID))
	for range 8 {
		turn := f.turn(t)
		reply, err := f.coordinator.Advance(turn, f.now.Add(time.Second))
		if f.native.output.bytes != "" {
			t.Fatalf("detached opening authorized child bytes %q", f.native.output.bytes)
		}
		if err != nil || reply != nil && reply.PermissionResponse != nil && reply.PermissionResponse.Status == "rejected" && reply.PermissionResponse.Stage == "zero_bytes" {
			f.assertNoOrdinaryInput(t)
			return
		}
		f.now = f.now.Add(50 * time.Millisecond)
	}
	t.Fatal("detached opening produced neither an error nor a zero-byte rejection")
}

func TestBoundPermissionRejectsOriginalTokenAfterFocusReturns(t *testing.T) {
	f := newBoundPermissionFixture(t)
	starting := f.run
	starting.Status = "starting"
	starting.ChildPID, starting.ChildStartIdentity, starting.StartedAt = nil, nil, nil
	ordered, err := NewObservationController(starting)
	if err != nil {
		t.Fatal(err)
	}
	if err := ordered.Started(f.run); err != nil {
		t.Fatal(err)
	}
	f.ordered = ordered
	observe := func() EpisodeUpdate {
		t.Helper()
		turn := f.turn(t)
		update, err := ordered.Observe(ObservationFrame{View: turn.Observation.View, OutputSeq: turn.Proof.OutputSequence},
			ObservationMoment{Monotonic: f.now, ObservedAt: observationWriteStart})
		if err != nil {
			t.Fatal(err)
		}
		return update
	}
	f.native.input.queue(boundPermissionOpening())
	candidate := observe()
	if candidate.NextDeadline == nil {
		t.Fatalf("permission opening did not start an observation candidate: %+v", candidate)
	}
	f.now = *candidate.NextDeadline
	opening := observe()
	if len(opening.Transitions) != 1 || opening.Transitions[0].Kind != "interaction_opened" {
		t.Fatalf("expected one permission opening: %+v", opening)
	}
	transition, err := Materialize(opening.Transitions[0], 1)
	if err != nil {
		t.Fatal(err)
	}
	event, _, err := broker.PersistTransition(f.reader, f.run.Owner(), transition, broker.PersistenceLive)
	if err != nil || event.InteractionID == nil || event.MessageID == nil {
		t.Fatalf("ordered permission opening = %+v, %v", event, err)
	}
	request := f.inspect(t, event)
	current := ordered.CurrentRequest()
	if current == nil {
		t.Fatal("inspection did not observe a permission request")
	}
	original := *current
	for _, focus := range []string{"deny-once", "allow-once"} {
		f.focus(focus)
		update := observe()
		changed := ordered.CurrentRequest()
		matched := ordered.answers["opencode-shell-deny-once"]
		if len(update.Transitions) != 0 || changed == nil || changed.EpisodeSeq != original.EpisodeSeq ||
			changed.Generation <= current.Generation || matched.FocusedChoiceID == nil || *matched.FocusedChoiceID != focus {
			t.Fatalf("focus %s did not change the request within the same episode: request %+v, match %+v, update %+v", focus, changed, matched, update)
		}
		current = changed
	}
	reply, err := f.coordinator.Receive(request, f.turn(t).Observation, f.deadline)
	if err != nil {
		if !strings.Contains(err.Error(), "token identity changed") {
			t.Fatalf("original token failed for an unexpected reason: %v", err)
		}
	} else if reply == nil || reply.PermissionResponse == nil || reply.PermissionResponse.Status != "rejected" || reply.PermissionResponse.Stage != "zero_bytes" {
		t.Fatalf("original token was not rejected at zero bytes: %+v", reply)
	}
	f.assertWaiting(t, "")
	f.assertNoOrdinaryInput(t)
}

func TestBoundPermissionInspectLabelsClaudeDecline(t *testing.T) {
	const captureID = "claude-2.1.312-auto-default-decline-pre-stage-1"
	const rule = "claude-auto-default-nudge"
	data, err := os.ReadFile(filepath.Join("..", "..", "assets", "conformance", "screens", "claude.json"))
	if err != nil {
		t.Fatal(err)
	}
	var corpus struct {
		Screens map[string]struct {
			Rows, Cols      uint16
			NativeVersion   string  `json:"native_version"`
			CursorRow       *uint16 `json:"cursor_row"`
			CursorCol       *uint16 `json:"cursor_col"`
			AlternateScreen bool    `json:"alternate_screen"`
			Lines           []string
		}
	}
	if err := json.Unmarshal(data, &corpus); err != nil {
		t.Fatal(err)
	}
	capture, ok := corpus.Screens[captureID]
	if !ok || capture.CursorRow == nil || capture.CursorCol == nil || !capture.AlternateScreen || len(capture.Lines) != int(capture.Rows) {
		t.Fatalf("missing geometry for Claude screen %q", captureID)
	}
	f := newBoundPermissionFixtureFor(t, "claude", "auto", capture.NativeVersion, capture.Rows, capture.Cols)
	f.native.input.queue(fmt.Sprintf("\x1b[?1049h%s\x1b[%d;%dH", strings.Join(capture.Lines, "\r\n"), *capture.CursorRow+1, *capture.CursorCol+1))
	observed := f.assertDetected(t, "question", rule)
	event := f.persistOpening(t, observed, f.transport.Snapshot().OutputSequence)
	request := control.InputRequest{Identity: artifact.ControlIdentityFromRun(f.run), Kind: "permission_inspect",
		InteractionID: *event.InteractionID, EventID: event.EventID, ExpiresAtMonoNS: 9_000_000_000}
	reply := f.reply(t, request)
	if reply == nil {
		t.Fatal("missing permission_inspect reply")
	}
	frame, err := control.EncodeInputReply(*reply, nil)
	if err != nil {
		t.Fatal(err)
	}
	decoded, err := control.DecodeInputReply(frame[4:], request)
	if err != nil || decoded.Inspection == nil {
		t.Fatalf("permission_inspect reply = %+v, %v", decoded, err)
	}
	inspection := decoded.Inspection
	want := []control.InputSupportedChoice{{ChoiceID: "decline", Label: "No, keep manual mode", Scope: "persistent"}}
	if inspection.AnswerCapability != "tested" || inspection.RequestToken == nil || len(inspection.SupportedDecisions) != 0 ||
		!slices.Equal(inspection.SupportedChoices, want) {
		t.Fatalf("decline-only permission_inspect = %+v, want single choice %+v", inspection, want)
	}
	if f.native.output.bytes != "" {
		t.Fatalf("permission_inspect wrote child bytes %q", f.native.output.bytes)
	}
}

type boundPermissionObserver struct{ transportTestObserver }

func (*boundPermissionObserver) InputHealth() control.ObservationHealth {
	return control.ObservationHealth{Visibility: "visible", Eligibility: "hold:interaction"}
}

type boundPermissionFixture struct {
	conn, reader  *sqlite3.Conn
	run           broker.RunRecord
	coordinator   *InputCoordinator
	transport     *Transport
	ordered       *ObservationController
	now, deadline time.Time
	outer         transportTestReader
	native        transportTestNative
	display       transportTestWriter
	observer      boundPermissionObserver
	replies       []control.InputReply
}

func newBoundPermissionFixture(t *testing.T) *boundPermissionFixture {
	t.Helper()
	return newBoundPermissionFixtureFor(t, "opencode", "cafleet-ask", "2.4.5", 43, 114)
}

func newBoundPermissionFixtureFor(t *testing.T, agent, mode, version string, rows, cols uint16) *boundPermissionFixture {
	t.Helper()
	root, err := os.MkdirTemp("/tmp", "cfbound-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(root) })
	path := filepath.Join(root, "fixture.db")
	if applied, err := storage.Prepare(path); err != nil || !applied {
		t.Fatalf("prepare bound permission database = %t, %v", applied, err)
	}
	conn := openObservationWriteDB(t, path)
	identity, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	raw, err := identity.CanonicalJSON()
	if err != nil {
		t.Fatal(err)
	}
	observationWriteSQL(t, conn, fmt.Sprintf(`
INSERT INTO fleets(fleet_id,name,created_at) VALUES(1,'bound-permission',%[1]s);
INSERT INTO members(member_id,fleet_id,name,status,registered_at) VALUES
 (11,1,'Director','active',%[1]s),(12,1,'Member','active',%[1]s);
UPDATE fleets SET director_member_id=11 WHERE fleet_id=1;
INSERT INTO member_placements(member_id,backend,mux_session,mux_window_id,mux_window_name,window_ordinal,column_side,mux_pane_id,coding_agent,mux_server) VALUES
 (11,'tmux','fixture','@1','root',0,'left','%%1','opencode','/fixture/tmux.sock'),
 (12,'tmux','fixture','@2','worker',1,'left','%%2',%[3]s,'/fixture/tmux.sock');
INSERT INTO member_runs(run_id,member_id,fleet_id,director_member_id,backend,database_identity_json,launch_nonce,runtime_path,resolved_mode,
 status,native_version,owner_epoch,owner_kind,owner_pid,owner_start_identity,cleanup_state)
VALUES(31,12,1,11,%[3]s,%[2]s,lower(hex(zeroblob(32))),'/pending-runtime',%[4]s,'starting',%[5]s,1,'creator',1,'fixture-creator','incomplete');`,
		sqlite3.Quote(observationWriteStart), sqlite3.Quote(string(raw)), sqlite3.Quote(agent), sqlite3.Quote(mode), sqlite3.Quote(version)))
	artifacts, err := artifact.CreateRunArtifacts(conn, 31, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { artifacts.Close() })
	observationWriteSQL(t, conn, `UPDATE member_runs SET status='running',owner_epoch=2,owner_kind='runner',owner_pid=401,owner_start_identity='fixture-runner',
 runner_pid=401,runner_start_identity='fixture-runner',child_pid=402,child_start_identity='fixture-child',
 started_at='2027-01-01T00:00:00Z',last_health_at='2027-01-01T00:00:00Z' WHERE run_id=31`)
	member, err := broker.ActiveMember(conn, 12)
	if err != nil || member.Runtime == nil {
		t.Fatalf("bound permission member = %+v, %v", member, err)
	}
	now := time.Now()
	f := &boundPermissionFixture{conn: conn, reader: openObservationWriteDB(t, path), run: member.Runtime.Run, now: now, deadline: now.Add(4 * time.Second)}
	model, err := screen.New(rows, cols, nil)
	if err != nil {
		t.Fatal(err)
	}
	clock := func() time.Time { return f.now }
	f.transport, err = NewTransport(model, TransportLimits{InputBytes: 65536, DisplayBytes: 65536, BytesPerTick: 65536}, clock)
	if err != nil {
		t.Fatal(err)
	}
	f.coordinator, err = NewInputCoordinator(conn, CoordinatorOptions{Run: f.run, Placement: member.Placement,
		DatabaseURL: "sqlite:///" + identity.CanonicalPath(), Transport: f.transport, Now: clock})
	if err != nil {
		t.Fatal(err)
	}
	return f
}

func (f *boundPermissionFixture) openAndInspect(t *testing.T) control.InputRequest {
	t.Helper()
	f.native.input.queue(boundPermissionOpening())
	turn := f.turn(t)
	observed, err := detector.Observe("opencode", turn.Observation.View)
	if err != nil || observed.Kind != "permission_request" || observed.RuleID != boundPermissionRule {
		t.Fatalf("opening screen = %+v, %v", observed, err)
	}
	return f.inspect(t, f.persistOpening(t, observed, turn.Proof.OutputSequence))
}

func (f *boundPermissionFixture) persistOpening(t *testing.T, observed detector.Observation, outputSeq uint64) broker.RuntimeEventRecord {
	t.Helper()
	evidence, err := broker.RunEvidence(f.run, observed.RuleID, outputSeq)
	if err != nil {
		t.Fatal(err)
	}
	event, _, err := broker.PersistTransition(f.reader, f.run.Owner(), broker.ObservedTransition{
		RunID: f.run.RunID, EventSeq: 1, EpisodeSeq: new(int64(1)), Kind: "interaction_opened",
		Classification: new(broker.InteractionClass(observed.Kind)), ObservedAt: observationWriteStart, EvidenceJSON: evidence,
	}, broker.PersistenceLive)
	if err != nil || event.InteractionID == nil || event.MessageID == nil {
		t.Fatalf("bound opening event = %+v, %v", event, err)
	}
	return event
}

func (f *boundPermissionFixture) inspect(t *testing.T, event broker.RuntimeEventRecord) control.InputRequest {
	t.Helper()
	request := control.InputRequest{Identity: artifact.ControlIdentityFromRun(f.run), Kind: "permission_inspect",
		InteractionID: *event.InteractionID, EventID: event.EventID, ExpiresAtMonoNS: 9_000_000_000}
	inspection := f.reply(t, request)
	if inspection == nil || inspection.Inspection == nil {
		t.Fatalf("missing inspection reply: %+v", inspection)
	}
	inspected := inspection.Inspection
	if inspected.RequestToken == nil || len(*inspected.RequestToken) != 64 || inspected.MessageID != *event.MessageID ||
		inspected.InteractionID != *event.InteractionID || inspected.EventID != event.EventID || !slices.Contains(inspected.SupportedDecisions, "deny") {
		t.Fatalf("inspection does not bind the visible durable episode: %+v", inspected)
	}
	if f.native.output.bytes != "" {
		t.Fatalf("inspection wrote bytes %q", f.native.output.bytes)
	}
	request.Kind, request.Decision, request.RequestToken = "permission_respond", new("deny"), *inspected.RequestToken
	return request
}

func boundPermissionOpening() string {
	boxed := func(label string) string {
		return fmt.Sprintf("\x1b[48;2;20;20;20m%-110s\x1b[38;2;32;32;32m█\x1b[0m", label)
	}
	return "\x1b[2J\x1b[15;1H  △ Permission required\r\n" + boxed("   # Shell command") + "\r\n" +
		boxed("  $ printf fixture") + "\r\n" + boxed("") + "\r\n" + boundPermissionMenuRow("allow-once")
}

func boundPermissionMenuRow(focus string) string {
	paint := func(id, label string) string {
		if id == focus {
			return boundPermissionFocus + label + boundPermissionMenu
		}
		return label
	}
	return boundPermissionMenu + "   " + paint("allow-once", "Allow once") + "   " + paint("persistent", "Always allow") + "   " +
		paint("deny-once", "Reject") + "  ⇆ select  enter confirm  esc reject\x1b[0m"
}

func (f *boundPermissionFixture) focus(choice string) {
	f.native.input.queue("\x1b[?2026h\x1b[19;1H" + boundPermissionMenuRow(choice) + "\x1b[?2026l")
}

func (f *boundPermissionFixture) continuation(text string) {
	content := "  Tell OpenCode what to do differently"
	if text != "" {
		content = "  " + text
	}
	f.native.input.queue("\x1b[?2026h\x1b[15;1H\x1b[5M\x1b[8;1H  △ Reject permission\r\n\r\n" +
		"  Tell OpenCode what to do differently\r\n\r\n" + content + "\r\n  enter confirm  esc cancel\x1b[?2026l")
}

func (f *boundPermissionFixture) assertDetected(t *testing.T, kind, rule string) detector.Observation {
	t.Helper()
	view := f.turn(t).Observation.View
	got, err := detector.Observe(f.run.Backend, view)
	if err != nil || got.Kind != kind || got.RuleID != rule {
		t.Fatalf("detected = %+v, %v, want %s/%s", got, err, kind, rule)
	}
	return got
}

func (f *boundPermissionFixture) turn(t *testing.T) CoordinatorTurn {
	t.Helper()
	drain, err := f.transport.QuiesceForInput(&f.outer, &f.native, &f.display, &f.observer, f.now.Add(time.Second))
	if err != nil || drain.Proof == nil {
		t.Fatalf("expected fresh bound-permission proof, got %+v, %v", drain, err)
	}
	view := f.transport.Snapshot().Screen
	return CoordinatorTurn{Proof: drain.Proof, Outer: &f.outer, Native: &f.native,
		Observation: CoordinatorObservation{View: detector.View{Screen: view, PaintedCols: view.Cols, CursorKnown: true, AlternateScreenKnown: true}, Ordered: f.ordered}}
}

func (f *boundPermissionFixture) reply(t *testing.T, wire control.InputRequest) *control.InputReply {
	t.Helper()
	frame, err := control.EncodeInputRequest(wire)
	if err != nil {
		t.Fatal(err)
	}
	request, err := control.DecodeInputRequest(frame[4:])
	if err != nil {
		t.Fatal(err)
	}
	reply, err := f.coordinator.Receive(request, f.turn(t).Observation, f.deadline)
	if err != nil {
		t.Fatal(err)
	}
	return reply
}

func (f *boundPermissionFixture) admit(t *testing.T, request control.InputRequest) {
	t.Helper()
	if reply := f.reply(t, request); reply != nil || f.native.output.bytes != "" {
		t.Fatalf("bound input admission = %+v, child bytes %q", reply, f.native.output.bytes)
	}
}

func (f *boundPermissionFixture) advance(t *testing.T) {
	t.Helper()
	f.now = f.now.Add(50 * time.Millisecond)
	reply, err := f.coordinator.Advance(f.turn(t), f.now.Add(time.Second))
	if err != nil {
		t.Fatal(err)
	}
	if reply != nil {
		f.replies = append(f.replies, *reply)
	}
}

func (f *boundPermissionFixture) awaitBytes(t *testing.T, want string) {
	t.Helper()
	for range 16 {
		if f.native.output.bytes == want {
			return
		}
		f.advance(t)
		if !strings.HasPrefix(want, f.native.output.bytes) || len(f.replies) != 0 {
			t.Fatalf("child wrote %q, replies %+v while awaiting %q", f.native.output.bytes, f.replies, want)
		}
	}
	t.Fatalf("child wrote %q, want %q", f.native.output.bytes, want)
}

func (f *boundPermissionFixture) assertWaiting(t *testing.T, want string) {
	t.Helper()
	for range 3 {
		f.advance(t)
	}
	if f.native.output.bytes != want || len(f.replies) != 0 {
		t.Fatalf("unsatisfied gate wrote %q, replies %+v; want %q", f.native.output.bytes, f.replies, want)
	}
}

func (f *boundPermissionFixture) assertReply(t *testing.T, request control.InputRequest, status, stage, expectedBytes string) {
	t.Helper()
	for range 16 {
		if len(f.replies) != 0 {
			break
		}
		f.advance(t)
	}
	if len(f.replies) != 1 || f.native.output.bytes != expectedBytes {
		t.Fatalf("permission completion = %+v, child bytes %q, want one reply and %q", f.replies, f.native.output.bytes, expectedBytes)
	}
	frame, err := control.EncodeInputReply(f.replies[0], nil)
	if err != nil {
		t.Fatal(err)
	}
	f.replies = nil
	reply, err := control.DecodeInputReply(frame[4:], request)
	if err != nil || reply.PermissionResponse == nil || reply.PermissionResponse.Status != status || reply.PermissionResponse.Stage != stage {
		t.Fatalf("permission reply = %+v, %v, want %s at %s", reply.PermissionResponse, err, status, stage)
	}
}

func (f *boundPermissionFixture) assertNoOrdinaryInput(t *testing.T) {
	t.Helper()

	stmt, _, err := f.reader.Prepare(`SELECT (SELECT count(*) FROM member_input_operations),
        (SELECT count(*) FROM member_runtime_events WHERE kind IN ('input_delivery_result','input_delivery_stalled'))`)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if !stmt.Step() || stmt.ColumnInt64(0) != 0 || stmt.ColumnInt64(1) != 0 {
		t.Fatalf("permission answer created ordinary input history: %v", stmt.Err())
	}
}
