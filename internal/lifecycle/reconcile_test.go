package lifecycle

import (
	"errors"
	"fmt"
	"reflect"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/clock"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/ncruces/go-sqlite3"
)

func TestReconcileKeepsOneDeadlineThroughVerifiedSettlementAndRetirement(t *testing.T) {
	f := newReconcileFixture(t)
	other, err := broker.GetInput(f.peer, f.original.InputID+1)
	if err != nil {
		t.Fatal(err)
	}
	evidence := strings.Repeat("é", 1024)
	h := newReconcileHost(t, f, evidence)
	got, err := h.reconcile("submitted")
	if err != nil || !reflect.DeepEqual(got, f.receipt(t)) || !reconcileEvidence(got, evidence) {
		t.Fatalf("reconcile = %+v, %v; want matching committed settlement", got, err)
	}
	h.checkActions("sample", "lock", "health", "query", "reconcile", "retire")
	f.checkLockReleased(t)
	if unchanged, err := broker.GetInput(f.peer, other.InputID); err != nil || !reflect.DeepEqual(unchanged, other) {
		t.Fatalf("unrelated input = %+v, %v; want %+v", unchanged, err, other)
	}

	held := f.acquire(t)
	defer func() {
		if err := held.Close(); err != nil {
			t.Error(err)
		}
	}()
	offline := newReconcileHost(t, f, "replacement reference")
	retry, err := offline.reconcile("submitted")
	if err != nil || !reflect.DeepEqual(retry, got) {
		t.Fatalf("offline retry = %+v, %v; want original receipt %+v", retry, err, got)
	}
	_, err = offline.reconcile("abandoned_uncertain")
	f.checkFailure(t, err, "settled input disposition changed")
	offline.checkActions()
	if err := held.ValidateBinding(f.settings.DatabaseURL, f.target()); err != nil {
		t.Fatal(err)
	}
}

func TestReconcileRequiresMatchingQueryAndDurableSettlementBeforeRetire(t *testing.T) {
	for _, tc := range []struct {
		name, fault, want string
		legs              []string
	}{
		{"query reports different receipt", "wrong query ID", "receipt query has no matching durable input identity", []string{"query"}},
		{"successful acknowledgment without commit", "no settlement", "receipt settlement acknowledgment has no matching durable settlement", []string{"query", "reconcile"}},
		{"settlement has different evidence", "different evidence", "receipt settlement acknowledgment has no matching durable settlement", []string{"query", "reconcile"}},
		{"receipt changes during retirement", "retirement changes evidence", "receipt changed after retirement", []string{"query", "reconcile", "retire"}},
		{"query exhausts inherited deadline", "query expires", "operation exceeded its deadline", []string{"query"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newReconcileFixture(t)
			h := newReconcileHost(t, f, "audit:requested")
			h.fault = tc.fault
			_, err := h.reconcile("submitted")
			f.checkFailure(t, err, tc.want)
			h.checkActions(append([]string{"sample", "lock", "health"}, tc.legs...)...)
			recorded := f.receipt(t)
			switch tc.fault {
			case "different evidence", "retirement changes evidence":
				if !reconcileEvidence(recorded, "audit:other") {
					t.Fatalf("recorded winning receipt = %+v; want competing evidence", recorded)
				}
			default:
				if !reflect.DeepEqual(recorded, f.original) {
					t.Fatalf("refusal changed receipt: %+v", recorded)
				}
			}
			f.checkLockReleased(t)
		})
	}
}

func TestReconcileStopsOnCompetingSettlementAtEachReadBoundary(t *testing.T) {
	for _, tc := range []struct {
		phase   string
		actions []string
	}{
		{"lock", []string{"sample", "lock"}},
		{"health", []string{"sample", "lock", "health"}},
		{"query", []string{"sample", "lock", "health", "query"}},
	} {
		t.Run(tc.phase, func(t *testing.T) {
			f := newReconcileFixture(t)
			h := newReconcileHost(t, f, "audit:requested")
			h.concurrentSettlement = tc.phase
			_, err := h.reconcile("submitted")
			f.checkFailure(t, err, "settlement CAS failed")
			h.checkActions(tc.actions...)
			if row := f.receipt(t); !reconcileEvidence(row, "audit:concurrent") {
				t.Fatalf("competing settlement did not retain the winning evidence: %+v", row)
			}
			f.checkLockReleased(t)
		})
	}
}

func TestReconcileRejectsChangedImmutableReceiptBeforeQuery(t *testing.T) {
	f := newReconcileFixture(t)
	h := newReconcileHost(t, f, "audit:requested")
	h.fault = "changed digest after health"
	_, err := h.reconcile("submitted")
	f.checkFailure(t, err, "receipt immutable input identity changed")
	h.checkActions("sample", "lock", "health")
	recorded := f.receipt(t)
	if recorded.State != f.original.State || recorded.PayloadDigest == f.original.PayloadDigest || recorded.EvidenceRef != nil {
		t.Fatalf("changed input was not preserved without settlement: %+v", recorded)
	}
	f.checkLockReleased(t)
}

func TestReconcileLostCommitReplyDoesNotReissueSettlement(t *testing.T) {
	f := newReconcileFixture(t)
	h := newReconcileHost(t, f, "audit:committed")
	h.fault = "lost settlement reply"
	_, err := h.reconcile("submitted")
	f.checkFailure(t, err, "fixture lost settlement reply")
	h.checkActions("sample", "lock", "health", "query", "reconcile")
	f.checkLockReleased(t)
	settled := f.receipt(t)
	if !reconcileEvidence(settled, h.evidence) {
		t.Fatalf("lost reply obscured the committed receipt: %+v", settled)
	}
	offline := newReconcileHost(t, f, "audit:retry")
	retry, err := offline.reconcile("submitted")
	if err != nil || !reflect.DeepEqual(retry, settled) {
		t.Fatalf("retry = %+v, %v; want the first settlement %+v", retry, err, settled)
	}
	offline.checkActions()
}

func TestReconcileRefusesBadEvidenceAndMissingPlacementBeforeHostWork(t *testing.T) {
	f := newReconcileFixture(t)
	for _, evidence := range []string{"two\nlines", strings.Repeat("é", 1024) + "x"} {
		h := newReconcileHost(t, f, evidence)
		_, err := h.reconcile("submitted")
		f.checkFailure(t, err, "a nonblank evidence reference of 1-2048 UTF-8 bytes without control characters is required")
		h.checkActions()
	}
	pendingExec(t, f.peer, fmt.Sprintf("DELETE FROM member_placements WHERE member_id=%d", f.run.MemberID))
	h := newReconcileHost(t, f, "audit:observed")
	_, err := h.reconcile("submitted")
	f.checkFailure(t, err, "active receipt member requires its recorded placement")
	h.checkActions()
	pendingExec(t, f.peer, fmt.Sprintf("UPDATE members SET status='deregistered' WHERE member_id=%d", f.run.MemberID))
	_, err = h.reconcile("submitted")
	f.checkFailure(t, err, "receipt reconciliation requires the member's live runner; the input stays uncertain")
	h.checkActions()
	if row := f.receipt(t); !reflect.DeepEqual(row, f.original) {
		t.Fatalf("refusals changed the original receipt: %+v", row)
	}
}

type reconcileFixture struct {
	conn, peer *sqlite3.Conn
	settings   InputSettings
	placement  broker.Placement
	run        broker.RunRecord
	original   broker.InputOperation
}

func newReconcileFixture(t *testing.T) reconcileFixture {
	t.Helper()
	conn, path, spec, settings := pendingFixture(t)
	deadline := time.Now().Add(5 * time.Second)
	registered, err := RegisterPendingRun(conn, spec, settings, deadline)
	if err != nil || registered == nil {
		t.Fatalf("register fixture run = %+v, %v", registered, err)
	}
	artifacts, err := artifact.CreateRunArtifacts(conn, registered.Run.RunID, deadline)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := artifacts.Close(); err != nil {
			t.Error(err)
		}
	})
	pendingExec(t, conn, fmt.Sprintf(`
		UPDATE member_runs SET status='running', owner_kind='runner', owner_epoch=2, owner_pid=302,
			owner_start_identity='runner-start', runner_pid=302, runner_start_identity='runner-start' WHERE run_id=%[1]d;
		UPDATE member_placements SET mux_window_id='@2', mux_window_name='worker', mux_pane_id='%%2' WHERE member_id=%[2]d;
		INSERT INTO member_input_operations(run_id, operation_key, kind, payload_digest, state, created_at, updated_at, delivery_method)
		VALUES (%[1]d, 'prompt:reconcile', 'prompt', printf('%%064x',1), 'accepted', 'fixture', 'fixture', 'profile'),
		       (%[1]d, 'prompt:unrelated', 'prompt', printf('%%064x',2), 'in_progress', 'fixture', 'fixture', 'profile');`,
		registered.Run.RunID, registered.Member.MemberID))
	member, err := broker.ActiveMember(conn, registered.Member.MemberID)
	if err != nil || member.Runtime == nil {
		t.Fatalf("read fixture member = %+v, %v", member, err)
	}
	input, err := broker.FindInput(conn, registered.Run.RunID, "prompt:reconcile")
	if err != nil || input == nil {
		t.Fatalf("read fixture receipt = %+v, %v", input, err)
	}
	return reconcileFixture{conn: conn, peer: pendingOpen(t, path), settings: InputSettings{DatabaseURL: "sqlite:///" + path},
		placement: member.Placement, run: member.Runtime.Run, original: *input}
}

func (f reconcileFixture) receipt(t *testing.T) broker.InputOperation {
	t.Helper()
	row, err := broker.GetInput(f.peer, f.original.InputID)
	if err != nil {
		t.Fatal(err)
	}
	return row
}

func (f reconcileFixture) target() panelock.Target {
	return panelock.Target{Backend: f.placement.Backend, MuxSession: f.placement.MuxSession, MuxPaneID: f.placement.MuxPaneID}
}

func (f reconcileFixture) acquire(t *testing.T) *panelock.PaneLock {
	t.Helper()
	lock, err := panelock.TryAcquirePane(f.settings.DatabaseURL, f.target())
	if err != nil || lock == nil {
		t.Fatalf("acquire pane lock = %v, %v", lock, err)
	}
	return lock
}

func (f reconcileFixture) checkLockReleased(t *testing.T) {
	t.Helper()
	if err := f.acquire(t).Close(); err != nil {
		t.Error(err)
	}
}

func (f reconcileFixture) checkFailure(t *testing.T, err error, cause string) {
	t.Helper()
	var failure *InputFailure
	if !errors.As(err, &failure) || failure.Cause == nil || failure.Cause.Error() != cause {
		t.Fatalf("reconciliation failure = %v; want %q with receipt context", err, cause)
	}
	c := failure.Context
	if c.RunID == nil || *c.RunID != f.run.RunID || c.InputID == nil || *c.InputID != f.original.InputID ||
		c.OperationKey == nil || *c.OperationKey != f.original.OperationKey || c.InteractionID != nil {
		t.Fatalf("reconciliation context = %+v; want recorded run, receipt and key", c)
	}
}

func reconcileEvidence(receipt broker.InputOperation, evidence string) bool {
	return receipt.State == "settled" && receipt.Disposition != nil && *receipt.Disposition == "submitted" &&
		receipt.EvidenceRef != nil && *receipt.EvidenceRef == evidence
}

type reconcileHost struct {
	t                    *testing.T
	f                    reconcileFixture
	now, deadline        time.Time
	expiry               uint64
	evidence, fault      string
	concurrentSettlement string
	actions              []string
}

func newReconcileHost(t *testing.T, f reconcileFixture, evidence string) *reconcileHost {
	start := time.Now()
	deadline := start.Add(5 * time.Second)
	return &reconcileHost{t: t, f: f, now: start, deadline: deadline,
		expiry: 1_000_000_000 + uint64(deadline.Sub(start)), evidence: evidence}
}

func (h *reconcileHost) reconcile(disposition broker.InputDisposition) (broker.InputOperation, error) {
	return ReconcileInputWithHost(h.f.conn, h.f.settings, h.f.original.InputID, disposition, h.evidence, h.deadline, h)
}

func (h *reconcileHost) Now() time.Time    { return h.now }
func (h *reconcileHost) WallStamp() string { return "2026-01-01T00:00:01.000000+00:00" }

func (h *reconcileHost) Sample() (clock.Sample, error) {
	h.actions = append(h.actions, "sample")
	return clock.Sample{Before: h.now, After: h.now, MonotonicNS: 1_000_000_000}, nil
}

func (h *reconcileHost) Lock(url string, placement broker.Placement, deadline time.Time) (InputPaneLock, error) {
	h.actions = append(h.actions, "lock")
	if url != h.f.settings.DatabaseURL || !reflect.DeepEqual(placement, h.f.placement) || !deadline.Equal(h.deadline) {
		h.t.Fatalf("lock target = %q, %+v, %v; want the original database, placement and deadline", url, placement, deadline)
	}
	lock := h.f.acquire(h.t)
	h.settleConcurrently("lock")
	return lock, nil
}

func (h *reconcileHost) Health(run broker.RunRecord, deadline time.Time) (control.HealthSnapshot, error) {
	h.actions = append(h.actions, "health")
	h.checkPinned(run, deadline)
	h.settleConcurrently("health")
	if h.fault == "changed digest after health" {
		pendingExec(h.t, h.f.peer, fmt.Sprintf("UPDATE member_input_operations SET payload_digest=printf('%%064x',3) WHERE input_id=%d", h.f.original.InputID))
	}
	return control.HealthSnapshot{Identity: artifact.ControlIdentityFromRun(run), Runner: host.ProcessIdentity{PID: 302, StartIdentity: "runner-start"}}, nil
}

func (h *reconcileHost) Exchange(run broker.RunRecord, req control.InputRequest, deadline time.Time) (control.InputReply, error) {
	h.actions = append(h.actions, req.Action)
	h.checkPinned(run, deadline)
	if req.Kind != "receipt" || !req.Identity.Same(artifact.ControlIdentityFromRun(h.f.run)) || req.ExpiresAtMonoNS != h.expiry || req.Literal != "" {
		h.t.Fatalf("receipt request has wrong identity, absolute expiry or shape: %+v", req)
	}
	id := h.f.original.InputID
	status := "present"
	switch req.Action {
	case "query":
		if req.OperationKey != h.f.original.OperationKey || req.InputID != 0 || req.EvidenceRef != "" {
			h.t.Fatalf("query = %+v; want the original operation key only", req)
		}
		h.settleConcurrently("query")
		if h.fault == "wrong query ID" {
			id++
		}
		if h.fault == "query expires" {
			h.now = deadline
		}
	case "reconcile":
		status = "settled"
		if req.InputID != id || req.OperationKey != "" || req.ExpectedState != h.f.original.State || req.Disposition != "submitted" || req.EvidenceRef != h.evidence {
			h.t.Fatalf("reconcile request does not match the original input and requested settlement: %+v", req)
		}
		switch h.fault {
		case "no settlement":
		case "different evidence":
			h.settle("audit:other")
		default:
			h.settle(h.evidence)
		}
		if h.fault == "lost settlement reply" {
			return control.InputReply{}, errors.New("fixture lost settlement reply")
		}
	case "retire":
		status = "retired"
		if req.InputID != id || req.EvidenceRef != "" || !reconcileEvidence(h.f.receipt(h.t), h.evidence) {
			h.t.Fatalf("retire requested without corresponding durable settlement: %+v", req)
		}
		if h.fault == "retirement changes evidence" {
			pendingExec(h.t, h.f.peer, fmt.Sprintf("UPDATE member_input_operations SET evidence_ref='audit:other' WHERE input_id=%d", id))
		}
	default:
		h.t.Fatalf("unexpected receipt action %q", req.Action)
	}
	return control.InputReply{Receipt: &control.InputReceiptReply{Status: status, InputID: &id}}, nil
}

func (h *reconcileHost) checkPinned(run broker.RunRecord, deadline time.Time) {
	h.t.Helper()
	if !deadline.Equal(h.deadline) || !artifact.ControlIdentityFromRun(run).Same(artifact.ControlIdentityFromRun(h.f.run)) {
		h.t.Fatalf("observed run/deadline = %d, %v; want run %d at %v", run.RunID, deadline, h.f.run.RunID, h.deadline)
	}
	other, err := panelock.TryAcquirePane(h.f.settings.DatabaseURL, h.f.target())
	if other != nil {
		if closeErr := other.Close(); closeErr != nil {
			h.t.Error(closeErr)
		}
	}
	if err != nil || other != nil {
		h.t.Fatalf("competing pane lock = %v, %v during receipt exchange", other, err)
	}
}

func (h *reconcileHost) checkActions(want ...string) {
	h.t.Helper()
	if !slices.Equal(h.actions, want) {
		h.t.Fatalf("reconciliation actions = %v; want %v", h.actions, want)
	}
}

func (h *reconcileHost) settleConcurrently(phase string) {
	if h.concurrentSettlement == phase {
		h.settle("audit:concurrent")
	}
}

func (h *reconcileHost) settle(evidence string) {
	h.t.Helper()
	tx := h.f.peer.Begin()
	defer func() {
		if !h.f.peer.GetAutocommit() {
			if err := tx.Rollback(); err != nil {
				h.t.Error(err)
			}
		}
	}()
	if _, err := broker.SettleOwnedInputInTransaction(h.f.peer, h.f.run.Owner(), h.f.original, "submitted", evidence); err != nil {
		h.t.Fatal(err)
	}
	if err := tx.Commit(); err != nil {
		h.t.Fatal(err)
	}
}
