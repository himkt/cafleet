//go:build darwin || linux

package director

import (
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/detector"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/runner"
	"github.com/himkt/cafleet/internal/screen"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

func TestDirectorRelayAttachesAfterFreshObservationAndCommitsBeforeEnter(t *testing.T) {
	conn, attachment := newRelayTestRegistry(t)
	first := relayTestSend(t, conn, "first")
	second := relayTestSend(t, conn, "second")
	literal := relayTestLiteral(first)
	stage := "\x1b[200~" + literal + "\x1b[201~"
	start := time.Now()
	stale := relayTestObservation(t, 1, "")
	stale.Current = false
	empty := relayTestObservation(t, 2, "")
	matching := relayTestObservation(t, 3, literal)
	fixture := &relayTestHost{}
	fixture.ticks = []func() RelayTick{
		func() RelayTick { return RelayTick{Now: start, Observation: stale, Attachment: attachment} },
		func() RelayTick {
			relayTestSessionCount(t, conn, "0")
			relayTestMessageState(t, conn, first.MessageID, "queued")
			return RelayTick{Now: start.Add(20 * time.Millisecond), Observation: empty, Attachment: attachment}
		},
		func() RelayTick {
			relayTestSessionCount(t, conn, "1")
			relayTestBind(t, conn, attachment.Native.PID)
			return RelayTick{Now: start.Add(250 * time.Millisecond), Observation: empty}
		},
		func() RelayTick {
			relayTestMessageState(t, conn, first.MessageID, "sent")
			relayTestMessageState(t, conn, second.MessageID, "queued")
			if got := sessionTestScalar(t, conn, "SELECT coalesce(rows || 'x' || columns,'') FROM director_sessions"); got != "26x180" {
				t.Fatalf("persisted Director geometry = %q, want fresh 26x180 screen", got)
			}
			return RelayTick{Now: start.Add(350 * time.Millisecond), Observation: matching, ResizePending: true}
		},
		func() RelayTick {
			if got := strings.Join(fixture.writes, ""); got != stage {
				t.Fatalf("child bytes while resize is pending = %q, want only %q", got, stage)
			}
			return RelayTick{Now: start.Add(450 * time.Millisecond), Observation: relayTestObservation(t, 4, literal)}
		},
		func() RelayTick {
			return RelayTick{Now: start.Add(550 * time.Millisecond), Observation: relayTestObservation(t, 5, ""),
				NativeExit: &lifecycle.ChildExit{Kind: lifecycle.ChildExitCode, Value: 23}, OuterEOF: true}
		},
	}
	fixture.onWrite = func(data []byte) {
		if strings.ContainsRune(string(data), '\r') {
			relayTestMessageState(t, conn, first.MessageID, "sent")
		}
	}
	if status, err := RunRelay(fixture); err != nil || status != 23 {
		t.Fatalf("relay exit = %d, %v; want child status 23 despite simultaneous EOF", status, err)
	}
	if got := strings.Join(fixture.writes, ""); got != stage+"\r" {
		t.Fatalf("child writes = %q; want one framed notification and one separate Enter", fixture.writes)
	}
	if len(fixture.diagnostics) != 1 || !strings.Contains(fixture.diagnostics[0], "fleet create requires an interactive chat editor") {
		t.Fatalf("stale attachment diagnostic = %q", fixture.diagnostics)
	}
	if !slices.Equal(fixture.cleanup, []string{"drain", "shutdown", "restore"}) || !fixture.drainUntil.Equal(start.Add(800*time.Millisecond)) {
		t.Fatalf("exit cleanup = %q; drain budget ends at %v", fixture.cleanup, fixture.drainUntil)
	}
	relayTestSessionCount(t, conn, "0")
	relayTestMessageState(t, conn, first.MessageID, "sent")
	relayTestMessageState(t, conn, second.MessageID, "queued")
}

type shortRelayHost struct{ relayTestHost }

func (host *shortRelayHost) WriteChild(data []byte) (int, error) {
	if len(host.writes) == 0 {
		host.writes = append(host.writes, string(data[:10]))
		return 10, io.ErrShortWrite
	}
	return host.relayTestHost.WriteChild(data)
}

func TestDirectorRelayRetriesUncertainSampleAfterPartialWrite(t *testing.T) {
	conn, attachment := newRelayTestRegistry(t)
	head := relayTestSend(t, conn, "partial notification")
	empty := relayTestObservation(t, 1, "")
	host := &shortRelayHost{}
	relay := relayState{host: host, now: time.Now()}
	if err := relay.attach(RelayTick{Now: relay.now, Observation: empty, Attachment: attachment}); err != nil {
		t.Fatal(err)
	}
	defer relay.cleanup()
	relayTestBind(t, conn, attachment.Native.PID)
	sessionTestExec(t, conn, `CREATE TEMP TRIGGER reject_sample BEFORE UPDATE ON director_sessions
		WHEN NEW.last_uncertain_message_id IS NOT NULL BEGIN SELECT RAISE(ABORT,'delayed sample'); END`)
	relay.now = time.Now()
	relay.advance(RelayTick{Now: relay.now, Observation: empty})
	relayTestMessageState(t, conn, head.MessageID, "uncertain")
	const sample = "SELECT coalesce(last_uncertain_message_id || '@' || last_uncertain_at,'') FROM director_sessions"
	if got := sessionTestScalar(t, conn, sample); got != "" {
		t.Fatalf("rejected sample = %q", got)
	}
	sessionTestExec(t, conn, "DROP TRIGGER reject_sample")
	relay.now = relay.now.Add(time.Second)
	want := fmt.Sprintf("%d@%s", head.MessageID, relay.now.UTC().Format("2006-01-02T15:04:05.000000+00:00"))
	for seq := uint64(2); seq <= 3; seq++ {
		relay.advance(RelayTick{Now: relay.now, Observation: relayTestObservation(t, seq, "")})
		if got := sessionTestScalar(t, conn, sample); got != want {
			t.Fatalf("sample after retry = %q, want %q", got, want)
		}
		relay.now = relay.now.Add(time.Second)
	}
}

func TestDirectorRelayDoesNotSubmitAfterManualEditorInput(t *testing.T) {
	conn, attachment := newRelayTestRegistry(t)
	msg := relayTestSend(t, conn, "manual input wins")
	literal := relayTestLiteral(msg)
	start := time.Now()
	empty := relayTestObservation(t, 1, "")
	fixture := &relayTestHost{ticks: []func() RelayTick{
		func() RelayTick { return RelayTick{Now: start, Observation: empty, Attachment: attachment} },
		func() RelayTick {
			relayTestBind(t, conn, attachment.Native.PID)
			return RelayTick{Now: start.Add(250 * time.Millisecond), Observation: empty}
		},
		func() RelayTick {
			return RelayTick{Now: start.Add(350 * time.Millisecond), Observation: relayTestObservation(t, 2, literal), EditorInput: true}
		},
		func() RelayTick {
			return RelayTick{Now: start.Add(450 * time.Millisecond), Observation: relayTestObservation(t, 3, literal)}
		},
		func() RelayTick { return RelayTick{Now: start.Add(time.Second), Terminating: true} },
	}}
	if status, err := RunRelay(fixture); err != nil || status != 1 {
		t.Fatalf("stopped relay = %d, %v; want status 1 without native exit", status, err)
	}
	if got := strings.Join(fixture.writes, ""); got != "\x1b[200~"+literal+"\x1b[201~" {
		t.Fatalf("manual input must disarm Enter without replaying the literal: %q", fixture.writes)
	}
	relayTestSessionCount(t, conn, "0")
	relayTestMessageState(t, conn, msg.MessageID, "sent")
}

func TestDirectorRelayOuterEOFRetiresOnlyReservedHeadAndRemovesSession(t *testing.T) {
	conn, attachment := newRelayTestRegistry(t)
	reserved := relayTestSend(t, conn, "outstanding reservation")
	following := relayTestSend(t, conn, "leave this queued")
	start := time.Now()
	const reservation = "2026-12-19T12:00:00.000000+00:00"
	fixture := &relayTestHost{ticks: []func() RelayTick{
		func() RelayTick {
			return RelayTick{Now: start, Observation: relayTestObservation(t, 1, ""), Attachment: attachment}
		},
		func() RelayTick {
			relayTestBind(t, conn, attachment.Native.PID)
			sessionTestExec(t, conn, fmt.Sprintf("UPDATE messages SET preview_reserved_at=%s WHERE message_id=%d", sqlite3.Quote(reservation), reserved.MessageID))
			return RelayTick{Now: start.Add(time.Second), OuterEOF: true, Observation: relayTestObservation(t, 2, "")}
		},
	}}
	if status, err := RunRelay(fixture); err != nil || status != 1 {
		t.Fatalf("outer EOF = %d, %v; want status 1 without native exit", status, err)
	}
	if len(fixture.writes) != 0 || !slices.Equal(fixture.cleanup, []string{"shutdown", "restore"}) {
		t.Fatalf("outer EOF wrote child bytes %q or skipped cleanup %q", fixture.writes, fixture.cleanup)
	}
	relayTestSessionCount(t, conn, "0")
	msg, err := broker.GetMessage(conn, reserved.MessageID)
	if err != nil || msg.StatusState != "uncertain" || msg.StatusTimestamp != reservation {
		t.Fatalf("reserved head = %+v, %v; want uncertain at %s", msg, err, reservation)
	}
	relayTestMessageState(t, conn, following.MessageID, "queued")
	if got := sessionTestScalar(t, conn, "SELECT count(*) FROM messages WHERE preview_reserved_at IS NOT NULL"); got != "0" {
		t.Fatalf("session teardown retained %s reservations", got)
	}
	if got := sessionTestScalar(t, conn, "SELECT count(*) FROM fleets WHERE deleted_at IS NULL"); got != "1" {
		t.Fatalf("session teardown changed fleet history: %s live fleet rows", got)
	}
}

func TestDirectorRelayRetiresAttemptedPreviewWithCurrentBinding(t *testing.T) {
	for _, tc := range []struct {
		name, reason  string
		accountingErr sqlite3.ErrorCode
		changeBinding bool
	}{
		{name: "pending", reason: "accounting_pending", accountingErr: sqlite3.BUSY},
		{name: "fenced", reason: "fenced", accountingErr: sqlite3.CONSTRAINT},
		{name: "binding changed", reason: "accounting_pending", accountingErr: sqlite3.BUSY, changeBinding: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			conn, attachment := newRelayTestRegistry(t)
			peer := sessionTestOpen(t, attachment.Database.CanonicalPath())
			head := relayTestSend(t, conn, "attempted notification")
			next := relayTestSend(t, conn, "following notification")
			if err := conn.CreateFunction("fixture_accounting_failure", 0, 0, func(ctx sqlite3.Context, _ ...sqlite3.Value) {
				ctx.ResultError(tc.accountingErr)
			}); err != nil {
				t.Fatal(err)
			}
			sessionTestExec(t, conn, "CREATE TEMP TRIGGER refuse_sent_preview BEFORE UPDATE OF status_state ON messages "+
				"WHEN NEW.status_state='sent' BEGIN SELECT fixture_accounting_failure(); END")

			host := &relayTestHost{}
			empty := relayTestObservation(t, 1, "")
			start := time.Now()
			relay := relayState{host: host, now: start}
			if err := relay.attach(RelayTick{Now: start, Observation: empty, Attachment: attachment}); err != nil {
				t.Fatal(err)
			}
			relayTestBind(t, peer, attachment.Native.PID)
			binding, err := relay.session.Binding(conn)
			if err != nil || binding == nil {
				t.Fatalf("Director binding = %+v, %v", binding, err)
			}
			relay.binding = binding

			var reserved, attempted time.Time
			const stamp = "2006-01-02T15:04:05.000000+00:00"
			reservationSQL := fmt.Sprintf("SELECT coalesce(preview_reserved_at,'') FROM messages WHERE message_id=%d", head.MessageID)
			clock := func() time.Time {
				if sessionTestScalar(t, peer, reservationSQL) == "" {
					return reserved
				}
				return attempted
			}
			relay.preview, err = runner.NewPreview(conn, runner.PreviewOptions{
				RecipientID: binding.DirectorID, Source: "director", Backend: relay.agent, Framing: "bracketed_paste",
				DatabaseURL: "sqlite:///" + attachment.Database.CanonicalPath(), Placement: binding.Placement,
				Now: clock,
				Validate: func(tx *sqlite3.Conn) (bool, error) {
					current, err := relay.session.Binding(tx)
					return reflect.DeepEqual(current, binding), err
				},
			})
			if err != nil {
				t.Fatal(err)
			}
			stage := RelayTick{Now: time.Now(), Observation: empty}
			relay.now = stage.Now
			reserved, attempted = stage.Now, stage.Now.Add(10*time.Millisecond)
			relay.advance(stage)
			frame := "\x1b[200~" + relayTestLiteral(head) + "\x1b[201~"
			if relay.delivery.Reason != tc.reason || relay.delivery.MessageID == nil ||
				*relay.delivery.MessageID != head.MessageID || !slices.Equal(host.writes, []string{frame}) {
				t.Fatalf("delivery after staging = %+v, child offers %q; want %s and one framed notification",
					relay.delivery, host.writes, tc.reason)
			}
			relayTestMessageState(t, peer, head.MessageID, "queued")
			if got := sessionTestScalar(t, peer, reservationSQL); got != reserved.UTC().Format(stamp) {
				t.Fatalf("durable reservation = %q; want %s", got, reserved.UTC().Format(stamp))
			}

			wantTime := attempted
			if tc.changeBinding {
				sessionTestExec(t, peer, fmt.Sprintf("UPDATE member_placements SET mux_window_name='renamed' WHERE member_id=%d", binding.DirectorID))
				fresh, err := relay.session.Binding(peer)
				if err != nil || fresh == nil || reflect.DeepEqual(fresh, binding) {
					t.Fatalf("replacement binding = %+v, %v; want changed placement on the same session", fresh, err)
				}
				wantTime = reserved
			}
			relay.cleanup()
			relayTestSessionCount(t, peer, "0")
			got, err := broker.GetMessage(peer, head.MessageID)
			if err != nil || got.StatusState != "uncertain" || got.StatusTimestamp != wantTime.UTC().Format(stamp) {
				t.Fatalf("retired head = %+v, %v; want uncertain at %s", got, err, wantTime.UTC().Format(stamp))
			}
			if got := sessionTestScalar(t, peer, reservationSQL); got != "" {
				t.Fatalf("retired reservation = %q; want it cleared", got)
			}
			relayTestMessageState(t, peer, next.MessageID, "queued")
			if !slices.Equal(host.writes, []string{frame}) {
				t.Fatalf("relay shutdown offered more than the original frame: %q", host.writes)
			}
		})
	}
}

func TestDirectorRelayWithoutRegistrationDrainsNativeExitAndRestoresOnFailure(t *testing.T) {
	for _, cleanupErr := range []error{nil, errors.New("injected shutdown failure")} {
		start := time.Now()
		fixture := &relayTestHost{shutdownErr: cleanupErr, ticks: []func() RelayTick{
			func() RelayTick { return RelayTick{Now: start, Observation: relayTestObservation(t, 1, "")} },
			func() RelayTick {
				return RelayTick{Now: start.Add(time.Second), ChildEOF: true,
					NativeExit: &lifecycle.ChildExit{Kind: lifecycle.ChildExitSignal, Value: int32(syscall.SIGTERM)}}
			},
		}}
		status, err := RunRelay(fixture)
		if cleanupErr == nil {
			if err != nil || status != 128+int(syscall.SIGTERM) {
				t.Fatalf("native signal exit = %d, %v", status, err)
			}
		} else if !errors.Is(err, cleanupErr) {
			t.Fatalf("cleanup failure = %v, want %v", err, cleanupErr)
		}
		if len(fixture.writes) != 0 || !slices.Equal(fixture.cleanup, []string{"drain", "shutdown", "restore"}) || fixture.next != 2 {
			t.Fatalf("relay-only writes %q, cleanup %q, tick count %d", fixture.writes, fixture.cleanup, fixture.next)
		}
	}
}

type relayTestHost struct {
	ticks               []func() RelayTick
	next                int
	writes, diagnostics []string
	cleanup             []string
	drainUntil          time.Time
	shutdownErr         error
	onWrite             func([]byte)
}

func (host *relayTestHost) Next() (RelayTick, error) {
	if host.next >= len(host.ticks) {
		return RelayTick{}, io.ErrUnexpectedEOF
	}
	step := host.ticks[host.next]
	host.next++
	return step(), nil
}

func (host *relayTestHost) WriteChild(data []byte) (int, error) {
	host.writes = append(host.writes, string(data))
	if host.onWrite != nil {
		host.onWrite(data)
	}
	return len(data), nil
}

func (host *relayTestHost) DrainAfterExit(deadline time.Time) error {
	host.cleanup = append(host.cleanup, "drain")
	host.drainUntil = deadline
	return nil
}

func (host *relayTestHost) Shutdown() error {
	host.cleanup = append(host.cleanup, "shutdown")
	return host.shutdownErr
}

func (host *relayTestHost) RestoreTerminal() error {
	host.cleanup = append(host.cleanup, "restore")
	return nil
}

func (host *relayTestHost) Diagnostic(text string) { host.diagnostics = append(host.diagnostics, text) }

func newRelayTestRegistry(t *testing.T) (*sqlite3.Conn, *RelayAttachment) {
	t.Helper()
	dir, err := os.MkdirTemp("/tmp", "cfrl-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(dir); err != nil {
			t.Error(err)
		}
	})
	connPath := filepath.Join(dir, "director.db")
	if _, err := storage.Prepare(connPath); err != nil {
		t.Fatal(err)
	}
	conn := sessionTestOpen(t, connPath)
	sessionTestInsertFleet(t, conn)
	sessionTestExec(t, conn, `INSERT INTO members (member_id,fleet_id,name,status,registered_at)
		VALUES (11,1,'sender','active','2026-12-19T12:00:00.000000+00:00')`)
	identity, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	return conn, &RelayAttachment{
		Conn: conn, Database: identity, Agent: "codex", Version: "0.177.4", Native: sessionTestChild(t).identity,
		Server: sessionTestServer(), Context: sessionTestContext(),
	}
}

func relayTestBind(t *testing.T, conn *sqlite3.Conn, nativePID int) {
	t.Helper()
	session, fleet, err := ReadSession(conn, sessionTestIdentity(t, os.Getpid()))
	if err != nil || session == nil || session.Native == nil || session.Native.PID != nativePID || fleet != nil {
		t.Fatalf("expected published unbound relay session: %+v, %v, %v", session, fleet, err)
	}
	tx, err := conn.BeginImmediate()
	if err != nil {
		t.Fatal(err)
	}
	defer tx.Rollback()
	if err := (Registration{Session: session}).Bind(conn, 1); err != nil {
		t.Fatal(err)
	}
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
}

func relayTestSend(t *testing.T, conn *sqlite3.Conn, text string) broker.Message {
	t.Helper()
	message, err := broker.SendMessage(conn, 11, 10, text)
	if err != nil {
		t.Fatal(err)
	}
	return message
}

func relayTestLiteral(message broker.Message) string {
	return fmt.Sprintf("[cafleet #%d from #%d] resume your work if something was running | body: %s", message.MessageID, message.FromMemberID, message.Text)
}

func relayTestSessionCount(t *testing.T, conn *sqlite3.Conn, want string) {
	t.Helper()
	if got := sessionTestScalar(t, conn, "SELECT count(*) FROM director_sessions"); got != want {
		t.Fatalf("Director session rows = %s, want %s", got, want)
	}
}

func relayTestMessageState(t *testing.T, conn *sqlite3.Conn, id int64, want string) {
	t.Helper()
	message, err := broker.GetMessage(conn, id)
	if err != nil || message.StatusState != want {
		t.Fatalf("message %d status = %q, %v; want %q", id, message.StatusState, err, want)
	}
}

func relayTestObservation(t *testing.T, sequence uint64, draft string) *RelayObservation {
	t.Helper()
	const rows, cols = 26, 180
	model, err := screen.New(rows, cols, nil)
	if err != nil {
		t.Fatal(err)
	}
	text := draft
	if draft == "" {
		text = "\x1b[2mAsk Codex\x1b[0m"
	}
	border := strings.Repeat("─", cols)
	frame := fmt.Sprintf("\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[23;1H%s\r\n\x1b[1m›\x1b[0m %s\r\n%s\r\n  GPT-6\x1b[24;%dH", border, text, border, 3+len(draft))
	model.FeedObserved([]byte(frame), nil)
	return &RelayObservation{
		View:     detector.View{Screen: model.Snapshot(), PaintedCols: cols, CursorKnown: true, AlternateScreenKnown: true},
		Sequence: sequence, Current: true, BracketedPaste: true,
	}
}
