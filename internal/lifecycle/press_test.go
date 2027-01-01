package lifecycle

import (
	"fmt"
	"os"
	"reflect"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/ncruces/go-sqlite3"
)

func TestPressChecksTargetAndClassifiesSubmissionUnderPaneLock(t *testing.T) {
	for _, tc := range []struct {
		name      string
		checkErr  error
		sendErr   error
		uncertain bool
	}{
		{name: "success"},
		{name: "target does not match", checkErr: &mux.Error{Message: "press target context does not match the recorded placement", SubmissionStarted: true}},
		{name: "send not started", sendErr: &mux.Error{Message: "prelaunch refusal"}},
		{name: "send started", sendErr: &mux.Error{Message: "can't find pane: %2", SubmissionStarted: true}, uncertain: true},
		{name: "send timed out after start", sendErr: &mux.Error{Message: "command timed out at the pane input deadline", SubmissionStarted: true}, uncertain: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newPressFixture(t, true)
			deadline := time.Now().Add(5 * time.Second)
			var actions []string
			peer := pressTestMux{
				check: func(pane string, placement broker.Placement, until time.Time) error {
					actions = append(actions, "check")
					if pane != "%2" || !reflect.DeepEqual(placement, f.member.Placement) || !until.Equal(deadline) {
						t.Fatalf("check target = %q, %+v, %v; want original placement and deadline", pane, placement, until)
					}
					f.checkHeld(t)
					return tc.checkErr
				},
				send: func(pane string, keys mux.PressKeys, until time.Time) error {
					actions = append(actions, "send")
					if pane != "%2" || !slices.Equal(keys.Canonical(), []string{"Tab", "Ctrl+c", "!"}) || !until.Equal(deadline) {
						t.Fatalf("send target = %q, %v, %v; want canonical keys in order and original deadline", pane, keys.Canonical(), until)
					}
					f.checkHeld(t)
					return tc.sendErr
				},
			}
			ack, err := pressMemberWithMux(f.conn, f.url, f.member, pressTestKeys(t), deadline, peer, time.Now)
			wantActions := []string{"check", "send"}
			switch {
			case tc.checkErr != nil:
				wantActions = []string{"check"}
				assertPressFailure(t, ack, err, f.member.MemberID, tc.checkErr.Error(), false)
			case tc.sendErr != nil:
				assertPressFailure(t, ack, err, f.member.MemberID, tc.sendErr.Error(), tc.uncertain)
			default:
				if err != nil || ack.MemberID != f.member.MemberID || ack.PaneID != "%2" || !slices.Equal(ack.Keys, []string{"Tab", "Ctrl+c", "!"}) {
					t.Fatalf("key acknowledgment = %+v, %v", ack, err)
				}
			}
			if !slices.Equal(actions, wantActions) {
				t.Fatalf("mux actions = %v; want %v", actions, wantActions)
			}
			f.checkReleased(t)
			f.checkNoReceipts(t)
		})
	}
}

func TestPressRechecksPlacementDeadlineAndNamedLockBeforeSending(t *testing.T) {
	for _, tc := range []struct {
		name, detail string
		before       func(t *testing.T, f pressFixture)
		during       func(t *testing.T, f pressFixture)
		expire       bool
	}{
		{name: "changed while acquiring lock", detail: "placement changed while acquiring pane input", before: pressChangePlacement},
		{name: "changed during target check", detail: "placement changed before key dispatch", during: pressChangePlacement},
		{name: "named lock replaced during target check", detail: "held pane lock pathname identity mismatch", during: pressReplaceNamedLock},
		{name: "deadline reached after successful target check", detail: "operation exceeded its deadline", expire: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newPressFixture(t, true)
			clock := time.Now()
			deadline := clock.Add(5 * time.Second)
			checks := 0
			if tc.before != nil {
				tc.before(t, f)
			}
			peer := pressTestMux{
				check: func(_ string, _ broker.Placement, _ time.Time) error {
					checks++
					f.checkHeld(t)
					if tc.during != nil {
						tc.during(t, f)
					}
					if tc.expire {
						clock = deadline
					}
					return nil
				},
				send: unexpectedPressSend(t),
			}
			ack, err := pressMemberWithMux(f.conn, f.url, f.member, pressTestKeys(t), deadline, peer, func() time.Time { return clock })
			assertPressFailure(t, ack, err, f.member.MemberID, tc.detail, false)
			wantChecks := 1
			if tc.before != nil {
				wantChecks = 0
			}
			if checks != wantChecks {
				t.Fatalf("target checks = %d; want %d", checks, wantChecks)
			}
			f.checkReleased(t)
			f.checkNoReceipts(t)
		})
	}
}

func TestPressRejectsDirectorPendingAndExpiredBeforeNativeWork(t *testing.T) {
	f := newPressFixture(t, false)
	deadline := time.Now().Add(5 * time.Second)
	peer := unusedPressMux(t)
	keys := pressTestKeys(t)
	director, err := broker.ActiveMember(f.conn, f.run.DirectorMemberID)
	if err != nil {
		t.Fatal(err)
	}
	ack, err := pressMemberWithMux(f.conn, f.url, director, keys, deadline, peer, time.Now)
	assertPressFailure(t, ack, err, director.MemberID, "cannot press keys in the Director's own pane", false)
	ack, err = pressMemberWithMux(f.conn, f.url, f.member, keys, deadline, peer, time.Now)
	assertPressFailure(t, ack, err, f.member.MemberID, "has no pane yet (pending placement) — nothing to press.", false)

	const missing = 99
	ack, err = PressMember(f.conn, f.url, missing, keys, time.Now().Add(-time.Second))
	assertPressFailure(t, ack, err, missing, "operation exceeded its deadline", false)
	ack, err = PressMember(f.conn, f.url, missing, keys, deadline)
	assertPressFailure(t, ack, err, missing, "Member 99 not found", false)
	f.checkNoReceipts(t)
}

func TestPressKeepsFinalSecondForDispatchWhileLockIsBusy(t *testing.T) {
	f := newPressFixture(t, true)
	held, err := panelock.TryAcquirePane(f.url, f.target())
	if err != nil || held == nil {
		t.Fatalf("fixture acquisition = %v, %v", held, err)
	}
	defer func() {
		if err := held.Close(); err != nil {
			t.Error(err)
		}
	}()
	start := time.Now()
	deadline := start.Add(1150 * time.Millisecond)
	ack, err := pressMemberWithMux(f.conn, f.url, f.member, pressTestKeys(t), deadline, unusedPressMux(t), time.Now)
	assertPressFailure(t, ack, err, f.member.MemberID, "pane input remained busy", false)
	if elapsed := time.Since(start); elapsed < 125*time.Millisecond || elapsed >= 950*time.Millisecond {
		t.Fatalf("busy pane wait = %s; want the 150ms lock acquisition budget", elapsed)
	}
	f.checkHeld(t)
	f.checkNoReceipts(t)
}

type pressTestMux struct {
	check func(string, broker.Placement, time.Time) error
	send  func(string, mux.PressKeys, time.Time) error
}

func (m pressTestMux) CheckKeyTarget(pane string, placement broker.Placement, deadline time.Time) error {
	return m.check(pane, placement, deadline)
}

func (m pressTestMux) SendKeys(pane string, keys mux.PressKeys, deadline time.Time) error {
	return m.send(pane, keys, deadline)
}

func unusedPressMux(t *testing.T) pressTestMux {
	t.Helper()
	return pressTestMux{
		check: func(pane string, _ broker.Placement, _ time.Time) error {
			t.Errorf("unexpected native validation for %q", pane)
			return &mux.Error{Message: "unexpected native validation"}
		},
		send: unexpectedPressSend(t),
	}
}

func unexpectedPressSend(t *testing.T) func(string, mux.PressKeys, time.Time) error {
	t.Helper()
	return func(pane string, keys mux.PressKeys, _ time.Time) error {
		t.Errorf("unexpected send to %q with keys %v", pane, keys.Canonical())
		return &mux.Error{Message: "unexpected send", SubmissionStarted: true}
	}
}

func pressTestKeys(t *testing.T) mux.PressKeys {
	t.Helper()
	keys, err := mux.ParsePressKeys([]string{"tAb", "CTRL+C", "!"})
	if err != nil {
		t.Fatal(err)
	}
	return keys
}

func assertPressFailure(t *testing.T, ack KeyAcknowledgment, err error, memberID int64, detail string, uncertain bool) {
	t.Helper()
	want := fmt.Sprintf("keys were not dispatched to member %d.", memberID)
	if uncertain {
		want = fmt.Sprintf("key delivery to member %d is uncertain; any prefix may have been handled. Inspect the pane before an explicit retry.", memberID)
	}
	if !reflect.DeepEqual(ack, KeyAcknowledgment{}) || err == nil || !strings.Contains(err.Error(), detail) || !strings.HasSuffix(err.Error(), "\n"+want) {
		t.Fatalf("press = %+v, %v; want no acknowledgment, %q and diagnostic %q", ack, err, detail, want)
	}
}

type pressFixture struct {
	conn, peer *sqlite3.Conn
	url        string
	member     broker.MemberRecord
	run        broker.RunRecord
}

func newPressFixture(t *testing.T, concrete bool) pressFixture {
	t.Helper()
	conn, path, spec, settings := pendingFixture(t)
	registered, err := RegisterPendingRun(conn, spec, settings, time.Now().Add(5*time.Second))
	if err != nil || registered == nil {
		t.Fatalf("fixture registration = %+v, %v", registered, err)
	}
	if concrete {
		pendingExec(t, conn, fmt.Sprintf(`UPDATE member_placements SET mux_window_id='@2', mux_window_name='worker',
			mux_pane_id='%%2' WHERE member_id=%d`, registered.Member.MemberID))
	}
	member, err := broker.ActiveMember(conn, registered.Member.MemberID)
	if err != nil {
		t.Fatal(err)
	}
	return pressFixture{conn: conn, peer: pendingOpen(t, path), url: "sqlite:///" + path, member: member, run: registered.Run}
}

func (f pressFixture) target() panelock.Target {
	p := f.member.Placement
	return panelock.Target{Backend: p.Backend, MuxSession: p.MuxSession, MuxPaneID: p.MuxPaneID}
}

func (f pressFixture) checkHeld(t *testing.T) {
	t.Helper()
	other, err := panelock.TryAcquirePane(f.url, f.target())
	if other != nil {
		if closeErr := other.Close(); closeErr != nil {
			t.Error(closeErr)
		}
	}
	if err != nil || other != nil {
		t.Fatalf("competing lock = %v, %v; want the original lock held", other, err)
	}
}

func (f pressFixture) checkReleased(t *testing.T) {
	t.Helper()
	lock, err := panelock.TryAcquirePane(f.url, f.target())
	if err != nil || lock == nil {
		t.Fatalf("lock after press = %v, %v; want released", lock, err)
	}
	if err := lock.Close(); err != nil {
		t.Error(err)
	}
}

func (f pressFixture) checkNoReceipts(t *testing.T) {
	t.Helper()
	got, err := broker.GetRun(f.peer, f.run.RunID)
	if err != nil || !reflect.DeepEqual(got, f.run) {
		t.Fatalf("run after press = %+v, %v; want unchanged %+v", got, err, f.run)
	}
	stmt, _, err := f.peer.Prepare("SELECT count(*) FROM member_input_operations")
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := stmt.Close(); err != nil {
			t.Error(err)
		}
	}()
	if !stmt.Step() || stmt.ColumnInt64(0) != 0 || !f.conn.GetAutocommit() {
		t.Fatalf("press created a receipt or retained a transaction: %v", stmt.Err())
	}
}

func pressChangePlacement(t *testing.T, f pressFixture) {
	t.Helper()
	pendingExec(t, f.peer, fmt.Sprintf("UPDATE member_placements SET coding_agent='claude' WHERE member_id=%d", f.member.MemberID))
}

func pressReplaceNamedLock(t *testing.T, f pressFixture) {
	t.Helper()
	path, err := panelock.LockPath(f.url, f.target())
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Rename(path, path+".retained"); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte("replacement"), 0o600); err != nil {
		t.Fatal(err)
	}
}
