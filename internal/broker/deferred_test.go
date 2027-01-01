package broker

import (
	"fmt"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/ncruces/go-sqlite3"
)

const (
	deferredReadyFields  = `'ready',NULL,NULL,NULL,NULL,created_at,'composer_busy',NULL`
	deferredActiveFields = `'in_progress',NULL,NULL,'profile',NULL,created_at,'composer_busy',NULL`
	deferredObservedAt   = "2026-10-26T10:03:00.000000+00:00"
)

func assertDeferredReceipt(t *testing.T, got, want InputOperation) {
	t.Helper()
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("receipt = %+v; want %+v", got, want)
	}
}

func assertDeferredUpdateStamp(t *testing.T, prior, updated InputOperation) {
	t.Helper()
	if _, err := time.Parse(time.RFC3339Nano, updated.UpdatedAt); err != nil || updated.UpdatedAt == prior.UpdatedAt {
		t.Fatalf("invalid transition timestamp %q after %q: %v", updated.UpdatedAt, prior.UpdatedAt, err)
	}
}

func TestDeferredChangeAppliesAndRecognizesOnlyExactCommittedTransitions(t *testing.T) {
	for _, tc := range []struct {
		name, priorFields string
		change            DeferredChange
		state             InputState
		method            *DeliveryMethod
		disposition       *InputDisposition
		reason            *string
	}{
		{name: "begin", priorFields: deferredReadyFields, change: DeferredChange{Kind: DeferredBegin},
			state: "in_progress", method: inputReadPtr[DeliveryMethod]("profile")},
		{name: "requeue", priorFields: deferredActiveFields, change: DeferredChange{Kind: DeferredRequeue}, state: "ready"},
		{name: "settle queued", priorFields: deferredReadyFields,
			change: DeferredChange{Kind: DeferredSettle, Reason: "runner_stopped"}, state: "settled",
			disposition: inputReadPtr[InputDisposition]("not_submitted"), reason: inputReadPtr("runner_stopped")},
		{name: "settle started with zero bytes", priorFields: deferredActiveFields,
			change: DeferredChange{Kind: DeferredSettle, Reason: "target_inactive"}, state: "settled",
			disposition: inputReadPtr[InputDisposition]("not_submitted"), reason: inputReadPtr("target_inactive")},
	} {
		t.Run(tc.name, func(t *testing.T) {
			conn, path := eventFixture(t)
			addHistoryReceipt(t, conn, tc.priorFields)
			owner := diagnosticRunOwner(t, conn, 31)
			prior := readInputReceipt(t, conn, 71)
			committed, err := tc.change.Apply(conn, owner, prior)
			if err != nil {
				t.Fatal(err)
			}
			assertDeferredUpdateStamp(t, prior, committed)
			want := prior
			want.State, want.UpdatedAt = tc.state, committed.UpdatedAt
			want.DeliveryMethod, want.Disposition, want.DeliveryReason = tc.method, tc.disposition, tc.reason
			assertDeferredReceipt(t, committed, want)

			reopened := eventOpen(t, path)
			assertDeferredReceipt(t, readInputReceipt(t, reopened, 71), want)
			eventExec(t, reopened, "UPDATE member_input_operations SET updated_at="+sqlite3.Quote(deferredObservedAt)+" WHERE input_id=71;")
			want.UpdatedAt = deferredObservedAt
			if !tc.change.Matches(prior, want) {
				t.Fatal("exact persisted transition with a different update timestamp did not match")
			}
			replayed, err := tc.change.Apply(reopened, owner, prior)
			if err != nil {
				t.Fatalf("retry after lost result: %v", err)
			}
			assertDeferredReceipt(t, replayed, want)
			assertDeferredReceipt(t, readInputReceipt(t, conn, 71), want)

			staleOwner := owner
			staleOwner.OwnerEpoch--
			if _, err := tc.change.Apply(reopened, staleOwner, prior); err == nil {
				t.Fatal("an already committed transition authorized a stale owner")
			}
			eventExec(t, reopened, "UPDATE member_input_operations SET defer_reason='interaction_open' WHERE input_id=71;")
			conflicting := readInputReceipt(t, conn, 71)
			if tc.change.Matches(prior, conflicting) {
				t.Fatal("receipt with different queue provenance matched the expected transition")
			}
			if _, err := tc.change.Apply(reopened, owner, prior); err == nil {
				t.Fatal("retry accepted different persisted queue provenance")
			}
			assertDeferredReceipt(t, readInputReceipt(t, conn, 71), conflicting)
		})
	}
}

func TestDeferredChangeRequiresQueuedOrZeroByteReceipt(t *testing.T) {
	for _, tc := range []struct {
		name, priorFields string
		change            DeferredChange
	}{
		{"begin held immediate", `'ready',NULL,NULL,NULL,NULL,NULL,NULL,NULL`, DeferredChange{Kind: DeferredBegin}},
		{"settle uncertain deferred", `'uncertain',NULL,NULL,'profile',NULL,created_at,'composer_busy','short_write'`,
			DeferredChange{Kind: DeferredSettle, Reason: "runner_stopped"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			conn, _ := eventFixture(t)
			addHistoryReceipt(t, conn, tc.priorFields)
			owner := diagnosticRunOwner(t, conn, 31)
			prior := readInputReceipt(t, conn, 71)
			if _, err := tc.change.Apply(conn, owner, prior); err == nil {
				t.Fatal("transition accepted a receipt outside its state boundary")
			}
			assertDeferredReceipt(t, readInputReceipt(t, conn, 71), prior)
		})
	}
}

func TestRequeueZeroByteImmediateRequiresUnchangedImmediateReceipt(t *testing.T) {
	conn, path := eventFixture(t)
	owner := diagnosticRunOwner(t, conn, 31)
	reservation, err := ReserveInputWithProvenance(conn, owner, NewInput{
		OperationKey: "immediate", Kind: "prompt", PayloadDigest: strings.Repeat("b", 64),
	}, nil)
	if err != nil || !reservation.Inserted {
		t.Fatalf("reserve immediate input: inserted=%v, err=%v", reservation.Inserted, err)
	}
	prior := reservation.Input
	id := prior.InputID
	eventExec(t, conn, fmt.Sprintf("UPDATE member_input_operations SET updated_at=%s WHERE input_id=%d;",
		sqlite3.Quote(deferredObservedAt), id))
	current := readInputReceipt(t, conn, id)
	if _, err := RequeueZeroByteImmediate(conn, owner, prior, "interaction_open"); err == nil {
		t.Fatal("requeued a changed immediate receipt")
	}
	assertDeferredReceipt(t, readInputReceipt(t, conn, id), current)

	got, err := RequeueZeroByteImmediate(conn, owner, current, "interaction_open")
	if err != nil {
		t.Fatal(err)
	}
	assertDeferredUpdateStamp(t, current, got)
	want := current
	want.State, want.UpdatedAt = "ready", got.UpdatedAt
	want.DeliveryMethod, want.DeliveryReason = nil, nil
	want.DeferredAt, want.DeferReason = inputReadPtr(got.UpdatedAt), inputReadPtr("interaction_open")
	assertDeferredReceipt(t, got, want)
	assertInputDeliveryJSON(t, got, `{"status":"queued","method":null,"reason":"interaction_open"}`)
	if _, err := RequeueZeroByteImmediate(conn, owner, got, "composer_busy"); err == nil {
		t.Fatal("applied immediate requeue to an already deferred receipt")
	}
	assertDeferredReceipt(t, readInputReceipt(t, eventOpen(t, path), id), want)
}

func addDeferredQueueFixtures(t *testing.T, conn *sqlite3.Conn) {
	t.Helper()
	eventExec(t, conn, `
INSERT INTO member_input_operations
  (input_id,run_id,operation_key,kind,payload_digest,state,created_at,updated_at,delivery_method,deferred_at,defer_reason)
SELECT fixtures.id,fixtures.run,'queue:'||fixtures.id,fixtures.kind,lower(hex(zeroblob(32))),fixtures.state,
       messages.created_at,messages.created_at,fixtures.method,
       CASE WHEN fixtures.reason IS NOT NULL THEN messages.created_at END,fixtures.reason
FROM messages CROSS JOIN (
  SELECT 70 AS id,32 AS run,'exec' AS kind,'uncertain' AS state,'profile' AS method,NULL AS reason
  UNION ALL SELECT 71,31,'prompt','accepted','profile',NULL
  UNION ALL SELECT 72,31,'prompt','ready',NULL,'composer_busy'
  UNION ALL SELECT 73,31,'exec','uncertain','profile',NULL
  UNION ALL SELECT 74,31,'prompt','uncertain','profile','interaction_open'
  UNION ALL SELECT 75,31,'exec','in_progress','profile','interaction_open'
  UNION ALL SELECT 76,31,'prompt','ready',NULL,NULL
  UNION ALL SELECT 77,32,'exec','ready',NULL,'composer_busy'
  UNION ALL SELECT 78,31,'exec','ready',NULL,'interaction_open'
) AS fixtures WHERE messages.message_id=62;`)
}

func TestSettleLostDeferredUsesRecoveryTransactionAndOnlyRetiresQueuedReceipts(t *testing.T) {
	conn, path := eventFixture(t)
	addDeferredQueueFixtures(t, conn)
	original := make(map[int64]InputOperation)
	for id := int64(70); id <= 78; id++ {
		original[id] = readInputReceipt(t, conn, id)
	}
	peer := eventOpen(t, path)
	for _, commit := range []bool{false, true} {
		tx, err := conn.BeginImmediate()
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() {
			if !conn.GetAutocommit() {
				if err := tx.Rollback(); err != nil {
					t.Error(err)
				}
			}
		})
		runner, err := GetRun(conn, 31)
		if err != nil {
			t.Fatal(err)
		}
		if err := SettleLostDeferredInTransaction(conn, runner); err == nil {
			t.Fatal("runner settled lost queued receipts without reconciler ownership")
		}
		assertDeferredReceipt(t, readInputReceipt(t, conn, 72), original[72])
		eventExec(t, conn, "UPDATE member_runs SET owner_kind='reconciler',owner_epoch=owner_epoch+1,status='recovering' WHERE run_id=31;")
		reconciler, err := GetRun(conn, 31)
		if err != nil {
			t.Fatal(err)
		}
		if err := SettleLostDeferredInTransaction(conn, reconciler); err != nil {
			t.Fatal(err)
		}
		if conn.GetAutocommit() {
			t.Fatal("settling lost receipts ended the surrounding recovery transaction")
		}
		after := make(map[int64]InputOperation)
		for id := int64(70); id <= 78; id++ {
			got, want := readInputReceipt(t, conn, id), original[id]
			if id == 72 || id == 78 {
				assertDeferredUpdateStamp(t, want, got)
				want.State, want.UpdatedAt = "settled", got.UpdatedAt
				want.Disposition = inputReadPtr[InputDisposition]("not_submitted")
				want.DeliveryReason = inputReadPtr("runner_lost")
			}
			assertDeferredReceipt(t, got, want)
			after[id] = want
		}
		assertDeferredReceipt(t, readInputReceipt(t, peer, 72), original[72])
		if commit {
			err = tx.Commit()
		} else {
			err = tx.Rollback()
			after = original
		}
		if err != nil {
			t.Fatal(err)
		}
		for id := int64(70); id <= 78; id++ {
			assertDeferredReceipt(t, readInputReceipt(t, peer, id), after[id])
		}
	}
}

func TestDeferredQueueHelpersPreserveCallerOrderAndRunScope(t *testing.T) {
	conn, _ := eventFixture(t)
	addDeferredQueueFixtures(t, conn)
	tx := conn.Begin()
	t.Cleanup(func() {
		if !conn.GetAutocommit() {
			if err := tx.Rollback(); err != nil {
				t.Error(err)
			}
		}
	})
	changed, err := FirstChangedQueuedInput(conn, []int64{72, 75, 73})
	if err != nil || changed == nil || *changed != (ChangedQueuedInput{InputID: 75, State: "in_progress"}) {
		t.Fatalf("first changed receipt = %+v, %v; want 75 in_progress", changed, err)
	}
	if changed, err := FirstChangedQueuedInput(conn, []int64{72, 78}); err != nil || changed != nil {
		t.Fatalf("ready receipts reported a change: %+v, %v", changed, err)
	}
	if _, err := FirstChangedQueuedInput(conn, []int64{75, 999}); err == nil || err.Error() != "Input 999 not found" {
		t.Fatalf("later missing receipt was masked by an earlier change: %v", err)
	}
	if conn.GetAutocommit() {
		t.Fatal("queue lookup ended its caller's read transaction")
	}
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}

	assertBlocker := func(want int64) {
		t.Helper()
		got, err := FirstUncertainOrdinaryInput(conn, 31)
		if err != nil || (want == 0 && got != nil) || (want != 0 && (got == nil || *got != want)) {
			t.Fatalf("uncertain blocker = %v, %v; want %d (zero means absent)", got, err, want)
		}
	}
	assertUnresolved := func(want bool) {
		t.Helper()
		if got, err := HasUnresolvedOrdinaryAttempt(conn, 31); got != want || err != nil {
			t.Fatalf("unresolved ordinary attempt = %v, %v; want %v", got, err, want)
		}
	}
	assertBlocker(73)
	assertUnresolved(true)
	eventExec(t, conn, "UPDATE member_input_operations SET state='settled',disposition='submitted' WHERE input_id=73;")
	assertBlocker(74)
	eventExec(t, conn, "UPDATE member_input_operations SET state='settled',disposition='submitted' WHERE input_id=74;")
	assertBlocker(0)
	assertUnresolved(true)
	eventExec(t, conn, "UPDATE member_input_operations SET state='settled',disposition='submitted' WHERE input_id=75;")
	assertUnresolved(false)
}
