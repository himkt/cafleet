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

const permissionClientToken = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

type permissionClientFixture struct {
	conn, peer *sqlite3.Conn
	settings   InputSettings
	run        broker.RunRecord
	placement  broker.Placement
	opening    broker.RuntimeEventRecord
	start      time.Time
	deadline   time.Time
}

func newPermissionClientFixture(t *testing.T, classification broker.InteractionClass) permissionClientFixture {
	t.Helper()
	conn, path, member, settings := pendingFixture(t)
	start := time.Now()
	deadline := start.Add(3 * time.Second)
	pending, err := RegisterPendingRun(conn, member, settings, deadline)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := artifact.CreateRunArtifacts(conn, pending.Run.RunID, deadline); err != nil {
		t.Fatal(err)
	}
	pendingExec(t, conn, fmt.Sprintf(`
UPDATE member_placements SET mux_window_id='@4',mux_window_name='worker',mux_pane_id='%%9' WHERE member_id=%d;
UPDATE member_runs SET status='running',owner_kind='runner',owner_epoch=2,owner_pid=401,owner_start_identity='runner-start',
    runner_pid=401,runner_start_identity='runner-start',child_pid=402,child_start_identity='child-start',
    started_at='2026-01-01T00:00:00Z' WHERE run_id=%d;
`, pending.Member.MemberID, pending.Run.RunID))
	run, err := broker.GetRun(conn, pending.Run.RunID)
	if err != nil {
		t.Fatal(err)
	}
	record, err := broker.GetMember(conn, run.MemberID, run.FleetID)
	if err != nil || record == nil {
		t.Fatalf("read permission member: %v", err)
	}
	evidence, err := broker.ScreenEvidence(run.Backend, run.NativeVersion, "codex-exec-approval", 1)
	if err != nil {
		t.Fatal(err)
	}
	opening, inserted, err := broker.PersistTransition(conn, run.Owner(), broker.ObservedTransition{
		RunID: run.RunID, EventSeq: 1, EpisodeSeq: new(int64(1)), Classification: &classification,
		Kind: "interaction_opened", ObservedAt: "2026-01-01T00:00:01Z", EvidenceJSON: evidence,
	}, broker.PersistenceLive)
	if err != nil || !inserted || opening.MessageID == nil || opening.InteractionID == nil {
		t.Fatalf("persist inbox opening: %+v, inserted=%v, err=%v", opening, inserted, err)
	}
	databaseURL := "sqlite:///" + settings.DatabaseIdentity.CanonicalPath()
	return permissionClientFixture{
		conn: conn, peer: pendingOpen(t, path), settings: InputSettings{DatabaseURL: databaseURL},
		run: run, placement: record.Placement, opening: opening, start: start, deadline: deadline,
	}
}

func (f permissionClientFixture) inspectInput() PermissionInspectInput {
	return PermissionInspectInput{InteractionID: *f.opening.InteractionID, EventID: f.opening.EventID,
		DirectorMemberID: f.run.DirectorMemberID}
}

func (f permissionClientFixture) respondInput() PermissionRespondInput {
	return PermissionRespondInput{InteractionID: *f.opening.InteractionID, EventID: f.opening.EventID,
		DirectorMemberID: f.run.DirectorMemberID, ExpectedRunID: f.run.RunID, ExpectedOwnerEpoch: f.run.OwnerEpoch,
		RequestToken: permissionClientToken, Decision: new("deny")}
}

func (f permissionClientFixture) closeInteraction(t *testing.T, classification broker.InteractionClass) {
	t.Helper()
	evidence, err := broker.ScreenEvidence(f.run.Backend, f.run.NativeVersion, "codex-exec-approval", 2)
	if err != nil {
		t.Fatal(err)
	}
	_, inserted, err := broker.PersistTransition(f.peer, f.run.Owner(), broker.ObservedTransition{
		RunID: f.run.RunID, EventSeq: 2, EpisodeSeq: new(int64(1)), Classification: &classification,
		Kind: "interaction_closed", ObservedAt: "2026-01-01T00:00:02Z", EvidenceJSON: evidence,
		CloseReason: new(broker.InteractionCloseReason("not_visible")),
	}, broker.PersistenceLive)
	if err != nil || !inserted {
		t.Fatalf("persist interaction closure: inserted=%v, err=%v", inserted, err)
	}
}

func (f permissionClientFixture) inspectionReply(t *testing.T, request control.InputRequest, visible bool, wrongEvidenceVersion bool) control.InputReply {
	t.Helper()
	class, visibility, capability := `"permission_request"`, "visible", "tested"
	promptFields := `"answer_rule_id":"codex-exec-approval","answer_capability":"tested","capability_reason":null,` +
		`"supported_decisions":["allow","deny"],"supported_choices":[],"request_token":"` + permissionClientToken + `"`
	if !visible {
		class, visibility, capability = "null", "not_visible", "unknown"
		promptFields = `"answer_rule_id":null,"answer_capability":"unknown","capability_reason":"request not visible",` +
			`"supported_decisions":[],"supported_choices":[],"request_token":null`
	}
	version := f.run.NativeVersion
	if wrongEvidenceVersion {
		version = new("9.9.9")
	}
	evidence, err := broker.ScreenEvidence(f.run.Backend, version, "codex-exec-approval", 3)
	if err != nil {
		t.Fatal(err)
	}
	body := fmt.Sprintf(`{"protocol_version":3,"result":{"kind":"inspection","request":{`+
		`"event_id":%d,"message_id":%d,"member_id":%d,"fleet_id":%d,"director_member_id":%d,"run_id":%d,"owner_epoch":%d,`+
		`"interaction_id":%d,"episode_seq":1,"classification":%s,"visibility":%q,"backend":%q,"native_version":%q,`+
		`%s,"output_seq":3,"evidence":%s}}}`,
		f.opening.EventID, *f.opening.MessageID, f.run.MemberID, f.run.FleetID, f.run.DirectorMemberID, f.run.RunID, f.run.OwnerEpoch,
		*f.opening.InteractionID, class, visibility, f.run.Backend, *f.run.NativeVersion, promptFields, evidence)
	reply, err := control.DecodeInputReply([]byte(body), request)
	if err != nil {
		t.Fatalf("decode fixture inspection (%s): %v", capability, err)
	}
	return reply
}

func (f permissionClientFixture) responseReply(t *testing.T, request control.InputRequest) control.InputReply {
	t.Helper()
	body := fmt.Sprintf(`{"protocol_version":3,"result":{"kind":"permission_response","response":{"status":"accepted",`+
		`"member_id":%d,"run_id":%d,"owner_epoch":%d,"interaction_id":%d,"event_id":%d,`+
		`"decision":"deny","choice":null,"stage":"submitted","output_seq":null,"reason":null}}}`,
		f.run.MemberID, f.run.RunID, f.run.OwnerEpoch, *f.opening.InteractionID, f.opening.EventID)
	reply, err := control.DecodeInputReply([]byte(body), request)
	if err != nil {
		t.Fatalf("decode fixture response: %v", err)
	}
	return reply
}

type permissionClientHost struct {
	t           *testing.T
	fixture     permissionClientFixture
	kind        string
	held        bool
	actions     []string
	afterHealth func()
	answer      func(control.InputRequest) control.InputReply
}

func (h *permissionClientHost) Now() time.Time    { return h.fixture.start }
func (h *permissionClientHost) WallStamp() string { return "2026-01-01T00:00:03Z" }
func (h *permissionClientHost) Sample() (clock.Sample, error) {
	return clock.Sample{Before: h.fixture.start, After: h.fixture.start, MonotonicNS: 5_000_000_000}, nil
}

func (h *permissionClientHost) Lock(url string, placement broker.Placement, deadline time.Time) (InputPaneLock, error) {
	h.t.Helper()
	if h.held || url != h.fixture.settings.DatabaseURL || !reflect.DeepEqual(placement, h.fixture.placement) || !deadline.Equal(h.fixture.deadline) {
		h.t.Fatal("permission lock did not select the original database, placement and deadline")
	}
	h.held = true
	h.actions = append(h.actions, "lock")
	return h, nil
}

func (h *permissionClientHost) ValidateBinding(url string, target panelock.Target) error {
	placement := h.fixture.placement
	if !h.held || url != h.fixture.settings.DatabaseURL ||
		!reflect.DeepEqual(target, panelock.Target{Backend: placement.Backend, MuxSession: placement.MuxSession, MuxPaneID: placement.MuxPaneID}) {
		return errors.New("permission lock binding changed")
	}
	return nil
}

func (h *permissionClientHost) Release() error {
	return errors.New("permission client released its lock before the response")
}
func (h *permissionClientHost) ReacquireWithin(time.Time) (bool, error) {
	return false, errors.New("permission client attempted to reacquire its lock")
}
func (h *permissionClientHost) Close() error {
	if !h.held {
		return errors.New("permission client closed a lock it did not hold")
	}
	h.held = false
	h.actions = append(h.actions, "close")
	return nil
}

func (h *permissionClientHost) Health(run broker.RunRecord, deadline time.Time) (control.HealthSnapshot, error) {
	h.t.Helper()
	h.assertOwnedLeg(run, deadline)
	h.actions = append(h.actions, "health")
	if h.afterHealth != nil {
		h.afterHealth()
	}
	return control.HealthSnapshot{
		Identity: artifact.ControlIdentityFromRun(run),
		Runner:   host.ProcessIdentity{PID: 401, StartIdentity: "runner-start"},
		Child:    &host.ProcessIdentity{PID: 402, StartIdentity: "child-start"},
	}, nil
}

func (h *permissionClientHost) Exchange(run broker.RunRecord, request control.InputRequest, deadline time.Time) (control.InputReply, error) {
	h.t.Helper()
	h.assertOwnedLeg(run, deadline)
	h.actions = append(h.actions, "exchange")
	if !request.Identity.Same(artifact.ControlIdentityFromRun(h.fixture.run)) || request.ExpiresAtMonoNS != 8_000_000_000 ||
		request.Kind != h.kind || request.InteractionID != *h.fixture.opening.InteractionID || request.EventID != h.fixture.opening.EventID {
		h.t.Fatal("permission request lost its bound target, original expiration or operation")
	}
	if h.kind == "permission_respond" {
		if request.RequestToken != permissionClientToken || request.Decision == nil || *request.Decision != "deny" || request.Choice != nil {
			h.t.Fatal("response changed the selected answer or request token")
		}
	} else if request.RequestToken != "" || request.Decision != nil || request.Choice != nil {
		h.t.Fatal("inspection carried a response field")
	}
	if h.answer == nil {
		h.t.Fatal("unexpected exchange after permission validation should have failed")
	}
	return h.answer(request), nil
}

func (h *permissionClientHost) assertOwnedLeg(run broker.RunRecord, deadline time.Time) {
	h.t.Helper()
	if !h.held || !deadline.Equal(h.fixture.deadline) || run.Owner() != h.fixture.run.Owner() {
		h.t.Fatal("permission operation did not retain its lock, original deadline and owner")
	}
}

func (h *permissionClientHost) assertActions(want ...string) {
	h.t.Helper()
	if h.held || !slices.Equal(h.actions, want) {
		h.t.Fatalf("host actions = %v, lock held = %v; want %v and closed lock", h.actions, h.held, want)
	}
	stmt, _, err := h.fixture.conn.Prepare("SELECT COUNT(*) FROM member_input_operations")
	if err != nil {
		h.t.Fatal(err)
	}
	defer stmt.Close()
	if !stmt.Step() || stmt.ColumnInt64(0) != 0 {
		h.t.Fatal("permission operation created an ordinary input receipt")
	}
}

func assertPermissionClientError(t *testing.T, err error, cause string, fixture permissionClientFixture) {
	t.Helper()
	var failure *InputFailure
	if !errors.As(err, &failure) || failure.Cause == nil || failure.Cause.Error() != cause ||
		failure.Context.RunID == nil || *failure.Context.RunID != fixture.run.RunID ||
		failure.Context.InteractionID == nil || *failure.Context.InteractionID != *fixture.opening.InteractionID {
		t.Fatalf("permission failure = %v; want %q with the current run and interaction context", err, cause)
	}
	if strings.Contains(err.Error(), permissionClientToken) {
		t.Fatal("permission error exposed the request token")
	}
}

func TestPermissionClientInspectionUsesDurableClassificationAndEvidence(t *testing.T) {
	for _, tc := range []struct {
		name           string
		classification broker.InteractionClass
		visible        bool
		missing        []MissingEvidence
	}{
		{"visible permission request", "permission_request", true,
			[]MissingEvidence{"operation", "arguments", "cwd", "environment", "targets", "effects", "choice_scope"}},
		{"unavailable durable question", "question", false, nil},
	} {
		t.Run(tc.name, func(t *testing.T) {
			f := newPermissionClientFixture(t, tc.classification)
			h := &permissionClientHost{t: t, fixture: f, kind: "permission_inspect"}
			var expected *control.InputInspection
			h.answer = func(request control.InputRequest) control.InputReply {
				reply := f.inspectionReply(t, request, tc.visible, false)
				expected = reply.Inspection
				return reply
			}
			reply, missing, err := InspectPermissionWithHost(f.conn, f.settings, f.inspectInput(), f.deadline, h)
			if err != nil || expected == nil || !reflect.DeepEqual(reply, *expected) || !slices.Equal(missing, tc.missing) {
				t.Fatalf("inspection differs from the bound reply, missing evidence %v, error %v", missing, err)
			}
			h.assertActions("lock", "health", "exchange", "close")
		})
	}
}

func TestPermissionClientRevalidatesAssociationAfterHealth(t *testing.T) {
	f := newPermissionClientFixture(t, "permission_request")
	h := &permissionClientHost{t: t, fixture: f, kind: "permission_inspect"}
	h.afterHealth = func() {
		pendingExec(t, f.peer, fmt.Sprintf("UPDATE messages SET text=' '||text WHERE message_id=%d", *f.opening.MessageID))
	}
	_, _, err := InspectPermissionWithHost(f.conn, f.settings, f.inspectInput(), f.deadline, h)
	assertPermissionClientError(t, err, "invalid stored value for message_id: event/message association mismatch", f)
	h.assertActions("lock", "health", "close")
}

func TestPermissionClientRejectsValidEvidenceForAnotherNativeVersion(t *testing.T) {
	f := newPermissionClientFixture(t, "permission_request")
	h := &permissionClientHost{t: t, fixture: f, kind: "permission_inspect"}
	h.answer = func(request control.InputRequest) control.InputReply {
		return f.inspectionReply(t, request, true, true)
	}
	_, _, err := InspectPermissionWithHost(f.conn, f.settings, f.inspectInput(), f.deadline, h)
	assertPermissionClientError(t, err, "permission inspection evidence identity mismatch", f)
	h.assertActions("lock", "health", "exchange", "close")
}

func TestPermissionClientRefusesStaleResponseOwnerBeforeLock(t *testing.T) {
	f := newPermissionClientFixture(t, "permission_request")
	h := &permissionClientHost{t: t, fixture: f, kind: "permission_respond"}
	input := f.respondInput()
	input.ExpectedOwnerEpoch++
	_, err := RespondPermissionWithHost(f.conn, f.settings, input, f.deadline, h)
	assertPermissionClientError(t, err, "permission owner epoch changed", f)
	h.assertActions()
}

func TestPermissionClientResponseRevalidatesOwnerAfterExchange(t *testing.T) {
	f := newPermissionClientFixture(t, "permission_request")
	h := &permissionClientHost{t: t, fixture: f, kind: "permission_respond"}
	h.answer = func(request control.InputRequest) control.InputReply {
		pendingExec(t, f.peer, fmt.Sprintf("UPDATE member_runs SET owner_epoch=owner_epoch+1 WHERE run_id=%d", f.run.RunID))
		return f.responseReply(t, request)
	}
	_, err := RespondPermissionWithHost(f.conn, f.settings, f.respondInput(), f.deadline, h)
	assertPermissionClientError(t, err, "invalid stored value for member_runs.owner: stale ownership token", f)
	h.assertActions("lock", "health", "exchange", "close")
}

func TestPermissionClientAllowsItsOwnClosureOnlyForResponse(t *testing.T) {
	for _, kind := range []string{"permission_inspect", "permission_respond"} {
		t.Run(kind, func(t *testing.T) {
			f := newPermissionClientFixture(t, "permission_request")
			h := &permissionClientHost{t: t, fixture: f, kind: kind}
			var expected *control.InputPermissionResponse
			h.answer = func(request control.InputRequest) control.InputReply {
				f.closeInteraction(t, "permission_request")
				if kind == "permission_inspect" {
					return f.inspectionReply(t, request, true, false)
				}
				reply := f.responseReply(t, request)
				expected = reply.PermissionResponse
				return reply
			}
			if kind == "permission_inspect" {
				_, _, err := InspectPermissionWithHost(f.conn, f.settings, f.inspectInput(), f.deadline, h)
				assertPermissionClientError(t, err, "permission inspection current event/interaction/message mismatch", f)
			} else {
				reply, err := RespondPermissionWithHost(f.conn, f.settings, f.respondInput(), f.deadline, h)
				if err != nil || expected == nil || !reflect.DeepEqual(reply, *expected) {
					t.Fatalf("response did not survive its committed closure: %v", err)
				}
			}
			event, err := broker.GetEvent(f.conn, f.opening.EventID)
			if err != nil || event.Interaction == nil || event.Interaction.ClosedAt == nil {
				t.Fatalf("committed closure missing: %v", err)
			}
			h.assertActions("lock", "health", "exchange", "close")
		})
	}
}
