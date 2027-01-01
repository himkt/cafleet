package authority

import (
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet"
	"github.com/ncruces/go-sqlite3"
)

func TestAnswerAdmissionChecksDurableEpisode(t *testing.T) {
	for _, test := range []struct{ name, change string }{
		{"opening event archived", "UPDATE member_runtime_events SET message_id=NULL,archive_reason='head_not_ready'"},
		{"event is not an opening", "UPDATE member_runtime_events SET kind='interaction_closed'"},
		{"event loses interaction link", "UPDATE member_runtime_events SET interaction_id=NULL"},
		{"inbox message changed", "INSERT INTO messages SELECT 5,from_member_id,to_member_id,created_at,status_state,status_timestamp,text,NULL FROM messages WHERE message_id=4; UPDATE member_runtime_events SET message_id=5"},
		{"episode sequence changed", "UPDATE member_interactions SET episode_seq=2"},
		{"interaction closed", "UPDATE member_interactions SET closed_at='2026-10-26T17:01:00Z',close_reason='not_visible'"},
		{"opening rule changed", "UPDATE member_runtime_events SET payload_json=json_set(payload_json,'$.evidence.rule_id','other-rule')"},
		{"Director inactive", "UPDATE members SET status='deregistered' WHERE member_id=1"},
		{"owner epoch advanced", "UPDATE member_runs SET owner_epoch=2"},
		{"database identity changed", "UPDATE runtime_database_identity SET instance_id=CASE WHEN instance_id=printf('%032x',0) THEN printf('%032x',1) ELSE printf('%032x',0) END"},
	} {
		t.Run(test.name, func(t *testing.T) {
			f := newAnswerFixture(t)
			response := f.response()
			authorityExec(t, f.conn, test.change)
			if _, err := f.controller.Respond(response, f.live, f.deadline()); err == nil {
				t.Fatal("response retained authority after the durable binding changed")
			}
			f.forbidWrite()
			view, err := f.controller.Inspect(f.live, f.freshDrain(), f.deadline())
			if err == nil && (view.Token != "" || len(view.Keys) != 0) {
				t.Fatalf("inspection exposed authority for a changed episode: %+v", view)
			}
			f.assertNoReceipts()
		})
	}
}

func TestAnswerAdmissionRejectsStaleAuthority(t *testing.T) {
	for _, test := range []struct {
		name   string
		change func(*answerFixture, *Response)
	}{
		{"wrong token", func(_ *answerFixture, r *Response) { r.Token = strings.Repeat("5a", 32) }},
		{"wrong Director", func(_ *answerFixture, r *Response) { r.DirectorID++ }},
		{"wrong event", func(_ *answerFixture, r *Response) { r.EventID++ }},
		{"wrong interaction", func(_ *answerFixture, r *Response) { r.InteractionID++ }},
		{"wrong owner epoch", func(_ *answerFixture, r *Response) { r.Owner.Epoch++ }},
		{"wrong launch nonce", func(_ *answerFixture, r *Response) { r.Owner.Nonce = strings.Repeat("1a", 32) }},
		{"wrong database", func(_ *answerFixture, r *Response) { r.Owner.DatabaseIdentityJSON = `{}` }},
		{"manual activity", func(f *answerFixture, _ *Response) { f.live.Human++ }},
		{"pointer activity", func(f *answerFixture, _ *Response) { f.live.Pointer++ }},
		{"observation gap", func(f *answerFixture, _ *Response) { f.live.Gap++ }},
		{"changed request", func(f *answerFixture, _ *Response) { f.changeRequest("other operation", "deny") }},
	} {
		t.Run(test.name, func(t *testing.T) {
			f := newAnswerFixture(t)
			response := f.response()
			test.change(f, &response)
			if _, err := f.controller.Respond(response, f.live, f.deadline()); err == nil {
				t.Fatal("stale response was admitted")
			}
			f.forbidWrite()
			f.assertOriginalLink()
		})
	}
}

func TestAnswerCompetingRequestAndLostResponse(t *testing.T) {
	f := newAnswerFixture(t)
	response := f.response()
	competing := response
	competing.Key = AnswerKey{Decision: "allow"}
	f.admit(response)
	f.respond(competing, Held, ZeroBytes, "another programmatic input is pending")

	var child answerChild
	f.advance(&child, f.freshDrain(), WriteResult{Kind: WriteCount, Count: 1}, Pending, ZeroBytes, "")
	if child.bytes != "h" {
		t.Fatalf("child bytes before focus changed = %q, want h", child.bytes)
	}
	f.forbidWrite()
	f.changeRequest(f.live.Request.Semantic, "deny")
	f.advance(&child, f.freshDrain(), WriteResult{Kind: WriteCount, Count: 3}, Accepted, Submitted, "")

	f.respond(response, Rejected, ZeroBytes, "an answer was already sent for this episode")
	f.respond(competing, Rejected, ZeroBytes, "an answer was already sent for this episode")
	f.forbidWrite()
	child.assert(t, "hok\r", "h", "ok\r")
	f.assertOriginalLink()
}

func TestAnswerRequiresFreshDrainAndWriteAdmission(t *testing.T) {
	f := newAnswerFixture(t)
	reply, err := f.controller.Inspect(f.live, Drain{}, f.deadline())
	if err != nil || reply.Token != "" || len(reply.Keys) != 0 {
		t.Fatalf("inspection without drain = %+v, %v", reply, err)
	}
	f.admit(f.response())
	for _, test := range []struct {
		name   string
		change func(*Drain)
	}{
		{"unfinished drain", func(d *Drain) { d.Complete = false }},
		{"pending terminal output", func(d *Drain) { d.Quiescent = false }},
		{"unhealthy observation", func(d *Drain) { d.Healthy = false }},
		{"stale output sequence", func(d *Drain) { d.OutputSeq-- }},
	} {
		t.Run(test.name, func(t *testing.T) {
			drain := f.freshDrain()
			test.change(&drain)
			f.awaitWriteAuthority(drain)
		})
	}
	lock := openAuthorityDB(t, f.path)
	authorityExec(t, lock, "BEGIN IMMEDIATE")
	drain := f.freshDrain()
	f.awaitWriteAuthority(drain)
	authorityExec(t, lock, "ROLLBACK")
	f.awaitWriteAuthority(drain)

	var child answerChild
	drain = f.freshDrain()
	f.advance(&child, drain, WriteResult{Kind: WriteRetryZero}, Pending, ZeroBytes, "")
	f.awaitWriteAuthority(drain)
	f.advance(&child, f.freshDrain(), WriteResult{Kind: WriteCount, Count: 1}, Pending, ZeroBytes, "")
	f.changeRequest(f.live.Request.Semantic, "deny")
	f.advance(&child, f.freshDrain(), WriteResult{Kind: WriteCount, Count: 3}, Accepted, Submitted, "")
	child.assert(t, "hok\r", "h", "h", "ok\r")
	f.assertOriginalLink()
}

func TestAnswerStopsWhenAuthorityChangesBeforeWrite(t *testing.T) {
	for _, test := range []struct {
		name   string
		change func(*answerFixture)
	}{
		{"owner taken over", func(f *answerFixture) {
			other := openAuthorityDB(f.t, f.path)
			authorityExec(f.t, other, "UPDATE member_runs SET owner_epoch=2,owner_kind='reconciler',owner_pid=701,owner_start_identity='fixture:701',status='recovering'")
		}},
		{"event loses inbox linkage", func(f *answerFixture) {
			authorityExec(f.t, f.conn, "UPDATE member_runtime_events SET message_id=NULL,archive_reason='head_not_ready'")
		}},
		{"deadline reached", func(f *answerFixture) { f.now = f.deadline() }},
		{"human input observed", func(f *answerFixture) { f.live.Human++ }},
	} {
		t.Run(test.name, func(t *testing.T) {
			for _, written := range []bool{false, true} {
				name := "before first stage"
				if written {
					name = "before final stage"
				}
				t.Run(name, func(t *testing.T) {
					f := newAnswerFixture(t)
					f.admit(f.response())
					var child answerChild
					if written {
						f.advance(&child, f.freshDrain(), WriteResult{Kind: WriteCount, Count: 1}, Pending, ZeroBytes, "")
						f.changeRequest(f.live.Request.Semantic, "deny")
					}
					test.change(f)
					reply, err := f.forbidWriteWithDrain(f.freshDrain())
					if written {
						if err != nil || reply.Status != Uncertain || reply.Progress != Partial {
							t.Fatalf("interrupted answer = %+v, %v; want uncertain partial", reply, err)
						}
						child.assert(t, "h", "h")
					} else {
						if err == nil {
							t.Fatalf("loss of authority before first byte = %+v; want an error", reply)
						}
						child.assert(t, "")
					}
					f.assertNoReceipts()
				})
			}
		})
	}
}

func TestAnswerLeavesEnterUnwrittenAfterUnrelatedFocus(t *testing.T) {
	f := newAnswerFixture(t)
	response := f.response()
	f.admit(response)
	var child answerChild
	f.advance(&child, f.freshDrain(), WriteResult{Kind: WriteCount, Count: 1}, Pending, ZeroBytes, "")
	f.changeRequest("another operation", "deny")
	reply, err := f.forbidWriteWithDrain(f.freshDrain())
	if err != nil || reply.Status != Uncertain || reply.Progress != Partial {
		t.Fatalf("altered prompt settled as %+v, %v; want uncertain partial", reply, err)
	}
	f.respond(response, Rejected, ZeroBytes, "an answer was already sent for this episode")
	child.assert(t, "h", "h")
	f.assertOriginalLink()
}

func TestAnswerRequiresFirstStageFocus(t *testing.T) {
	f := newAnswerFixture(t)
	f.changeRequest(f.live.Request.Semantic, "deny")
	response := f.response()
	response.Key = AnswerKey{Decision: "allow"}
	f.admit(response)
	if reply, err := f.forbidWriteWithDrain(f.freshDrain()); err == nil {
		t.Fatalf("answer with unmet first gate = %+v; want an error", reply)
	}
	f.assertOriginalLink()
}

func TestAnswerSettlementDistinguishesZeroPartialAndUnknown(t *testing.T) {
	t.Run("zero-byte failure leaves episode answerable", func(t *testing.T) {
		f := newAnswerFixture(t)
		response := f.response()
		f.admit(response)
		var child answerChild
		failure := errors.New("terminal write failed")
		if _, err := f.controller.Advance(f.live, f.freshDrain(), child.write(WriteResult{Kind: WriteFailedZero, Err: failure})); err == nil {
			t.Fatal("terminal zero-byte failure returned no error")
		}
		child.assert(t, "", "h")
		f.admit(response)
		f.advance(&child, f.freshDrain(), WriteResult{Kind: WriteCount, Count: 1}, Pending, ZeroBytes, "")
		f.changeRequest(f.live.Request.Semantic, "deny")
		f.advance(&child, f.freshDrain(), WriteResult{Kind: WriteCount, Count: 3}, Accepted, Submitted, "")
		child.assert(t, "hok\r", "h", "h", "ok\r")
		f.assertOriginalLink()
	})
	t.Run("short final write leaves tail unwritten", func(t *testing.T) {
		f := newAnswerFixture(t)
		response := f.response()
		f.admit(response)
		var child answerChild
		f.advance(&child, f.freshDrain(), WriteResult{Kind: WriteCount, Count: 1}, Pending, ZeroBytes, "")
		f.changeRequest(f.live.Request.Semantic, "deny")
		f.advance(&child, f.freshDrain(), WriteResult{Kind: WriteCount, Count: 1}, Uncertain, Partial, "short_write")
		f.respond(response, Rejected, ZeroBytes, "an answer was already sent for this episode")
		f.forbidWrite()
		child.assert(t, "ho", "h", "ok\r")
		f.assertOriginalLink()
	})
	t.Run("unknown write consumes the episode", func(t *testing.T) {
		f := newAnswerFixture(t)
		response := f.response()
		f.admit(response)
		var child answerChild
		f.advance(&child, f.freshDrain(), WriteResult{Kind: WriteUnknown}, Uncertain, Unknown, "write_failed")
		f.respond(response, Rejected, ZeroBytes, "an answer was already sent for this episode")
		f.forbidWrite()
		child.assert(t, "", "h")
		f.assertOriginalLink()
	})
}

type answerFixture struct {
	t          *testing.T
	path       string
	conn       *sqlite3.Conn
	controller *Controller
	owner      Owner
	live       Observation
	now        time.Time
}

func newAnswerFixture(t *testing.T) *answerFixture {
	t.Helper()
	path := filepath.Join(t.TempDir(), "authority.db")
	conn := openAuthorityDB(t, path)
	authorityExec(t, conn, string(cafleet.SchemaSQL))
	authorityExec(t, conn, "INSERT INTO cafleet_database VALUES(1,?)", cafleet.Version)
	path, err := filepath.EvalSymlinks(path)
	if err != nil {
		t.Fatal(err)
	}
	file, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	stat := file.Sys().(*syscall.Stat_t)
	identity, err := json.Marshal(map[string]any{
		"canonical_path": path,
		"instance_id":    authorityValue(t, conn, "SELECT instance_id FROM runtime_database_identity"),
		"device":         uint64(stat.Dev),
		"inode":          uint64(stat.Ino),
	})
	if err != nil {
		t.Fatal(err)
	}
	owner := Owner{
		RunID: 1, Epoch: 1, PID: 700, Kind: "runner", StartIdentity: "fixture:700",
		Nonce: strings.Repeat("ab", 32), Backend: "codex", DatabaseIdentityJSON: string(identity),
	}
	authorityExec(t, conn, `
		INSERT INTO fleets(fleet_id,name,created_at) VALUES(1,'authority-probe','2026-10-26T17:00:00Z');
		INSERT INTO members(member_id,fleet_id,name,status,registered_at) VALUES
			(1,1,'Director','active','2026-10-26T17:00:00Z'),(2,1,'Member','active','2026-10-26T17:00:00Z');
		UPDATE fleets SET director_member_id=1;
		INSERT INTO messages(message_id,from_member_id,to_member_id,created_at,status_state,status_timestamp,text)
			VALUES(4,2,1,'2026-10-26T17:00:00Z','sent','2026-10-26T17:00:00Z','permission request');`)
	authorityExec(t, conn, `INSERT INTO member_runs(run_id,member_id,fleet_id,director_member_id,backend,database_identity_json,
		launch_nonce,runtime_path,resolved_mode,status,owner_epoch,owner_kind,owner_pid,owner_start_identity,
		cleanup_state,runner_pid,runner_start_identity) VALUES(1,2,1,1,'codex',?,?,'/probe-runtime','on-request','running',1,'runner',700,'fixture:700','incomplete',700,'fixture:700')`,
		owner.DatabaseIdentityJSON, owner.Nonce)
	authorityExec(t, conn, `
		INSERT INTO member_interactions(interaction_id,run_id,episode_seq,classification,opened_at,evidence_json)
			VALUES(2,1,1,'permission_request','2026-10-26T17:00:00Z','{"rule_id":"permission"}');
		INSERT INTO member_runtime_events(event_id,run_id,event_seq,interaction_id,kind,observed_at,payload_json,message_id)
			VALUES(3,1,1,2,'interaction_opened','2026-10-26T17:00:00Z','{"evidence":{"rule_id":"permission"}}',4);`)
	f := &answerFixture{t: t, path: path, conn: conn, owner: owner, now: time.Unix(10, 0)}
	f.live = Observation{
		Episode: Episode{MemberID: 2, FleetID: 1, DirectorID: 1, InteractionID: 2, EpisodeSeq: 1, EventID: 3, MessageID: 4, OpeningRule: "permission"},
		Request: &Request{
			Kind: "permission_request", Rule: "permission", Semantic: "write probe.txt", Correlation: "probe-request", Focus: "allow",
			Choices: []string{"allow", "deny"},
			Plans: []Plan{
				{ID: "select-once", Backend: "codex", Rule: "permission", Choice: "allow", Key: AnswerKey{Decision: "allow"}, Stages: []Stage{{Bytes: []byte("\r"), Focus: "allow"}}},
				{ID: "select-once", Backend: "codex", Rule: "permission", Choice: "deny", Key: AnswerKey{Decision: "deny"}, Stages: []Stage{{Bytes: []byte("h"), Focus: "allow"}, {Bytes: []byte("ok\r"), Focus: "deny"}}},
			},
		},
		Generation: 1, Instance: 1, OutputSeq: 1,
	}
	f.controller = NewController(conn, owner, func() time.Time { return f.now }, strings.NewReader(strings.Repeat("a", 32)+strings.Repeat("b", 32)))
	return f
}

func openAuthorityDB(t *testing.T, path string) *sqlite3.Conn {
	t.Helper()
	conn, err := sqlite3.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := conn.Close(); err != nil {
			t.Error(err)
		}
	})
	authorityExec(t, conn, "PRAGMA foreign_keys=ON; PRAGMA busy_timeout=0")
	return conn
}

func authorityExec(t *testing.T, conn *sqlite3.Conn, sql string, args ...string) {
	t.Helper()
	if len(args) == 0 {
		if err := conn.Exec(sql); err != nil {
			t.Fatalf("exec %s: %v", sql, err)
		}
		return
	}
	stmt, _, err := conn.Prepare(sql)
	if err != nil {
		t.Fatal(err)
	}
	defer closeAuthorityStmt(t, stmt)
	for index, value := range args {
		if err := stmt.BindText(index+1, value); err != nil {
			t.Fatalf("bind argument %d for %s: %v", index+1, sql, err)
		}
	}
	if err := stmt.Exec(); err != nil {
		t.Fatalf("exec %s: %v", sql, err)
	}
}

func authorityValue(t *testing.T, conn *sqlite3.Conn, sql string) string {
	t.Helper()
	stmt, _, err := conn.Prepare(sql)
	if err != nil {
		t.Fatal(err)
	}
	defer closeAuthorityStmt(t, stmt)
	if !stmt.Step() {
		t.Fatalf("read %s: no row: %v", sql, stmt.Err())
	}
	value := stmt.ColumnText(0)
	if stmt.Step() || stmt.Err() != nil {
		t.Fatalf("read %s: want one row: %v", sql, stmt.Err())
	}
	return value
}

func closeAuthorityStmt(t *testing.T, stmt *sqlite3.Stmt) {
	t.Helper()
	if err := stmt.Close(); err != nil {
		t.Error(err)
	}
}

func (f *answerFixture) deadline() time.Time {
	return f.now.Add(time.Second)
}

func (f *answerFixture) freshDrain() Drain {
	f.live.Turn++
	return Drain{Instance: f.live.Instance, Turn: f.live.Turn, Human: f.live.Human, Pointer: f.live.Pointer,
		OutputSeq: f.live.OutputSeq, Complete: true, Quiescent: true, Healthy: true}
}

func (f *answerFixture) changeRequest(semantic, focus string) {
	request := *f.live.Request
	request.Semantic, request.Focus = semantic, focus
	f.live.Request = &request
	f.live.Generation++
	f.live.OutputSeq++
}

func (f *answerFixture) response() Response {
	f.t.Helper()
	view, err := f.controller.Inspect(f.live, f.freshDrain(), f.deadline())
	want := []AnswerKey{{Decision: "allow"}, {Decision: "deny"}}
	if err != nil || view.Token != strings.Repeat("61", 32) || !slices.Equal(view.Keys, want) {
		f.t.Fatalf("initial inspection = %+v, %v; want the bound token and %v", view, err, want)
	}
	episode := f.live.Episode
	return Response{Owner: f.owner, DirectorID: episode.DirectorID, InteractionID: episode.InteractionID,
		EventID: episode.EventID, Token: view.Token, Key: AnswerKey{Decision: "deny"}}
}

func (f *answerFixture) admit(response Response) {
	f.t.Helper()
	f.respond(response, Pending, ZeroBytes, "")
}

func (f *answerFixture) respond(response Response, status Status, progress Progress, reason string) {
	f.t.Helper()
	reply, err := f.controller.Respond(response, f.live, f.deadline())
	assertAuthorityReply(f.t, reply, err, status, progress, reason)
}

func (f *answerFixture) advance(child *answerChild, drain Drain, result WriteResult, status Status, progress Progress, reason string) {
	f.t.Helper()
	reply, err := f.controller.Advance(f.live, drain, child.write(result))
	assertAuthorityReply(f.t, reply, err, status, progress, reason)
}

func (f *answerFixture) forbidWrite() {
	f.t.Helper()
	f.forbidWriteWithDrain(f.freshDrain())
}

func (f *answerFixture) awaitWriteAuthority(drain Drain) {
	f.t.Helper()
	reply, err := f.forbidWriteWithDrain(drain)
	assertAuthorityReply(f.t, reply, err, Pending, ZeroBytes, "")
}

func (f *answerFixture) forbidWriteWithDrain(drain Drain) (Reply, error) {
	f.t.Helper()
	return f.controller.Advance(f.live, drain, func(bytes []byte) WriteResult {
		f.t.Fatalf("unavailable write authority offered bytes %q", bytes)
		return WriteResult{}
	})
}

func (f *answerFixture) assertNoReceipts() {
	f.t.Helper()
	if !f.conn.GetAutocommit() {
		f.t.Fatal("answer processing left the runner connection in a transaction")
	}
	if count := authorityValue(f.t, f.conn, "SELECT count(*) FROM member_input_operations"); count != "0" {
		f.t.Fatalf("native answer created %s ordinary input receipts", count)
	}
	if count := authorityValue(f.t, f.conn, "SELECT count(*) FROM member_runtime_events"); count != "1" {
		f.t.Fatalf("native answer changed opening-event inventory, count = %s", count)
	}
}

func (f *answerFixture) assertOriginalLink() {
	f.t.Helper()
	f.assertNoReceipts()
	const sql = `SELECT r.owner_epoch || ':' || i.episode_seq || ':' || e.event_id || ':' || m.message_id || ':' || m.status_state
		|| ':' || m.from_member_id || ':' || m.to_member_id || ':' || json_extract(e.payload_json,'$.evidence.rule_id')
		FROM member_runtime_events e JOIN member_interactions i USING(interaction_id)
		JOIN member_runs r ON r.run_id=e.run_id JOIN messages m USING(message_id)
		WHERE i.closed_at IS NULL AND e.kind='interaction_opened' AND r.status='running'`
	if got := authorityValue(f.t, f.conn, sql); got != "1:1:3:4:sent:2:1:permission" {
		f.t.Fatalf("opening event link = %q, want 1:1:3:4:sent:2:1:permission", got)
	}
}

func assertAuthorityReply(t *testing.T, reply Reply, err error, status Status, progress Progress, reason string) {
	t.Helper()
	want := Reply{Status: status, Progress: progress, Reason: reason}
	if err != nil || reply != want {
		t.Fatalf("answer reply = %+v, %v; want %+v", reply, err, want)
	}
}

type answerChild struct {
	bytes   string
	offered []string
}

func (c *answerChild) write(result WriteResult) func([]byte) WriteResult {
	return func(bytes []byte) WriteResult {
		c.offered = append(c.offered, string(bytes))
		if result.Kind == WriteCount {
			c.bytes += string(bytes[:result.Count])
		}
		return result
	}
}

func (c *answerChild) assert(t *testing.T, bytes string, offered ...string) {
	t.Helper()
	if c.bytes != bytes || !slices.Equal(c.offered, offered) {
		t.Fatalf("child received %q across writes %q, want %q across %q", c.bytes, c.offered, bytes, offered)
	}
}
