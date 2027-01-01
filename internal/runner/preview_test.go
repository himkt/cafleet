package runner

import (
	"bytes"
	"errors"
	"fmt"
	"io"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/backend"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/detector"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/himkt/cafleet/internal/screen"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

func TestPreviewStagesExactMemberAndDirectorEnvelopesBeforeSeparateEnter(t *testing.T) {
	for _, tc := range []struct {
		source      string
		framing     backend.LiteralFraming
		open, close string
	}{
		{"member", "plain", "", ""},
		{"director", "bracketed_paste", "\x1b[200~", "\x1b[201~"},
	} {
		t.Run(tc.source, func(t *testing.T) {
			f := newRunnerPreviewFixture(t, tc.source, tc.framing)
			const body = "hello 日本語"
			head := f.queue(t, body)
			next := f.queue(t, "next notification")
			literal := previewTestEnvelope(head) + "body: " + body
			want := tc.open + literal + tc.close
			var child bytes.Buffer
			writer := f.writer(t, &child, head.MessageID)
			f.step(t, f.observation(t, 1, ""), writer)
			if child.String() != want {
				t.Fatalf("staged child bytes = %q; want %q", child.String(), want)
			}
			f.requireMessage(t, head.MessageID, "sent", false)
			f.requireMessage(t, next.MessageID, "queued", false)
			f.step(t, f.observation(t, 1, literal), writer)
			if child.String() != want {
				t.Fatalf("stale paint authorized Enter: %q", child.Bytes())
			}
			blocked := f.observation(t, 2, literal)
			blocked.AllowEnter = false
			f.step(t, blocked, writer)
			if child.String() != want {
				t.Fatalf("unavailable Enter wrote bytes: %q", child.Bytes())
			}
			f.step(t, f.observation(t, 3, literal), writer)
			f.step(t, f.observation(t, 4, literal), writer)
			if child.String() != want+"\r" {
				t.Fatalf("child bytes = %q; want one Enter after the recorded exact draft", child.Bytes())
			}
			f.requireMessage(t, next.MessageID, "queued", false)
		})
	}
}

func TestPreviewUsesFetchForUnsuitableBodiesAndBoundEvents(t *testing.T) {
	for _, tc := range []struct {
		name, source, body string
		bound              bool
	}{
		{"multiline", "member", "first\nsecond", false},
		{"trailing whitespace", "member", "preserve this trailing space ", false},
		{"oversize ordinary text", "member", strings.Repeat("é", 513), false},
		{"verified event", "director", "", true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newRunnerPreviewFixture(t, tc.source, "plain")
			var head broker.Message
			if tc.bound {
				head = f.queueEvent(t)
			} else {
				head = f.queue(t, tc.body)
			}
			var child bytes.Buffer
			f.step(t, f.observation(t, 1, ""), f.writer(t, &child, head.MessageID))
			want := previewTestEnvelope(head) + "fetch"
			if child.String() != want {
				t.Fatalf("child bytes = %q; want %q", child.String(), want)
			}
			if got, err := broker.GetMessage(f.peer, head.MessageID); err != nil || got.Text != head.Text || got.StatusState != "sent" {
				t.Fatalf("durable message = %+v, %v; want original text and sent state", got, err)
			}
		})
	}
}

func TestPreviewLeavesQueuedHeadUnwrittenWhenEditorOrEventIsUnverified(t *testing.T) {
	for _, reason := range []string{"operator draft", "not quiescent", "paste disabled", "bad association", "changed binding"} {
		t.Run(reason, func(t *testing.T) {
			f := newRunnerPreviewFixture(t, "director", "bracketed_paste")
			var head broker.Message
			if reason == "bad association" {
				head = f.queueEvent(t)
				previewTestExec(t, f.peer, fmt.Sprintf("UPDATE messages SET text='tampered' WHERE message_id=%d", head.MessageID))
			} else {
				head = f.queue(t, "head")
			}
			next := f.queue(t, "next")
			obs := f.observation(t, 1, "")
			switch reason {
			case "operator draft":
				obs = f.observation(t, 1, "operator draft")
			case "not quiescent":
				obs.Quiescent = false
			case "paste disabled":
				obs.View.Screen.BracketedPaste = false
			case "changed binding":
				previewTestExec(t, f.peer, fmt.Sprintf("UPDATE member_placements SET mux_window_name='other' WHERE member_id=%d", f.options.RecipientID))
			}
			var child bytes.Buffer
			f.step(t, obs, f.writer(t, &child, head.MessageID))
			if child.Len() != 0 {
				t.Fatalf("blocked preview wrote %q", child.Bytes())
			}
			f.requireMessage(t, head.MessageID, "queued", false)
			f.requireMessage(t, next.MessageID, "queued", false)
		})
	}
}

func TestPreviewManualSubmitDuringAccountingWaitsForCommitAndNewerClear(t *testing.T) {
	f := newRunnerPreviewFixture(t, "member", "plain")
	head := f.queue(t, "first")
	next := f.queue(t, "later")
	previewRetireTestUnaccounted(t, f, head)
	f.preview.ObserveManualSubmit(2)
	var child bytes.Buffer
	writer := f.writer(t, &child, next.MessageID)
	f.step(t, f.observation(t, 2, ""), writer)
	f.requireMessage(t, head.MessageID, "sent", false)
	f.step(t, f.observation(t, 2, ""), writer)
	if child.Len() != 0 {
		t.Fatalf("wrote %q before a new clear observation", child.String())
	}
	f.step(t, f.observation(t, 3, ""), writer)
	if got := child.String(); got != previewTestEnvelope(next)+"body: later" {
		t.Fatalf("writes after manual submission = %q", got)
	}
}

func TestPreviewAccountingFailureFencesEnterAndFollowingMessages(t *testing.T) {
	f := newRunnerPreviewFixture(t, "member", "plain")
	head := f.queue(t, "first")
	next := f.queue(t, "later")
	previewTestExec(t, f.conn, `CREATE TEMP TRIGGER refuse_preview BEFORE UPDATE OF status_state ON messages
		WHEN NEW.status_state='sent' BEGIN SELECT RAISE(ABORT, 'fixture accounting refusal'); END;`)
	literal := previewTestEnvelope(head) + "body: first"
	var child bytes.Buffer
	writer := f.writer(t, &child, head.MessageID)
	report, err := f.preview.Step(f.observation(t, 1, ""), f.deadline(), writer)
	if err == nil && report.Reason != "storage_unavailable" || err != nil && !strings.Contains(err.Error(), "fixture accounting refusal") {
		t.Fatalf("accounting refusal = %+v, %v; want the fenced storage outcome", report, err)
	}
	if child.String() != literal {
		t.Fatalf("failed accounting did not preserve the exact accepted bytes: %q", child.Bytes())
	}
	previewTestExec(t, f.conn, "DROP TRIGGER refuse_preview")
	f.step(t, f.observation(t, 2, literal), writer)
	f.step(t, f.observation(t, 3, ""), writer)
	if child.String() != literal {
		t.Fatalf("fenced controller wrote additional bytes: %q", child.Bytes())
	}
	f.requireMessage(t, head.MessageID, "queued", true)
	f.requireMessage(t, next.MessageID, "queued", false)
}

func TestPreviewClosesInterruptedPasteWithoutEnter(t *testing.T) {
	f := newRunnerPreviewFixture(t, "member", "bracketed_paste")
	head := f.queue(t, "message body")
	literal := previewTestEnvelope(head) + "body: message body"
	const open, close = "\x1b[200~", "\x1b[201~"
	prefix := open + literal[:20]
	var child bytes.Buffer

	wire := transportTestNew(t, transportTestLimits())
	wire.now, wire.until = f.now, f.deadline()
	native := NewNativeWriter(wire.transport)
	stageProof := transportTestProof(t, wire)
	bindWriter := func(proof *DrainedInput, sink writerTestSink) PreviewWriter {
		return func(data []byte, deadline time.Time) (int, error) {
			if f.conn.GetAutocommit() {
				t.Fatal("native preview offer requires the guarded SQLite transaction")
			}
			if !deadline.Equal(wire.until) {
				t.Fatalf("native preview deadline = %v; want %v", deadline, wire.until)
			}
			writerTestReady(t, native, wire, proof)
			result, err := native.WritePreview(proof, sink, data, deadline)
			return result.Bytes, err
		}
	}
	stage := bindWriter(stageProof, func(data []byte) (int, error) {
		if string(data) != open+literal+close {
			t.Fatalf("first paste attempt = %q", data)
		}
		n, _ := child.WriteString(prefix)
		return n, io.ErrShortWrite
	})
	f.preview.options.PreparePasteCleanup = func(deadline time.Time) (PreviewWriter, error) {
		if !f.conn.GetAutocommit() {
			t.Fatal("cleanup proof acquisition requires an idle SQLite connection")
		}
		if child.String() != prefix {
			t.Fatalf("child bytes before cleanup preparation = %q; want %q", child.Bytes(), prefix)
		}
		writerTestRefused(t, wire.transport.ValidateInputProof(stageProof, deadline))
		drain, err := wire.transport.QuiesceForPreviewContinuation(&wire.outer, &wire.native, &wire.display, &wire.observer, deadline)
		if err != nil || drain.Proof == nil || drain.Proof == stageProof || drain.Blocker != "" {
			t.Fatalf("cleanup drain = %+v, %v; want a fresh unblocked proof", drain, err)
		}
		return bindWriter(drain.Proof, func(data []byte) (int, error) {
			if string(data) != close {
				t.Fatalf("interrupted paste cleanup = %q; want closing marker", data)
			}
			return child.Write(data)
		}), nil
	}
	if _, err := f.preview.Step(f.observation(t, 1, ""), f.deadline(), stage); !errors.Is(err, io.ErrShortWrite) {
		t.Fatalf("interrupted paste error = %v; want %v", err, io.ErrShortWrite)
	}
	if child.String() != prefix+close {
		t.Fatalf("partial paste bytes = %q; want only accepted prefix and closing marker", child.Bytes())
	}
	f.requireMessage(t, head.MessageID, "uncertain", false)
	f.step(t, f.observation(t, 2, literal), func(data []byte, _ time.Time) (int, error) {
		t.Fatalf("uncertain notification attempted another offer: %q", data)
		return 0, nil
	})
}

const previewTestStamp = "2026-01-01T00:00:00.000000+00:00"

type runnerPreviewFixture struct {
	conn, peer *sqlite3.Conn
	preview    *Preview
	options    PreviewOptions
	run        broker.RunRecord
	sender     int64
	now        time.Time
}

func newRunnerPreviewFixture(t *testing.T, source string, framing backend.LiteralFraming) *runnerPreviewFixture {
	t.Helper()
	path := filepath.Join(t.TempDir(), "fixture.db")
	if _, err := storage.Prepare(path); err != nil {
		t.Fatal(err)
	}
	conn := previewTestOpen(t, path)
	placement := broker.Placement{Backend: "tmux", MuxSession: "preview-fixture", MuxServer: "/fixture/tmux.sock", CodingAgent: "codex",
		MuxWindowID: new("@1"), MuxWindowName: new("fixture"), MuxPaneID: new("%1"), ColumnSide: "left"}
	fleet, err := broker.RegisterFleet(conn, "preview fixture", func(*sqlite3.Conn, int64) (broker.Placement, error) { return placement, nil })
	if err != nil {
		t.Fatal(err)
	}
	placement.MuxPaneID = new("%2")
	worker, root, err := broker.RegisterMemberRows(conn, fleet.FleetID, "worker", "", placement)
	if err != nil {
		t.Fatal(err)
	}
	identity, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	database, err := identity.CanonicalJSON()
	if err != nil {
		t.Fatal(err)
	}
	run, err := broker.InsertRun(conn, broker.NewRun{MemberID: worker.MemberID, FleetID: fleet.FleetID, DirectorMemberID: root,
		Backend: "codex", DatabaseIdentityJSON: string(database), LaunchNonce: strings.Repeat("a", 64), RuntimePath: filepath.Join(t.TempDir(), "run"),
		ResolvedMode: "approve-for-me", OwnerPID: 101, OwnerStartIdentity: "fixture-creator", NativeVersion: new("0.177.3")})
	if err != nil {
		t.Fatal(err)
	}
	previewTestExec(t, conn, fmt.Sprintf(`UPDATE member_runs SET status='running', owner_kind='runner', owner_epoch=2,
		owner_pid=102, owner_start_identity='fixture-runner', runner_pid=102, runner_start_identity='fixture-runner' WHERE run_id=%d`, run.RunID))
	run, err = broker.GetRun(conn, run.RunID)
	if err != nil {
		t.Fatal(err)
	}
	sender, recipient := root, worker.MemberID
	if source == "director" {
		sender, recipient = worker.MemberID, root
	}
	current, err := broker.ActiveMember(conn, recipient)
	if err != nil {
		t.Fatal(err)
	}
	f := &runnerPreviewFixture{conn: conn, peer: previewTestOpen(t, path), run: run, sender: sender, now: time.Now()}
	f.options = PreviewOptions{RecipientID: recipient, Source: source, Backend: backend.Codex, Framing: framing,
		DatabaseURL: "sqlite:///" + path, Placement: current.Placement, Now: func() time.Time { return f.now },
		Validate: func(tx *sqlite3.Conn) (bool, error) {
			if source == "member" {
				if _, err := broker.ValidateOwner(tx, run.Owner()); err != nil {
					return false, err
				}
			}
			member, err := broker.GetMember(tx, recipient, fleet.FleetID)
			return member != nil && member.Kind == current.Kind && reflect.DeepEqual(member.Placement, current.Placement), err
		}}
	f.preview, err = NewPreview(conn, f.options)
	if err != nil {
		t.Fatal(err)
	}
	return f
}

func (f *runnerPreviewFixture) deadline() time.Time { return f.now.Add(3 * time.Second) }

func (f *runnerPreviewFixture) queue(t *testing.T, body string) broker.Message {
	t.Helper()
	msg, err := broker.SendMessage(f.conn, f.sender, f.options.RecipientID, body)
	if err != nil {
		t.Fatal(err)
	}
	return msg
}

func (f *runnerPreviewFixture) queueEvent(t *testing.T) broker.Message {
	t.Helper()
	evidence, err := broker.RunEvidence(f.run, "runner-lifecycle", 1)
	if err != nil {
		t.Fatal(err)
	}
	event, _, err := broker.PersistTransition(f.conn, f.run.Owner(), broker.ObservedTransition{
		RunID: f.run.RunID, EventSeq: 1, Kind: "runner_degraded", ObservedAt: previewTestStamp, EvidenceJSON: evidence,
		CauseJSON: []byte(`{"kind":"observer_error"}`),
	}, broker.PersistenceLive)
	if err != nil || event.MessageID == nil {
		t.Fatalf("bound event = %+v, %v; want a Director inbox event", event, err)
	}
	msg, err := broker.GetMessage(f.conn, *event.MessageID)
	if err != nil {
		t.Fatal(err)
	}
	return msg
}

func (f *runnerPreviewFixture) observation(t *testing.T, seq uint64, literal string) PreviewObservation {
	t.Helper()
	const rows, cols = 20, 120
	model, err := screen.New(rows, cols, nil)
	if err != nil {
		t.Fatal(err)
	}
	shown := literal
	if shown == "" {
		shown = "\x1b[2mAsk Codex\x1b[0m"
	}
	border := strings.Repeat("─", cols)
	paint := fmt.Appendf(nil, "\x1b[?1049h\x1b[2J\x1b[17;1H%s\r\n\x1b[1m›\x1b[0m %s\r\n%s\r\n  GPT-6\x1b[18;%dH",
		border, shown, border, len([]rune(literal))+3)
	if f.options.Framing == "bracketed_paste" {
		paint = append(paint, "\x1b[?2004h"...)
	}
	if n := model.FeedObserved(paint, nil); n != len(paint) {
		t.Fatalf("fixture painted %d of %d bytes", n, len(paint))
	}
	return PreviewObservation{View: detector.View{Screen: model.Snapshot(), PaintedCols: cols, CursorKnown: true, AlternateScreenKnown: true},
		ScreenSeq: seq, Quiescent: true, AllowStage: true, AllowEnter: true}
}

func (f *runnerPreviewFixture) step(t *testing.T, obs PreviewObservation, writer PreviewWriter) {
	t.Helper()
	if _, err := f.preview.Step(obs, f.deadline(), writer); err != nil {
		t.Fatal(err)
	}
}

func (f *runnerPreviewFixture) writer(t *testing.T, child *bytes.Buffer, id int64) PreviewWriter {
	t.Helper()
	return func(data []byte, deadline time.Time) (int, error) {
		if !deadline.Equal(f.deadline()) {
			t.Fatalf("write deadline = %v; want the original turn deadline %v", deadline, f.deadline())
		}
		p := f.options.Placement
		lock, err := panelock.TryAcquirePane(f.options.DatabaseURL, panelock.Target{Backend: p.Backend, MuxSession: p.MuxSession, MuxPaneID: p.MuxPaneID})
		if err != nil {
			t.Fatal(err)
		}
		if lock != nil {
			if err := lock.Close(); err != nil {
				t.Error(err)
			}
			t.Fatal("child write began without the owned pane lock")
		}
		if bytes.Equal(data, []byte{'\r'}) {
			f.requireMessage(t, id, "sent", false)
		} else {
			f.requireMessage(t, id, "queued", true)
		}
		return child.Write(data)
	}
}

func (f *runnerPreviewFixture) requireMessage(t *testing.T, id int64, wantState string, wantReserved bool) {
	t.Helper()
	stmt, _, err := f.peer.Prepare("SELECT status_state, preview_reserved_at FROM messages WHERE message_id=?1")
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := stmt.Close(); err != nil {
			t.Error(err)
		}
	}()
	if err := stmt.BindInt64(1, id); err != nil {
		t.Fatal(err)
	}
	if !stmt.Step() {
		t.Fatalf("read message %d: %v", id, stmt.Err())
	}
	state, reservation, kind := stmt.ColumnText(0), stmt.ColumnText(1), stmt.ColumnType(1)
	if state != wantState || wantReserved && (kind != sqlite3.TEXT || reservation == "") || !wantReserved && kind != sqlite3.NULL {
		t.Fatalf("message %d = %q, reservation %q; want %q, reserved=%t", id, state, reservation, wantState, wantReserved)
	}
}

func previewTestEnvelope(msg broker.Message) string {
	return fmt.Sprintf("[cafleet #%d from #%d] resume your work if something was running | ", msg.MessageID, msg.FromMemberID)
}

func previewTestOpen(t *testing.T, path string) *sqlite3.Conn {
	t.Helper()
	conn, err := storage.Invocation(path, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := conn.Close(); err != nil {
			t.Error(err)
		}
	})
	return conn
}

func previewTestExec(t *testing.T, conn *sqlite3.Conn, sql string) {
	t.Helper()
	if err := conn.Exec(sql); err != nil {
		t.Fatalf("preview fixture SQL: %v", err)
	}
}
