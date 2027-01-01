package broker

import (
	"crypto/sha256"
	"fmt"
	"reflect"
	"strings"
	"testing"

	"github.com/ncruces/go-sqlite3"
)

func TestInputPayloadDigestUsesCanonicalLiteralAndRun(t *testing.T) {
	const literal = "say \"hi\" λ <&> /\\\n"
	for _, test := range []struct {
		runID     int64
		kind      InputKind
		canonical string
	}{
		{7, "prompt", `{"kind":"prompt","literal":"say \"hi\" λ <&> /\\\n","run_id":7}`},
		{7, "exec", `{"kind":"exec","literal":"say \"hi\" λ <&> /\\\n","run_id":7}`},
		{8, "prompt", `{"kind":"prompt","literal":"say \"hi\" λ <&> /\\\n","run_id":8}`},
	} {
		got, err := InputPayloadDigest(test.runID, test.kind, literal)
		want := fmt.Sprintf("%x", sha256.Sum256([]byte(test.canonical)))
		if err != nil || got != want {
			t.Errorf("digest of %s = %q, %v; want %q", test.canonical, got, err, want)
		}
	}
}

func TestReserveInputReplaysOriginalSelectionAndScopesKeysToRun(t *testing.T) {
	conn, path := eventFixture(t)
	owner, other := diagnosticRunOwner(t, conn, 31), diagnosticRunOwner(t, conn, 32)
	otherConn := eventOpen(t, path)
	request := inputWriteRequest("shared-key", "prompt")
	for _, test := range []struct {
		input NewInput
		want  string
	}{
		{inputWriteRequest(" \t", "prompt"), "invalid stored value for operation_key: required nonempty value"},
		{NewInput{OperationKey: request.OperationKey, Kind: "prompt", PayloadDigest: "not-a-digest"}, "invalid stored value for payload_digest: invalid hexadecimal identity"},
	} {
		_, err := ReserveInputWithProvenance(conn, owner, test.input, nil)
		messageTestError(t, err, test.want)
	}
	if found, err := FindInput(otherConn, owner.RunID, request.OperationKey); err != nil || found != nil {
		t.Fatalf("lookup before reservation = %+v, %v", found, err)
	}
	reason := "interaction_open"
	inserted, err := ReserveInputWithProvenance(conn, owner, request, &reason)
	if err != nil || !inserted.Inserted {
		t.Fatalf("first deferred reservation = %+v, %v", inserted, err)
	}
	first := inserted.Input
	if first.InputID <= 0 || first.RunID != owner.RunID || first.State != "ready" || first.DeliveryMethod != nil ||
		first.DeliveryReason != nil || first.DeferredAt == nil || *first.DeferredAt != first.CreatedAt ||
		first.UpdatedAt != first.CreatedAt || first.DeferReason == nil || *first.DeferReason != reason ||
		first.Kind != request.Kind || first.OperationKey != request.OperationKey || first.PayloadDigest != request.PayloadDigest {
		t.Fatalf("incorrect deferred receipt: %+v", first)
	}
	assertInputDeliveryJSON(t, first, `{"status":"queued","method":null,"reason":"interaction_open"}`)
	assertInputWriteReceipt(t, otherConn, first)
	if found, err := FindInput(otherConn, owner.RunID, request.OperationKey); err != nil || found == nil || !reflect.DeepEqual(*found, first) {
		t.Fatalf("lookup by original run and key = %+v, %v; want %+v", found, err, first)
	}

	foreign := inputWriteRequest(request.OperationKey, "exec")
	foreign.PayloadDigest = strings.Repeat("e", 64)
	second := reserveImmediateInput(t, otherConn, other, foreign)
	if second.RunID != other.RunID || second.InputID == first.InputID {
		t.Fatalf("foreign run did not get its own receipt: %+v", second)
	}
	for _, changed := range []NewInput{
		{OperationKey: request.OperationKey, Kind: "exec", PayloadDigest: request.PayloadDigest},
		{OperationKey: request.OperationKey, Kind: request.Kind, PayloadDigest: foreign.PayloadDigest},
	} {
		_, err := ReserveInputWithProvenance(conn, owner, changed, nil)
		messageTestError(t, err, "invalid stored value for operation_key: conflicting operation key reuse")
	}
	eventExec(t, otherConn, `UPDATE member_runs SET status='exited' WHERE run_id=31;
		UPDATE members SET status='deregistered' WHERE member_id=12;`)
	replay, err := ReserveInputWithProvenance(conn, owner, request, nil)
	if err != nil || replay.Inserted || !reflect.DeepEqual(replay.Input, first) {
		t.Fatalf("historical replay = %+v, %v; want original deferred receipt", replay, err)
	}
	_, err = ReserveInputWithProvenance(conn, owner, inputWriteRequest("new-key", "prompt"), nil)
	messageTestError(t, err, "invalid stored value for member_runs.status: new input requires an active running member")
	assertInputWriteReceipt(t, otherConn, first)
	assertInputWriteReceipt(t, otherConn, second)
	if got := messageTestCount(t, conn, `SELECT count(*) FROM member_input_operations`); got != 2 {
		t.Fatalf("key replay left %d receipts; want two distinct runs' receipts", got)
	}
}

func TestReserveInputCountsUnresolvedReceiptsWithoutCountingHistory(t *testing.T) {
	conn, _ := eventFixture(t)
	owner := diagnosticRunOwner(t, conn, 31)
	eventExec(t, conn, `
		WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<4095)
		INSERT INTO member_input_operations(run_id,operation_key,kind,payload_digest,state,created_at,updated_at,delivery_method,deferred_at,defer_reason)
		SELECT 31,'capacity:'||x,'prompt',lower(hex(zeroblob(32))),
			CASE x%4 WHEN 0 THEN 'ready' WHEN 1 THEN 'in_progress' WHEN 2 THEN 'accepted' ELSE 'uncertain' END,
			'fixture','fixture',CASE WHEN x%4<>0 THEN 'profile' END,
			CASE WHEN x%4=0 THEN 'fixture' END,CASE WHEN x%4=0 THEN 'composer_busy' END FROM n;
		INSERT INTO member_input_operations(run_id,operation_key,kind,payload_digest,state,created_at,updated_at,disposition,evidence_ref)
		VALUES (31,'settled-history','prompt',lower(hex(zeroblob(32))),'settled','fixture','fixture','not_submitted','audit:queue'),
			(31,'held-history','prompt',lower(hex(zeroblob(32))),'ready','fixture','fixture',NULL,NULL);`)
	request := inputWriteRequest("last-slot", "prompt")
	last := reserveImmediateInput(t, conn, owner, request)
	replay, err := ReserveInputWithProvenance(conn, owner, request, nil)
	if err != nil || replay.Inserted || !reflect.DeepEqual(replay.Input, last) {
		t.Fatalf("replay at capacity = %+v, %v; want existing receipt", replay, err)
	}
	next := inputWriteRequest("after-capacity", "prompt")
	_, err = ReserveInputWithProvenance(conn, owner, next, nil)
	messageTestError(t, err, "invalid stored value for member_input_operations: unresolved input limit reached")
	if _, err := RecordInputState(conn, owner, last.InputID, "in_progress", "ready"); err != nil {
		t.Fatal(err)
	}
	reserveImmediateInput(t, conn, owner, next)
}

func TestReserveInputRollsBackCommitAndLeavesKeyReusable(t *testing.T) {
	conn, path := eventFixture(t)
	owner := diagnosticRunOwner(t, conn, 31)
	request := inputWriteRequest("failed-commit", "prompt")
	commitTried := false
	conn.CommitHook(func() bool {
		commitTried = true
		return false
	})
	defer conn.CommitHook(nil)
	if _, err := ReserveInputWithProvenance(conn, owner, request, nil); err == nil || !commitTried || !conn.GetAutocommit() {
		t.Fatalf("reservation after commit veto: err=%v commitTried=%t autocommit=%t", err, commitTried, conn.GetAutocommit())
	}
	reader := eventOpen(t, path)
	if found, err := FindInput(reader, owner.RunID, request.OperationKey); err != nil || found != nil {
		t.Fatalf("vetoed reservation leaked a receipt: %+v, %v", found, err)
	}
	conn.CommitHook(nil)
	request.PayloadDigest = strings.Repeat("e", 64)
	assertInputWriteReceipt(t, reader, reserveImmediateInput(t, conn, owner, request))
}

func TestRecordInputStateUsesExpectedStateAndPreservesIdentity(t *testing.T) {
	for _, test := range []struct {
		state    InputState
		delivery string
	}{
		{"ready", `{"status":"held","method":null,"reason":"zero_bytes_ready"}`},
		{"accepted", `{"status":"submitted","method":"profile","reason":null}`},
	} {
		t.Run(string(test.state), func(t *testing.T) {
			conn, path := eventFixture(t)
			owner := diagnosticRunOwner(t, conn, 31)
			prior := reserveImmediateInput(t, conn, owner, inputWriteRequest("state-change", "exec"))
			_, err := RecordInputState(conn, owner, prior.InputID, "in_progress", "settled")
			messageTestError(t, err, "invalid stored value for member_input_operations.state: invalid input transition")
			got, err := RecordInputState(conn, owner, prior.InputID, "in_progress", test.state)
			if err != nil {
				t.Fatal(err)
			}
			want := prior
			want.State, want.UpdatedAt = test.state, got.UpdatedAt
			if test.state == "ready" {
				want.DeliveryMethod = nil
			}
			if !reflect.DeepEqual(got, want) {
				t.Fatalf("state change = %+v; want %+v", got, want)
			}
			assertInputDeliveryJSON(t, got, test.delivery)
			_, err = RecordInputState(conn, owner, prior.InputID, "in_progress", test.state)
			messageTestError(t, err, "invalid stored value for member_input_operations.state: input state changed")
			assertInputWriteReceipt(t, eventOpen(t, path), got)
		})
	}
}

func TestRecordInputUncertainFencesForeignAndStaleOwnersAndKeepsFirstCause(t *testing.T) {
	conn, path := eventFixture(t)
	owner, foreign := diagnosticRunOwner(t, conn, 31), diagnosticRunOwner(t, conn, 32)
	prior := reserveImmediateInput(t, conn, owner, inputWriteRequest("uncertain", "prompt"))
	_, err := RecordInputUncertain(conn, foreign, prior.InputID, "short_write")
	messageTestError(t, err, "invalid stored value for input_id: input belongs to another run")
	peer := eventOpen(t, path)
	eventExec(t, peer, `UPDATE member_runs SET owner_epoch=owner_epoch+1,owner_pid=owner_pid+1,owner_start_identity='replacement' WHERE run_id=31;`)
	_, err = RecordInputUncertain(conn, owner, prior.InputID, "short_write")
	messageTestError(t, err, "invalid stored value for member_runs.owner: stale ownership token")
	assertInputWriteReceipt(t, peer, prior)

	owner = diagnosticRunOwner(t, peer, 31)
	stopped, err := RecordInputUncertain(conn, owner, prior.InputID, "write_failed")
	if err != nil {
		t.Fatal(err)
	}
	want := prior
	want.State, want.UpdatedAt, want.StopCause = "uncertain", stopped.UpdatedAt, inputReadPtr[StopCause]("write_failed")
	if !reflect.DeepEqual(stopped, want) {
		t.Fatalf("uncertain receipt = %+v; want %+v", stopped, want)
	}
	_, err = RecordInputUncertain(conn, owner, prior.InputID, "short_write")
	messageTestError(t, err, "invalid stored value for member_input_operations.state: input state changed")
	assertInputWriteReceipt(t, peer, stopped)
}

func TestSettleOwnedInputPinsReceiptAndCommitsOnlyWithCaller(t *testing.T) {
	conn, path := eventFixture(t)
	addHistoryReceipt(t, conn, `'uncertain',NULL,NULL,'profile',NULL,created_at,'interaction_open','short_write'`)
	owner := diagnosticRunOwner(t, conn, 31)
	prior := readInputReceipt(t, conn, 71)
	_, err := SettleOwnedInputInTransaction(conn, owner, prior, "not_submitted", "audit:pane")
	messageTestError(t, err, "invalid stored value for transaction: input settlement requires an active ownership transaction")
	peer := eventOpen(t, path)
	assertInputWriteReceipt(t, peer, prior)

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
		pinned := prior
		pinned.UpdatedAt = historyEventTime
		_, err = SettleOwnedInputInTransaction(conn, owner, pinned, "not_submitted", "audit:pane")
		messageTestError(t, err, "invalid stored value for input_id: the pinned input must remain unchanged before reconciliation")
		_, err = SettleOwnedInputInTransaction(conn, owner, prior, "not_submitted", " \t")
		messageTestError(t, err, "invalid stored value for evidence_ref: required nonempty value")
		settled, err := SettleOwnedInputInTransaction(conn, owner, prior, "not_submitted", "audit:pane")
		if err != nil || conn.GetAutocommit() {
			t.Fatalf("settlement inside caller transaction = %+v, %v", settled, err)
		}
		want := prior
		want.State, want.UpdatedAt = "settled", settled.UpdatedAt
		want.Disposition, want.EvidenceRef = inputReadPtr[InputDisposition]("not_submitted"), inputReadPtr("audit:pane")
		if !reflect.DeepEqual(settled, want) {
			t.Fatalf("settled receipt lost provenance: %+v; want %+v", settled, want)
		}
		assertInputWriteReceipt(t, conn, settled)
		assertInputWriteReceipt(t, peer, prior)
		_, err = SettleOwnedInputInTransaction(conn, owner, settled, "submitted", "audit:later")
		messageTestError(t, err, "invalid stored value for state: settled operations retain their disposition")
		if commit {
			if err := tx.Commit(); err != nil {
				t.Fatal(err)
			}
			assertInputWriteReceipt(t, peer, settled)
		} else {
			if err := tx.Rollback(); err != nil {
				t.Fatal(err)
			}
			assertInputWriteReceipt(t, peer, prior)
		}
	}
}

func TestSettleAcceptedDeferredInputRequiresPublishedResult(t *testing.T) {
	conn, path := eventFixture(t)
	owner := diagnosticRunOwner(t, conn, 31)
	addHistoryReceipt(t, conn, `'accepted',NULL,NULL,'profile',NULL,created_at,'composer_busy',NULL`)
	prior := readInputReceipt(t, conn, 71)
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
	_, err = SettleOwnedInputInTransaction(conn, owner, prior, "not_submitted", "audit:pane")
	messageTestError(t, err, "invalid stored value for input_id: the first submitted delivery result must be committed before reconciliation")
	assertInputWriteReceipt(t, conn, prior)
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	addHistoryEvent(t, conn, "input_delivery_result", "NULL", "NULL", "runner_lifecycle",
		`, 'input_id',71,'delivery',json('{"status":"submitted","method":"profile","reason":null}'),'stage','submitted'`, "NULL")

	tx, err = conn.BeginImmediate()
	if err != nil {
		t.Fatal(err)
	}
	settled, err := SettleOwnedInputInTransaction(conn, owner, prior, "not_submitted", "audit:pane")
	if err != nil {
		t.Fatal(err)
	}
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
	reader := eventOpen(t, path)
	assertInputDeliveryJSON(t, settled, `{"status":"not_submitted","method":"profile","reason":null}`)
	assertInputWriteReceipt(t, reader, settled)
	assertHistoryBound(t, reader)
}

func inputWriteRequest(key string, kind InputKind) NewInput {
	return NewInput{OperationKey: key, Kind: kind, PayloadDigest: strings.Repeat("d", 64)}
}

func reserveImmediateInput(t *testing.T, conn *sqlite3.Conn, owner RunOwner, request NewInput) InputOperation {
	t.Helper()
	result, err := ReserveInputWithProvenance(conn, owner, request, nil)
	if err != nil || !result.Inserted {
		t.Fatalf("reserve immediate: %+v, %v", result, err)
	}
	input := result.Input
	if input.InputID <= 0 || input.RunID != owner.RunID || input.Kind != request.Kind || input.State != "in_progress" ||
		input.OperationKey != request.OperationKey || input.PayloadDigest != request.PayloadDigest ||
		input.CreatedAt == "" || input.UpdatedAt != input.CreatedAt || input.DeferredAt != nil || input.DeferReason != nil {
		t.Fatalf("incorrect immediate receipt: %+v", input)
	}
	assertInputDeliveryJSON(t, input, `{"status":"uncertain","method":"profile","reason":null}`)
	return input
}

func assertInputWriteReceipt(t *testing.T, conn *sqlite3.Conn, want InputOperation) {
	t.Helper()
	if got := readInputReceipt(t, conn, want.InputID); !reflect.DeepEqual(got, want) {
		t.Fatalf("receipt from SQLite = %+v; want %+v", got, want)
	}
}
