package runner

import (
	"fmt"
	"io"
	"os"
	"path/filepath"
	"reflect"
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

func TestCoordinatorOrdersDeferredReceiptsAheadOfFreshPreview(t *testing.T) {
	f := newCoordinatorFixture(t)
	message, err := broker.SendMessage(f.conn, f.run.DirectorMemberID, f.run.MemberID, "reserved notification")
	if err != nil {
		t.Fatal(err)
	}
	observationWriteSQL(t, f.conn, fmt.Sprintf("UPDATE messages SET preview_reserved_at=created_at WHERE message_id=%d", message.MessageID))
	f.occupied = true
	f.paintComposer("")
	first := f.queue(t, "prompt:first", "first queued input")
	second := f.queue(t, "prompt:second", "second queued input")
	if first.InputID >= second.InputID || first.DeferredAt == nil || second.DeferredAt == nil || f.coordinator.CanStagePreview() {
		t.Fatalf("deferred receipts = %+v, %+v; want FIFO with fresh preview disabled", first, second)
	}
	for range 3 {
		f.advance(t)
	}
	if f.native.output.bytes != "" || f.input(t, first.OperationKey).State != "ready" || f.input(t, second.OperationKey).State != "ready" {
		t.Fatalf("occupied preview permitted explicit input: %q", f.native.output.bytes)
	}
	observationWriteSQL(t, f.conn, fmt.Sprintf("UPDATE messages SET status_state='sent', preview_reserved_at=NULL WHERE message_id=%d", message.MessageID))
	f.occupied = false
	f.paintComposer("")
	f.until(t, func() bool { return f.native.output.bytes != "" })
	if f.native.output.bytes != "first queued input" || f.input(t, first.OperationKey).State != "in_progress" ||
		f.input(t, second.OperationKey).State != "ready" || f.coordinator.CanStagePreview() {
		t.Fatalf("first eligible deferred write = %q; want FIFO head only", f.native.output.bytes)
	}
	f.paintComposer("first queued input")
	f.now = f.now.Add(time.Second)
	f.until(t, func() bool { return strings.Contains(f.native.output.bytes, "\r") })
	if f.native.output.bytes != "first queued input\r" || f.input(t, first.OperationKey).State != "in_progress" {
		t.Fatalf("submitted bytes or receipt changed before cleared editor: %q", f.native.output.bytes)
	}
	f.paintComposer("")
	f.until(t, func() bool { return f.input(t, first.OperationKey).State == "accepted" })
	f.until(t, func() bool { return strings.Contains(f.native.output.bytes, "second") })
	if got := f.native.output.bytes; got != "first queued input\rsecond queued input" {
		t.Fatalf("ordered child bytes = %q", got)
	}
	if got := f.input(t, second.OperationKey); got.InputID != second.InputID || got.State != "in_progress" {
		t.Fatalf("second attempt did not reuse its queued receipt: %+v", got)
	}
}

func TestCoordinatorRejectsStaleDrainAndOwnerBeforePTYBytes(t *testing.T) {
	for _, change := range []string{"stale drain", "owner changed"} {
		t.Run(change, func(t *testing.T) {
			f := newCoordinatorFixture(t)
			f.paintComposer("")
			req := f.request("submit_exec", "exec:exact", "echo fixture")
			f.admitImmediate(t, req)
			turn := f.turn(t)
			switch change {
			case "stale drain":
				f.transport.InvalidateInputDrain()
			case "owner changed":
				observationWriteSQL(t, f.reader, fmt.Sprintf("UPDATE member_runs SET owner_epoch=owner_epoch+1 WHERE run_id=%d", f.run.RunID))
			}
			reply, err := f.coordinator.Advance(turn, f.deadline())
			if f.native.output.bytes != "" || reply != nil && reply.Submission != nil && reply.Submission.Status == "accepted" {
				t.Fatalf("%s advanced input: bytes %q, reply %+v, error %v", change, f.native.output.bytes, reply, err)
			}
			if change == "owner changed" {
				if _, err := f.receive(t, req); err == nil {
					t.Fatal("a displaced run owner admitted a new request")
				}
				return
			}
			f.paintComposer("")
			f.until(t, func() bool { return f.native.output.bytes != "" })
			if f.native.output.bytes != "! echo fixture" || f.input(t, req.OperationKey).State != "in_progress" {
				t.Fatalf("fresh exec offered %q; want exact staged exec bytes and reserved receipt", f.native.output.bytes)
			}
		})
	}
}

func TestCoordinatorDoesNotConfirmRetainedDraftOrRepeatItsWrite(t *testing.T) {
	f := newCoordinatorFixture(t)
	const key, literal = "prompt:retained", "retain this draft"
	f.paintComposer("")
	req := f.request("submit_prompt", key, literal)
	f.admitImmediate(t, req)
	f.until(t, func() bool { return f.native.output.bytes != "" })
	if f.native.output.bytes != literal || f.input(t, key).State != "in_progress" {
		t.Fatalf("staged bytes = %q; want literal only", f.native.output.bytes)
	}
	for range 3 {
		f.advance(t)
	}
	if f.native.output.bytes != literal {
		t.Fatalf("old empty editor authorized Enter: %q", f.native.output.bytes)
	}
	f.paintComposer(literal)
	f.now = f.now.Add(time.Second)
	f.until(t, func() bool { return f.native.output.bytes == literal+"\r" })
	f.paintComposer(literal)
	f.advance(t)
	if state := f.input(t, key).State; state != "in_progress" {
		t.Fatalf("persistent draft produced state %q before verification expiry", state)
	}
	f.now = f.now.Add(2 * time.Second)
	f.until(t, func() bool { return f.input(t, key).State == "uncertain" })
	stored := f.input(t, key)
	if stored.StopCause == nil || *stored.StopCause != "submit_unconfirmed" {
		t.Fatalf("retained draft receipt = %+v; want submit_unconfirmed", stored)
	}
	readback, err := f.receive(t, req)
	if err != nil || readback == nil || readback.Submission == nil || readback.Submission.InputID == nil ||
		*readback.Submission.InputID != stored.InputID || readback.Submission.Status != "uncertain" {
		t.Fatalf("same-key replay = %+v, %v; want the one uncertain receipt", readback, err)
	}
	conflict := req
	conflict.Literal = "different text"
	if _, err := f.receive(t, conflict); err == nil || !strings.Contains(err.Error(), "conflicting input operation key reuse") {
		t.Fatalf("conflicting operation key error = %v", err)
	}
	if got := f.input(t, key); !reflect.DeepEqual(got, stored) || f.native.output.bytes != literal+"\r" {
		t.Fatalf("replay altered receipt or repeated a write: %+v, %q", got, f.native.output.bytes)
	}
}

func TestCoordinatorBlocksFollowingInputUntilPartialReceiptIsReconciled(t *testing.T) {
	f := newCoordinatorFixture(t)
	f.paintComposer("")
	const key, literal = "prompt:partial", "abcdef"
	f.admitImmediate(t, f.request("submit_prompt", key, literal))
	f.native.failPrefix = 3
	f.until(t, func() bool { return f.native.output.bytes != "" })
	f.until(t, func() bool { return f.input(t, key).State == "uncertain" })
	blocked := f.input(t, key)
	if blocked.StopCause == nil || f.native.output.bytes != "abc" {
		t.Fatalf("partial result = %+v, bytes %q; want uncertain receipt and exact prefix", blocked, f.native.output.bytes)
	}
	f.paintComposer("")
	later := f.queue(t, "prompt:later", "following request")
	for range 4 {
		f.advance(t)
	}
	if got := f.input(t, later.OperationKey); got.State != "ready" || f.native.output.bytes != "abc" {
		t.Fatalf("uncertain head did not block later input: %+v, child bytes %q", got, f.native.output.bytes)
	}
	request := f.request("receipt", "", "")
	request.Action, request.InputID, request.ExpectedState = "reconcile", blocked.InputID, "uncertain"
	request.Disposition, request.EvidenceRef = "abandoned_uncertain", "fixture:inspected"
	reply, err := f.receive(t, request)
	if err != nil || reply == nil || reply.Receipt == nil || reply.Receipt.Status != "settled" {
		t.Fatalf("control reconciliation = %+v, %v", reply, err)
	}
	f.until(t, func() bool { return strings.Contains(f.native.output.bytes, "following") })
	if got := f.native.output.bytes; got != "abcfollowing request" {
		t.Fatalf("after settlement child bytes = %q; want prior partial prefix followed by the waiting literal", got)
	}
}

func TestCoordinatorClosesInterruptedBracketedPasteWithinDeadline(t *testing.T) {
	for _, scenario := range []string{"redraw", "deadline after pending cleanup", "owner changed", "human input", "uncertain write"} {
		t.Run(scenario, func(t *testing.T) {
			f := newCoordinatorFixture(t)
			const key, literal = "prompt:interrupted-paste", "abcdef"
			const open, end = "\x1b[200~", "\x1b[201~"
			const frame, prefix = open + literal + end, open + "abc"
			f.occupied = true
			f.paintComposer("")
			f.native.input.queue("\x1b[?2004h")
			queued := f.queue(t, key, literal)
			f.occupied = false

			if scenario == "uncertain write" {
				f.native.failPrefix = len(prefix)
			} else {
				f.native.output.maxWrite = len(prefix)
			}
			f.advance(t)
			f.native.output.maxWrite = 0
			if got := f.native.output.bytes; got != prefix {
				t.Fatalf("interrupted stage accepted %q; want %q", got, prefix)
			}
			wantOffers := []string{frame}
			wantBytes := prefix
			wantCause := broker.StopCause("short_write")
			wantState := broker.InputState("uncertain")
			if scenario == "uncertain write" {
				wantCause = "write_failed"
			} else {
				state := f.coordinator.TurnState()
				if state.DeferredDeadline == nil || f.input(t, key).State != "in_progress" {
					t.Fatalf("partial stage state = %+v, receipt %+v; want original deadline and in-progress receipt", state, f.input(t, key))
				}
				stageDeadline := *state.DeferredDeadline
				f.paintComposer("abc")
				if scenario == "human input" {
					f.outer.queue("x")
					wantBytes += "x"
					wantOffers = append(wantOffers, "x")
					wantCause = "composer_unreadable"
				}
				f.advance(t)
				if scenario != "human input" {
					closing := f.coordinator.TurnState()
					cleanupDeadline := f.now.Add(250 * time.Millisecond)
					if !closing.DeferredClosing || closing.DeferredDeadline == nil || !closing.DeferredDeadline.Equal(cleanupDeadline) || !cleanupDeadline.Before(stageDeadline) {
						t.Fatalf("redraw cleanup state = %+v; want closing deadline %v", closing, cleanupDeadline)
					}
					closeCalls := 0
					closeTurn := CoordinatorTurn{
						Outer: &f.outer,
						Native: struct {
							io.Reader
							io.Writer
						}{&f.native, writerTestSink(func(data []byte) (int, error) {
							closeCalls++
							if string(data) != end {
								t.Fatalf("cleanup offered %q; want closing marker %q", data, end)
							}
							return f.native.Write(data)
						})},
					}
					switch scenario {
					case "owner changed":
						observationWriteSQL(t, f.reader, fmt.Sprintf("UPDATE member_runs SET owner_epoch=owner_epoch+1 WHERE run_id=%d", f.run.RunID))
						before := f.input(t, key)
						if _, err := f.coordinator.Advance(closeTurn, f.deadline()); err == nil || closeCalls != 0 {
							t.Fatalf("displaced owner cleanup: %d native offers, error %v", closeCalls, err)
						}
						if got := f.input(t, key); !reflect.DeepEqual(got, before) || got.State != "in_progress" {
							t.Fatalf("displaced owner changed the reserved receipt: %+v", got)
						}
						wantState = "in_progress"
					case "deadline after pending cleanup":
						f.native.output.blocked = true
						if _, err := f.coordinator.Advance(closeTurn, f.deadline()); err != nil || closeCalls != 1 ||
							!f.coordinator.TurnState().DeferredClosing || f.native.output.bytes != prefix {
							t.Fatalf("pending cleanup: calls %d, bytes %q, state %+v, error %v",
								closeCalls, f.native.output.bytes, f.coordinator.TurnState(), err)
						}
						f.native.output.blocked = false
						f.now = cleanupDeadline
						blocked, err := f.coordinator.DeferredPreflight(f.deadline())
						if err != nil || !blocked || closeCalls != 1 {
							t.Fatalf("expired cleanup preflight = %t, %v; native offers = %d", blocked, err, closeCalls)
						}
					case "redraw":
						if _, err := f.coordinator.Advance(closeTurn, f.deadline()); err != nil || closeCalls != 1 {
							t.Fatalf("cleanup with no ordinary drain: %d native offers, error %v", closeCalls, err)
						}
						wantBytes += end
						wantOffers = append(wantOffers, end)
					}
				}
			}

			if wantState == "uncertain" {
				f.paintComposer(literal)
				f.advance(t)
				f.paintComposer("")
				f.advance(t)
				if f.coordinator.TurnState().DeferredClosing || f.coordinator.CanEnterPreview() {
					t.Fatal("uncertain input did not clear cleanup and fence later Enter")
				}
			}
			got := f.input(t, key)
			if got.InputID != queued.InputID || got.State != wantState ||
				wantState == "uncertain" && (got.StopCause == nil || *got.StopCause != wantCause) {
				t.Fatalf("interrupted receipt = %+v; want ID %d, state %s, and %s when uncertain", got, queued.InputID, wantState, wantCause)
			}
			if f.native.output.bytes != wantBytes || !reflect.DeepEqual(f.native.output.offers, wantOffers) {
				t.Fatalf("native input = %q, offers %q; want %q, offers %q",
					f.native.output.bytes, f.native.output.offers, wantBytes, wantOffers)
			}
		})
	}
}

func TestCoordinatorPermissionAnswerNeedsCurrentTokenAndWritesOnce(t *testing.T) {
	f := newCoordinatorFixture(t)
	const rule = "codex-exec-approval"
	f.native.input.queue("\x1b[?1049h\x1b[2J\x1b[5;1H" + strings.Join([]string{
		"  Would you like to run the following command?",
		"  Environment: workspace-write",
		"  Reason: private fixture",
		"  $ inspect fixture",
		"", "",
		"› 1. Yes, proceed (y)",
		"  2. Yes, and don't ask again",
		"  3. No, and tell Codex what to do differently (esc)",
		"  Press enter to confirm or esc to cancel",
	}, "\r\n") + "\x1b[11;2H")
	turn := f.turn(t)
	view, err := detector.Observe("codex", turn.Observation.View)
	if err != nil || view.RuleID != rule || view.Kind != "permission_request" {
		t.Fatalf("permission fixture observation = %+v, %v", view, err)
	}
	evidence, err := broker.RunEvidence(f.run, rule, turn.Proof.OutputSequence)
	if err != nil {
		t.Fatal(err)
	}
	episode, classification := int64(1), broker.InteractionClass("permission_request")
	event, _, err := broker.PersistTransition(f.conn, f.run.Owner(), broker.ObservedTransition{
		RunID: f.run.RunID, EventSeq: 1, EpisodeSeq: &episode, Kind: "interaction_opened", Classification: &classification,
		ObservedAt: observationWriteStart, EvidenceJSON: evidence,
	}, broker.PersistenceLive)
	if err != nil || event.InteractionID == nil || event.MessageID == nil {
		t.Fatalf("live permission opening = %+v, %v; want a bound inbox event", event, err)
	}
	inspect := f.request("permission_inspect", "", "")
	inspect.EventID, inspect.InteractionID = event.EventID, *event.InteractionID
	inspection, err := f.receive(t, inspect)
	if err != nil || inspection == nil || inspection.Inspection == nil || inspection.Inspection.RequestToken == nil {
		t.Fatalf("permission inspect = %+v, %v; want a current answer token", inspection, err)
	}
	current := *inspection.Inspection.RequestToken
	if len(current) != 64 {
		t.Fatal("permission inspector returned a malformed token")
	}
	invalid := strings.Repeat("0", 64)
	if current == invalid {
		invalid = strings.Repeat("1", 64)
	}
	response := inspect
	response.Kind, response.Decision, response.RequestToken = "permission_respond", new("allow"), invalid
	if reply, err := f.receive(t, response); err == nil && (reply == nil || reply.PermissionResponse == nil ||
		reply.PermissionResponse.Status == "accepted") {
		t.Fatal("incorrect token obtained an eligible answer")
	}
	f.advance(t)
	if f.native.output.bytes != "" {
		t.Fatalf("permission probe or invalid token wrote %q", f.native.output.bytes)
	}
	response.RequestToken = current
	if _, err := f.receive(t, response); err != nil {
		t.Fatal(err)
	}
	f.until(t, func() bool { return f.native.output.bytes != "" })
	if reply, err := f.receive(t, response); err == nil && reply != nil && reply.PermissionResponse != nil && reply.PermissionResponse.Status == "accepted" {
		t.Fatal("repeated permission response produced a second acceptance")
	}
	for range 3 {
		f.advance(t)
	}
	if f.native.output.bytes != "y" {
		t.Fatalf("permission answer bytes = %q; want one Codex allow byte", f.native.output.bytes)
	}
	stmt, _, err := f.reader.Prepare("SELECT count(*) FROM member_input_operations")
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := stmt.Close(); err != nil {
			t.Error(err)
		}
	}()
	if !stmt.Step() || stmt.ColumnInt64(0) != 0 {
		t.Fatalf("permission answer created an ordinary receipt: %v", stmt.Err())
	}
}

type coordinatorNative struct {
	transportTestNative
	failPrefix int
}

func (native *coordinatorNative) Write(data []byte) (int, error) {
	if native.failPrefix == 0 {
		return native.transportTestNative.Write(data)
	}
	n := min(native.failPrefix, len(data))
	native.failPrefix = 0
	native.output.offers = append(native.output.offers, string(data))
	native.output.bytes += string(data[:n])
	return n, io.ErrClosedPipe
}

type coordinatorFixture struct {
	observationWriteFixture
	coordinator *InputCoordinator
	transport   *Transport
	outer       transportTestReader
	native      coordinatorNative
	display     transportTestWriter
	observer    transportTestObserver
	now         time.Time
	occupied    bool
}

func newCoordinatorFixture(t *testing.T) *coordinatorFixture {
	t.Helper()
	dir, err := os.MkdirTemp("/tmp", "cfco-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(dir); err != nil {
			t.Error(err)
		}
	})
	path := filepath.Join(dir, "fleet.db")
	conn := openObservationWriteDB(t, path)
	if err := storage.Initialize(conn); err != nil {
		t.Fatal(err)
	}
	identity, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	binding, err := identity.CanonicalJSON()
	if err != nil {
		t.Fatal(err)
	}
	observationWriteSQL(t, conn, fmt.Sprintf(`
		INSERT INTO fleets(fleet_id,name,created_at) VALUES(1,'fixture',%[1]s);
		INSERT INTO members(member_id,fleet_id,name,status,registered_at) VALUES
			(11,1,'Director','active',%[1]s),(12,1,'Member','active',%[1]s);
		UPDATE fleets SET director_member_id=11 WHERE fleet_id=1;
		INSERT INTO member_placements
		(member_id,backend,mux_session,mux_window_id,mux_window_name,window_ordinal,column_side,mux_pane_id,coding_agent,mux_server)
		VALUES(11,'tmux','fixture','@1','root',0,'left','%%1','codex','/fixture/tmux.sock'),
		      (12,'tmux','fixture','@2','member',1,'left','%%2','codex','/fixture/tmux.sock');
		INSERT INTO member_runs(run_id,member_id,fleet_id,director_member_id,backend,database_identity_json,
			launch_nonce,runtime_path,resolved_mode,status,native_version,owner_epoch,owner_kind,owner_pid,owner_start_identity,cleanup_state)
		VALUES(31,12,1,11,'codex',%[2]s,lower(hex(zeroblob(32))),%[3]s,'approve-for-me','starting','0.177.3',1,'creator',1,'fixture-creator','incomplete');`,
		sqlite3.Quote(observationWriteStart), sqlite3.Quote(string(binding)), sqlite3.Quote(filepath.Join(dir, "private-runtime"))))
	allocated, err := artifact.CreateRunArtifacts(conn, 31, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := allocated.Close(); err != nil {
			t.Error(err)
		}
	})
	observationWriteSQL(t, conn, `UPDATE member_runs SET status='running', owner_epoch=2, owner_kind='runner', runner_pid=owner_pid,
		runner_start_identity=owner_start_identity WHERE run_id=31;`)
	member, err := broker.ActiveMember(conn, 12)
	if err != nil || member.Runtime == nil {
		t.Fatalf("fixture member = %+v, %v; want current run", member, err)
	}
	registry := observationWriteFixture{conn: conn, reader: openObservationWriteDB(t, path), run: member.Runtime.Run}
	f := &coordinatorFixture{observationWriteFixture: registry, now: time.Now()}
	model, err := screen.New(20, 120, nil)
	if err != nil {
		t.Fatal(err)
	}
	now := func() time.Time { return f.now }
	f.transport, err = NewTransport(model, TransportLimits{InputBytes: 65536, DisplayBytes: 65536, BytesPerTick: 65536}, now)
	if err != nil {
		t.Fatal(err)
	}
	f.coordinator, err = NewInputCoordinator(f.conn, CoordinatorOptions{Run: f.run, Placement: member.Placement,
		DatabaseURL: "sqlite:///" + f.run.DatabaseIdentity.CanonicalPath(), Transport: f.transport, Now: now})
	if err != nil {
		t.Fatal(err)
	}
	return f
}

func (f *coordinatorFixture) deadline() time.Time { return f.now.Add(5 * time.Second) }

func (f *coordinatorFixture) request(kind, key, literal string) control.InputRequest {
	return control.InputRequest{Kind: kind, OperationKey: key, Literal: literal,
		Identity: artifact.ControlIdentityFromRun(f.run), ExpiresAtMonoNS: 6_000_000_000}
}

func (f *coordinatorFixture) receive(t *testing.T, request control.InputRequest) (*control.InputReply, error) {
	t.Helper()
	turn := f.turn(t)
	return f.coordinator.Receive(request, turn.Observation, f.deadline())
}

func (f *coordinatorFixture) queue(t *testing.T, key, literal string) broker.InputOperation {
	t.Helper()
	reply, err := f.receive(t, f.request("submit_prompt", key, literal))
	if err != nil || reply == nil || reply.Submission == nil || reply.Submission.Status != "queued" || reply.Submission.InputID == nil {
		t.Fatalf("deferred request = %+v, %v; want queued receipt", reply, err)
	}
	row := f.input(t, key)
	if row.InputID != *reply.Submission.InputID || row.State != "ready" || row.DeferredAt == nil {
		t.Fatalf("queued reply does not match durable receipt: %+v", row)
	}
	return row
}

func (f *coordinatorFixture) input(t *testing.T, key string) broker.InputOperation {
	t.Helper()
	row, err := broker.FindInput(f.reader, f.run.RunID, key)
	if err != nil || row == nil {
		t.Fatalf("durable receipt for %q = %+v, %v", key, row, err)
	}
	return *row
}

func (f *coordinatorFixture) admitImmediate(t *testing.T, request control.InputRequest) {
	t.Helper()
	if reply, err := f.receive(t, request); err != nil || reply != nil || f.native.output.bytes != "" {
		t.Fatalf("admission = %+v, %v; want a pending attempt and zero child bytes", reply, err)
	}
}

func (f *coordinatorFixture) paintComposer(literal string) {
	const cols = 120
	text := literal
	if literal == "" {
		text = "\x1b[2mAsk Codex\x1b[0m"
	}
	border := strings.Repeat("─", cols)
	f.native.input.queue(fmt.Sprintf("\x1b[?1049h\x1b[2J\x1b[17;1H%s\r\n\x1b[1m›\x1b[0m %s\r\n%s\r\n  GPT-6\x1b[18;%dH",
		border, text, border, len([]rune(literal))+3))
}

func (f *coordinatorFixture) turn(t *testing.T) CoordinatorTurn {
	t.Helper()
	drain, err := f.transport.QuiesceForInput(&f.outer, &f.native, &f.display, &f.observer, f.deadline())
	if err != nil || drain.Proof == nil {
		t.Fatalf("fixture transport drain = %+v, %v; want verified proof", drain, err)
	}
	view := f.transport.Snapshot().Screen
	return CoordinatorTurn{Proof: drain.Proof, Outer: &f.outer, Native: &f.native,
		Observation: CoordinatorObservation{PreviewOccupied: f.occupied,
			View: detector.View{Screen: view, PaintedCols: view.Cols, CursorKnown: true, AlternateScreenKnown: true}}}
}

func (f *coordinatorFixture) advance(t *testing.T) {
	t.Helper()
	f.now = f.now.Add(50 * time.Millisecond)
	if _, err := f.coordinator.Advance(f.turn(t), f.deadline()); err != nil && !strings.Contains(err.Error(), io.ErrClosedPipe.Error()) {
		t.Fatal(err)
	}
}

func (f *coordinatorFixture) until(t *testing.T, predicate func() bool) {
	t.Helper()
	for range 16 {
		if predicate() {
			return
		}
		f.advance(t)
	}
	if !predicate() {
		t.Fatalf("no expected coordinator progress after 16 turns; child received %q", f.native.output.bytes)
	}
}
