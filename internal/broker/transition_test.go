package broker

import (
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"strings"
	"testing"
)

func TestEventEvidenceBuildersUseCanonicalIdentityAndDigest(t *testing.T) {
	const identity = `{"backend":"codex","native_version":null,"rule_id":"<élan>","screen_seq":18446744073709551615}`
	digest := fmt.Sprintf("%x", sha256.Sum256([]byte(identity)))
	want := []byte(identity[:len(identity)-1] + `,"evidence_digest":"` + digest + `"}`)
	fromScreen, err := ScreenEvidence("codex", nil, "<élan>", math.MaxUint64)
	if err != nil {
		t.Fatal(err)
	}
	fromRun, err := RunEvidence(RunRecord{Backend: "codex"}, "<élan>", math.MaxUint64)
	if err != nil {
		t.Fatal(err)
	}
	fromMetadata, err := MetadataEvidence(json.RawMessage(`{
		"screen_seq":18446744073709551615,"rule_id":"<élan>","evidence_digest":"stale",
		"native_version":null,"backend":"codex","screen_text":"private fixture text"}`))
	if err != nil {
		t.Fatal(err)
	}
	for _, got := range []json.RawMessage{fromScreen, fromRun, fromMetadata} {
		assertEventViewJSON(t, got, want)
		var decoded struct {
			ScreenSeq uint64 `json:"screen_seq"`
		}
		if err := json.Unmarshal(got, &decoded); err != nil || decoded.ScreenSeq != math.MaxUint64 {
			t.Fatalf("screen sequence lost the exact uint64 boundary: %s, %v", got, err)
		}
		if err := ValidateEvidence(got); err != nil {
			t.Fatal(err)
		}
	}
	version := "1.2.3"
	fromInstalledRun, err := RunEvidence(RunRecord{Backend: "codex", NativeVersion: &version}, "fixture", 0)
	if err != nil {
		t.Fatal(err)
	}
	var decoded struct {
		NativeVersion *string `json:"native_version"`
	}
	if err := json.Unmarshal(fromInstalledRun, &decoded); err != nil || !eventViewValue(decoded.NativeVersion, version) {
		t.Fatalf("run evidence lost its recorded native version: %s, %v", fromInstalledRun, err)
	}
}

func TestEventEvidenceRejectsWrongFieldsTypesAndStaleDigest(t *testing.T) {
	evidence := transitionEvidence("codex")
	stale := json.RawMessage(strings.Replace(string(evidence), `"codex"`, `"claude"`, 1))
	fleetCheckError(t, ValidateEvidence(stale), "invalid stored value for evidence_digest: evidence digest mismatch")
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(evidence, &fields); err != nil {
		t.Fatal(err)
	}
	fields["screen_text"] = json.RawMessage(`"private fixture text"`)
	extra, err := json.Marshal(fields)
	if err != nil {
		t.Fatal(err)
	}
	fleetCheckError(t, ValidateEvidence(extra), "invalid stored value for evidence_json: metadata evidence has exactly its identity fields and digest")
	for _, tc := range []struct{ json, want string }{
		{`{"backend":"codex","native_version":null,"rule_id":"fixture"}`, "invalid stored value for screen_seq: required evidence field"},
		{`{"backend":"codex","native_version":null,"rule_id":"fixture","screen_seq":1.0}`, "invalid stored value for screen_seq: nonnegative sequence required"},
		{`{"backend":"codex","native_version":1,"rule_id":"fixture","screen_seq":0}`, "invalid stored value for native_version: nullable bounded string required"},
	} {
		_, err := MetadataEvidence(json.RawMessage(tc.json))
		fleetCheckError(t, err, tc.want)
	}
	_, err = ScreenEvidence("codex", nil, strings.Repeat("é", 129), 0)
	fleetCheckError(t, err, "invalid stored value for rule_id: bounded evidence identity required")
}

func TestValidateTransitionChecksEnvelopeBeforeScreenCause(t *testing.T) {
	run := RunRecord{RunID: 31, Backend: "codex"}
	episode, class, closeReason := int64(2), InteractionClass("question"), InteractionCloseReason("not_visible")
	base := ObservedTransition{
		RunID: run.RunID, EventSeq: 3, EpisodeSeq: &episode, Kind: "interaction_opened",
		Classification: &class, ObservedAt: eventTime, EvidenceJSON: transitionEvidence(run.Backend),
	}
	if err := ValidateTransition(run, base); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name, want string
		change     func(*ObservedTransition)
	}{
		{"run mismatch before malformed time", "event_seq: run or sequence mismatch", func(v *ObservedTransition) { v.RunID++; v.ObservedAt = "bad" }},
		{"nonpositive event sequence", "event_seq: run or sequence mismatch", func(v *ObservedTransition) { v.EventSeq = 0 }},
		{"invalid calendar date", "observed_at: RFC 3339 timestamp required", func(v *ObservedTransition) { v.ObservedAt = "2026-02-30T00:00:00Z" }},
		{"valid evidence for a different backend", "evidence.backend: backend mismatch", func(v *ObservedTransition) { v.EvidenceJSON = transitionEvidence("claude") }},
		{"unpaired episode", "episode_seq: episode and classification must be paired", func(v *ObservedTransition) { v.Classification = nil }},
		{"missing interaction", "episode_seq: interactive transition requires episode", func(v *ObservedTransition) { v.EpisodeSeq, v.Classification = nil, nil }},
		{"close requires reason", "close_reason: closure reason must match closure event", func(v *ObservedTransition) { v.Kind = "interaction_closed" }},
		{"open with close reason", "close_reason: closure reason must match closure event", func(v *ObservedTransition) { v.CloseReason = &closeReason }},
		{"cause on screen event", "cause_json: screen events carry only post-policy screen evidence", func(v *ObservedTransition) { v.CauseJSON = json.RawMessage(`{}`) }},
		{"episode on lifecycle event", "episode_seq: run-level events have no interaction", func(v *ObservedTransition) { v.Kind = "runner_lost" }},
	} {
		t.Run(tc.name, func(t *testing.T) {
			got := base
			tc.change(&got)
			fleetCheckError(t, ValidateTransition(run, got), "invalid stored value for "+tc.want)
		})
	}
	base.Kind, base.CloseReason = "interaction_closed", &closeReason
	if err := ValidateTransition(run, base); err != nil {
		t.Fatalf("valid close: %v", err)
	}
}

func TestValidateTransitionDistinguishesRunAndDeliveryCauses(t *testing.T) {
	run := RunRecord{RunID: 31, Backend: "codex"}
	base := ObservedTransition{RunID: run.RunID, EventSeq: 3, ObservedAt: eventTime, EvidenceJSON: transitionEvidence(run.Backend)}
	for _, tc := range []struct {
		name        string
		kind        RuntimeEventKind
		cause, want string
	}{
		{"actual exit status", "runner_exited", `{"kind":"native_exit","exit_code":0,"exit_signal":null}`, ""},
		{"native exit without status", "runner_exited", `{"kind":"native_exit","exit_code":null}`, "cause_json: actual native exit status required"},
		{"cause kind for a different lifecycle event", "runner_lost", `{"kind":"native_exit","exit_signal":9}`, "cause_json.kind: cause does not match lifecycle event"},
		{"additional lifecycle field", "runner_lost", `{"kind":"monitor_lost","message":"untyped"}`, "cause_json: unknown lifecycle cause field"},
		{"invalid gap time", "runner_degraded", `{"kind":"storage_recovered","gap_ended_at":42}`, "gap_ended_at: timestamp string required"},
		{"valid delivery result", "input_delivery_result", `{"kind":"input_delivery_result","input_id":71,"stage":"partial","cause":{"kind":"short_write"}}`, ""},
		{"invented delivery stage", "input_delivery_result", `{"kind":"input_delivery_result","input_id":71,"stage":"accepted"}`, "cause_json: a delivery result names its input and its stage"},
		{"wrong uncertain cause shape", "input_delivery_result", `{"kind":"input_delivery_result","input_id":71,"stage":"unknown","cause":{"kind":"short_write","extra":true}}`, "cause_json.cause.kind: a delivery result cause is a recorded uncertain cause"},
		{"valid blocker", "input_delivery_stalled", `{"kind":"input_delivery_stalled","input_id":null,"blocked_by_input_id":71,"waiting_since":"2026-10-26T10:00:00Z"}`, ""},
		{"ambiguous stall", "input_delivery_stalled", `{"kind":"input_delivery_stalled","input_id":72,"blocked_by_input_id":71,"waiting_since":"2026-10-26T10:00:00Z"}`, "cause_json: a stalled record names exactly one waiting input or blocker and its wait start"},
		{"missing nullable slot on stall", "input_delivery_stalled", `{"kind":"input_delivery_stalled","blocked_by_input_id":71,"waiting_since":"2026-10-26T10:00:00Z"}`, "cause_json: stalled delivery record required"},
		{"invalid wait start", "input_delivery_stalled", `{"kind":"input_delivery_stalled","input_id":71,"blocked_by_input_id":null,"waiting_since":"bad"}`, "waiting_since: RFC 3339 timestamp required"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			got := base
			got.Kind, got.CauseJSON = tc.kind, json.RawMessage(tc.cause)
			err := ValidateTransition(run, got)
			if tc.want == "" {
				if err != nil {
					t.Fatal(err)
				}
			} else {
				fleetCheckError(t, err, "invalid stored value for "+tc.want)
			}
		})
	}
}

func TestEventRejectionKeepsSequenceAndSanitizesDiagnostic(t *testing.T) {
	run := RunRecord{RunID: 31, Backend: "codex"}
	episode, class, closeReason := int64(2), InteractionClass("question"), InteractionCloseReason("not_visible")
	rejected := ObservedTransition{RunID: run.RunID, EventSeq: 7, EpisodeSeq: &episode,
		Kind: "interaction_closed", Classification: &class, CloseReason: &closeReason, ObservedAt: eventTime}
	const at = "2026-10-26T10:00:01.000000+00:00"
	replacement, err := EventRejectedTransition(run, rejected, 18, errors.New(" \tbad\n\x7finput\r "), at)
	if err != nil {
		t.Fatal(err)
	}
	if replacement.RunID != rejected.RunID || replacement.EventSeq != rejected.EventSeq || replacement.ObservedAt != at ||
		replacement.Kind != "runner_degraded" || replacement.EpisodeSeq != nil || replacement.Classification != nil || replacement.CloseReason != nil {
		t.Fatalf("invalid replacement envelope: %+v", replacement)
	}
	if !IsEventRejection(replacement) || IsEventRejection(rejected) {
		t.Fatal("replacement detection did not distinguish the rejected event and its replacement")
	}
	assertEventViewJSON(t, replacement.CauseJSON, fmt.Appendf(nil,
		`{"kind":"event_rejected","rejected_kind":"interaction_closed","rejected_observed_at":%q,"error":"bad  input"}`, eventTime))
	wantEvidence, err := ScreenEvidence("codex", nil, "runner-lifecycle", 18)
	if err != nil {
		t.Fatal(err)
	}
	assertEventViewJSON(t, replacement.EvidenceJSON, wantEvidence)
	if err := ValidateTransition(run, replacement); err != nil {
		t.Fatal(err)
	}
	const rawFixture = `{"kind":"event_rejected","rejected_kind":"interaction_closed","rejected_observed_at":"2026-10-26T10:00:00Z","error":"bad\ninput"}`
	replacement.CauseJSON = json.RawMessage(rawFixture)
	fleetCheckError(t, ValidateTransition(run, replacement), "invalid stored value for cause_json.error: a sanitized diagnostic text required")

	prefix := strings.Repeat("x", 510)
	if got := DiagnosticText(prefix + " 界 trailing"); got != prefix || !IsDiagnosticText(got) {
		t.Fatalf("512-byte UTF-8 clipping and trim produced %q", got)
	}
	if IsDiagnosticText(prefix+"界") || IsDiagnosticText(" surrounding ") || IsDiagnosticText("bad\x7finput") {
		t.Fatal("diagnostic validator accepted unbounded, untrimmed or control-containing text")
	}
}

func TestOriginalTransitionRestoresStoredEventShape(t *testing.T) {
	conn, _ := eventFixture(t)
	view := readEventView(t, conn, 51)
	got, err := OriginalTransition(view)
	if err != nil || got.RunID != 31 || got.EventSeq != 1 || got.Kind != "interaction_opened" || got.ObservedAt != eventTime ||
		!eventViewValue(got.EpisodeSeq, 1) || !eventViewValue(got.Classification, "permission_request") || got.CloseReason != nil || got.CauseJSON != nil {
		t.Fatalf("stored interaction reopened as %+v, %v", got, err)
	}
	assertEventViewJSON(t, got.EvidenceJSON, view.Interaction.EvidenceJSON)
	for _, tc := range []struct {
		kind            RuntimeEventKind
		fields, cause   string
		wantCloseReason InteractionCloseReason
	}{
		{"interaction_closed", `"close_reason":"not_visible"`, "", "not_visible"},
		{"runner_lost", `"cause":{"kind":"monitor_lost"}`, `{"kind":"monitor_lost"}`, ""},
		{"input_delivery_result", `"input_id":71,"stage":"partial","cause":{"kind":"short_write"}`,
			`{"kind":"input_delivery_result","input_id":71,"stage":"partial","cause":{"kind":"short_write"}}`, ""},
		{"input_delivery_result", `"input_id":71,"stage":"submitted"`,
			`{"kind":"input_delivery_result","input_id":71,"stage":"submitted"}`, ""},
		{"input_delivery_stalled", `"input_id":null,"blocked_by_input_id":72,"waiting_since":"2026-10-26T10:00:00Z"`,
			`{"kind":"input_delivery_stalled","input_id":null,"blocked_by_input_id":72,"waiting_since":"2026-10-26T10:00:00Z"}`, ""},
	} {
		view.Event.Kind = tc.kind
		view.Event.PayloadJSON = fmt.Appendf(nil, `{"evidence":%s,%s}`, got.EvidenceJSON, tc.fields)
		if tc.kind != "interaction_closed" {
			view.Interaction = nil
		}
		original, err := OriginalTransition(view)
		if err != nil || original.Kind != tc.kind || original.RunID != 31 || original.EventSeq != 1 {
			t.Fatalf("restore %s: %+v, %v", tc.kind, original, err)
		}
		if tc.wantCloseReason != "" {
			if !eventViewValue(original.CloseReason, tc.wantCloseReason) || !eventViewValue(original.EpisodeSeq, 1) || original.CauseJSON != nil {
				t.Fatalf("restored interaction close = %+v", original)
			}
		} else {
			if original.CloseReason != nil || original.EpisodeSeq != nil || original.Classification != nil {
				t.Fatalf("restored run event has interaction metadata: %+v", original)
			}
			assertEventViewJSON(t, original.CauseJSON, []byte(tc.cause))
		}
		assertEventViewJSON(t, original.EvidenceJSON, got.EvidenceJSON)
	}
}

func TestLatestEventSeqUsesRunAndCallerTransaction(t *testing.T) {
	conn, _ := eventFixture(t)
	if got, err := LatestEventSeq(conn, 32); err != nil || got != nil {
		t.Fatalf("run with no events = %v, %v; want nil, nil", got, err)
	}
	tx := conn.Begin()
	t.Cleanup(func() {
		if !conn.GetAutocommit() {
			if err := tx.Rollback(); err != nil {
				t.Error(err)
			}
		}
	})
	eventExec(t, conn, `INSERT INTO member_runtime_events(event_id,run_id,event_seq,kind,observed_at,payload_json,archive_reason)
		VALUES(52,31,8,'runner_degraded','fixture','{}','member_inactive'),
		      (53,31,3,'runner_lost','fixture','{}','member_inactive'),
		      (54,32,99,'runner_lost','fixture','{}','member_inactive');`)
	if got, err := LatestEventSeq(conn, 31); err != nil || !eventViewValue(got, 8) || conn.GetAutocommit() {
		t.Fatalf("latest sequence inside transaction = %v, %v, autocommit %t; want 8 and an open transaction", got, err, conn.GetAutocommit())
	}
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	if got, err := LatestEventSeq(conn, 31); err != nil || !eventViewValue(got, 1) {
		t.Fatalf("latest after rollback = %v, %v; want the committed sequence 1", got, err)
	}
}

func transitionEvidence(backend string) json.RawMessage {
	identity := fmt.Sprintf(`{"backend":%q,"native_version":null,"rule_id":"fixture","screen_seq":1}`, backend)
	return fmt.Appendf(nil, `%s,"evidence_digest":"%x"}`, identity[:len(identity)-1], sha256.Sum256([]byte(identity)))
}
