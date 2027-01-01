package delivery

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"testing"
	"time"

	"github.com/ncruces/go-sqlite3"
)

var immediateRequest = ImmediateRequest{OperationKey: "prompt:original", Kind: "prompt", Literal: "make a plan"}

func immediateRow(t *testing.T, conn *sqlite3.Conn) []any {
	t.Helper()
	return previewRow(t, conn, `SELECT input_id, run_id, operation_key, kind, payload_digest, state,
		delivery_method, stop_cause, disposition, evidence_ref FROM member_input_operations`, 10)
}

func assertImmediateRow(t *testing.T, conn *sqlite3.Conn, owner PreviewOwner, state string, method, stop any) int64 {
	t.Helper()
	row := immediateRow(t, conn)
	id, ok := row[0].(int64)
	if !ok || id <= 0 {
		t.Fatalf("expected positive receipt ID, got %v", row[0])
	}
	digestInput := fmt.Appendf(nil, `{"kind":"prompt","literal":"make a plan","run_id":%d}`, owner.RunID)
	digest := fmt.Sprintf("%x", sha256.Sum256(digestInput))
	want := []any{id, owner.RunID, immediateRequest.OperationKey, immediateRequest.Kind, digest, state, method, stop, nil, nil}
	if !reflect.DeepEqual(row, want) {
		t.Fatalf("receipt row = %v; want %v", row, want)
	}
	return id
}

func unexpectedImmediateAttempt(t *testing.T) func(string) (ImmediateEvidence, error) {
	t.Helper()
	return func(literal string) (ImmediateEvidence, error) {
		t.Fatalf("unexpected child attempt for literal %q", literal)
		return ImmediateEvidence{}, nil
	}
}

func TestImmediateReplaysCommittedReceiptAfterLostReply(t *testing.T) {
	f := newPreviewFixture(t)
	var child bytes.Buffer
	_, err := SubmitImmediate(f.runner, f.owner, immediateRequest, func(literal string) (ImmediateEvidence, error) {
		assertImmediateRow(t, f.peer, f.owner, "in_progress", "profile", nil)
		n, err := child.WriteString(literal + "\r")
		return ImmediateEvidence{Written: n, Confirmed: true}, err
	})
	if err != nil {
		t.Fatal(err)
	}
	id := assertImmediateRow(t, f.peer, f.owner, "accepted", "profile", nil)
	if err := f.runner.Close(); err != nil {
		t.Fatal(err)
	}
	reopened := openPreviewFixtureDB(t, f.path)
	replay, err := SubmitImmediate(reopened, f.owner, immediateRequest, unexpectedImmediateAttempt(t))
	if err != nil || replay.InputID != id || replay.State != "accepted" {
		t.Fatalf("replay = %+v, %v; want original accepted receipt %d", replay, err, id)
	}
	for _, conflicting := range []ImmediateRequest{
		{OperationKey: immediateRequest.OperationKey, Kind: "prompt", Literal: "different text"},
		{OperationKey: immediateRequest.OperationKey, Kind: "exec", Literal: immediateRequest.Literal},
	} {
		if _, err := SubmitImmediate(reopened, f.owner, conflicting, unexpectedImmediateAttempt(t)); err == nil {
			t.Fatalf("accepted conflicting request %+v", conflicting)
		}
	}
	if child.String() != "make a plan\r" {
		t.Fatalf("child received %q; want one original submission", child.String())
	}
	if got := assertImmediateRow(t, f.peer, f.owner, "accepted", "profile", nil); got != id {
		t.Fatalf("receipt changed from %d to %d", id, got)
	}
}

func TestImmediateAccountsForTerminalEvidence(t *testing.T) {
	for _, tc := range []struct {
		name      string
		accepted  string
		cause     string
		writeErr  error
		wantState string
		wantCause any
		method    any
	}{
		{"proven zero bytes", "", "", io.ErrClosedPipe, "ready", nil, nil},
		{"partial", "make", "short_write", io.ErrShortWrite, "uncertain", "short_write", "profile"},
		{"complete without confirmation", "make a plan\r", "submit_unconfirmed", nil, "uncertain", "submit_unconfirmed", "profile"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newPreviewFixture(t)
			var child bytes.Buffer
			got, err := SubmitImmediate(f.runner, f.owner, immediateRequest, func(literal string) (ImmediateEvidence, error) {
				if literal != immediateRequest.Literal {
					t.Fatalf("child attempt received %q; want %q", literal, immediateRequest.Literal)
				}
				n, err := child.WriteString((literal + "\r")[:len(tc.accepted)])
				return ImmediateEvidence{Written: n, StopCause: tc.cause}, errors.Join(err, tc.writeErr)
			})
			if !errors.Is(err, tc.writeErr) {
				t.Fatalf("submission error = %v; want %v", err, tc.writeErr)
			}
			id := assertImmediateRow(t, f.peer, f.owner, tc.wantState, tc.method, tc.wantCause)
			if child.String() != tc.accepted {
				t.Fatalf("child received %q; want %q", child.String(), tc.accepted)
			}
			if tc.wantState == "uncertain" {
				replay, err := SubmitImmediate(f.runner, f.owner, immediateRequest, unexpectedImmediateAttempt(t))
				if err != nil || replay.InputID != id || replay.State != tc.wantState {
					t.Fatalf("uncertain replay = %+v, %v; want receipt %d", replay, err, id)
				}
				assertImmediateFreshBlocked(t, f)
			} else if got.InputID != id || got.State != tc.wantState {
				t.Fatalf("submission = %+v; want %s receipt %d", got, tc.wantState, id)
			}
		})
	}
}

func assertImmediateFreshBlocked(t *testing.T, f previewFixture) {
	t.Helper()
	fresh := ImmediateRequest{OperationKey: "exec:fresh", Kind: "exec", Literal: "another action"}
	if _, err := SubmitImmediate(f.runner, f.owner, fresh, unexpectedImmediateAttempt(t)); err == nil {
		t.Fatal("accepted a fresh request behind an unresolved ordinary receipt")
	}
	if count := previewRow(t, f.peer, "SELECT count(*) FROM member_input_operations", 1)[0]; count != int64(1) {
		t.Fatalf("blocked request changed receipt count to %v", count)
	}
}

const crashPeerExit = 73

func TestImmediateReceiptCrashPeer(t *testing.T) {
	mode := os.Getenv("CAFLEET_RECEIPT_CRASH_MODE")
	if mode == "" {
		t.Skip("re-executed by TestImmediateCrashPreservesOneReceipt")
	}
	var owner PreviewOwner
	if err := json.Unmarshal([]byte(os.Getenv("CAFLEET_RECEIPT_OWNER")), &owner); err != nil {
		t.Fatal(err)
	}
	path := os.Getenv("CAFLEET_RECEIPT_DB")
	if !filepath.IsAbs(path) {
		t.Fatal("receipt crash peer requires an absolute database path")
	}
	conn := openPreviewFixtureDB(t, path)
	_, err := SubmitImmediate(conn, owner, immediateRequest, func(literal string) (ImmediateEvidence, error) {
		switch mode {
		case "after reservation":
		case "after write":
			if err := os.WriteFile(filepath.Join(filepath.Dir(path), "effect"), []byte(literal+"\r"), 0600); err != nil {
				t.Fatal(err)
			}
		default:
			t.Fatalf("unknown interruption point %q", mode)
		}
		os.Exit(crashPeerExit)
		return ImmediateEvidence{}, nil
	})
	t.Fatalf("receipt crash peer returned: %v", err)
}

func TestImmediateCrashPreservesOneReceipt(t *testing.T) {
	for _, tc := range []struct{ point, childBytes string }{
		{"after reservation", ""},
		{"after write", "make a plan\r"},
	} {
		t.Run(tc.point, func(t *testing.T) {
			f := newPreviewFixture(t)
			if err := f.runner.Close(); err != nil {
				t.Fatal(err)
			}
			owner, err := json.Marshal(f.owner)
			if err != nil {
				t.Fatal(err)
			}
			binary, err := os.Executable()
			if err != nil {
				t.Fatal(err)
			}
			dir := filepath.Dir(f.path)
			effect := filepath.Join(dir, "effect")
			if err := os.WriteFile(effect, nil, 0600); err != nil {
				t.Fatal(err)
			}
			ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
			defer cancel()
			cmd := exec.CommandContext(ctx, binary, "-test.run=^TestImmediateReceiptCrashPeer$")
			cmd.Env = append(cmd.Environ(), "CAFLEET_RECEIPT_CRASH_MODE="+tc.point,
				"CAFLEET_RECEIPT_OWNER="+string(owner), "CAFLEET_RECEIPT_DB="+f.path)
			output, err := cmd.CombinedOutput()
			var exit *exec.ExitError
			if !errors.As(err, &exit) || exit.ExitCode() != crashPeerExit {
				t.Fatalf("crash peer = %v, %s; want exit %d", err, output, crashPeerExit)
			}
			id := assertImmediateRow(t, f.peer, f.owner, "in_progress", "profile", nil)
			f.runner = openPreviewFixtureDB(t, f.path)
			replay, err := SubmitImmediate(f.runner, f.owner, immediateRequest, unexpectedImmediateAttempt(t))
			if err != nil || replay.InputID != id || replay.State != "in_progress" {
				t.Fatalf("replay = %+v, %v; want unresolved receipt %d", replay, err, id)
			}
			assertImmediateFreshBlocked(t, f)
			data, err := os.ReadFile(effect)
			if err != nil || string(data) != tc.childBytes {
				t.Fatalf("child effect = %q, %v; want %q", data, err, tc.childBytes)
			}
		})
	}
}

func TestImmediateAccountingFailureRetainsUnresolvedReceipt(t *testing.T) {
	f := newPreviewFixture(t)
	execPreviewFixtureSQL(t, f.runner, `
		CREATE TEMP TRIGGER reject_immediate_accounting BEFORE UPDATE OF state ON member_input_operations
		WHEN OLD.state='in_progress' AND NEW.state='accepted'
		BEGIN SELECT RAISE(ABORT, 'injected immediate accounting failure'); END;
	`)
	var child bytes.Buffer
	if _, err := SubmitImmediate(f.runner, f.owner, immediateRequest, func(literal string) (ImmediateEvidence, error) {
		n, err := child.WriteString(literal + "\r")
		return ImmediateEvidence{Written: n, Confirmed: true}, err
	}); err == nil {
		t.Fatal("submission succeeded despite an accounting failure")
	}
	if !f.runner.GetAutocommit() {
		t.Fatal("failed accounting left a transaction active")
	}
	id := assertImmediateRow(t, f.peer, f.owner, "in_progress", "profile", nil)
	replay, err := SubmitImmediate(f.runner, f.owner, immediateRequest, unexpectedImmediateAttempt(t))
	if err != nil || replay.InputID != id || replay.State != "in_progress" || child.String() != "make a plan\r" {
		t.Fatalf("replay = %+v, %v with child bytes %q; want original unresolved receipt %d and one write", replay, err, child.String(), id)
	}
}

func TestImmediateFencesTakeover(t *testing.T) {
	t.Run("stale epoch before reservation", func(t *testing.T) {
		f := newPreviewFixture(t)
		execPreviewFixtureSQL(t, f.peer, "UPDATE member_runs SET owner_epoch=owner_epoch+1 WHERE run_id=1")
		if _, err := SubmitImmediate(f.runner, f.owner, immediateRequest, unexpectedImmediateAttempt(t)); err == nil {
			t.Fatal("a stale runner epoch authorized new input")
		}
		if count := previewRow(t, f.peer, "SELECT count(*) FROM member_input_operations", 1)[0]; count != int64(0) {
			t.Fatalf("stale owner created %v receipts", count)
		}
	})
	t.Run("takeover between write and accounting", func(t *testing.T) {
		f := newPreviewFixture(t)
		reconciler := f.owner
		reconciler.Epoch++
		reconciler.Kind = "reconciler"
		reconciler.StartIdentity = "fixture-reconciler-start"
		var child bytes.Buffer
		got, err := SubmitImmediate(f.runner, f.owner, immediateRequest, func(literal string) (ImmediateEvidence, error) {
			n, err := child.WriteString(literal + "\r")
			if _, takeoverErr := RecoverPreview(f.peer, f.owner, reconciler); !errors.Is(takeoverErr, sqlite3.BUSY) {
				t.Fatalf("recovery during the child attempt = %v; want SQLite busy", takeoverErr)
			}
			return ImmediateEvidence{Written: n, Confirmed: true}, err
		})
		id := assertImmediateRow(t, f.peer, f.owner, "accepted", "profile", nil)
		if err != nil || got.InputID != id || got.State != "accepted" || child.String() != "make a plan\r" {
			t.Fatalf("submission = %+v, %v with child bytes %q; want accepted receipt %d and one write", got, err, child.String(), id)
		}
		if _, err := RecoverPreview(f.peer, f.owner, reconciler); err != nil {
			t.Fatal(err)
		}
		fresh := ImmediateRequest{OperationKey: "exec:stale", Kind: "exec", Literal: "another action"}
		if _, err := SubmitImmediate(f.runner, f.owner, fresh, unexpectedImmediateAttempt(t)); err == nil {
			t.Fatal("prior owner submitted another operation after takeover")
		}
		assertImmediateRow(t, f.peer, f.owner, "accepted", "profile", nil)
	})
}
