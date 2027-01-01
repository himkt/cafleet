package doctor

import (
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"math"
	"slices"
	"strconv"
	"time"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

type directorStatusIdentity = control.StatusIdentity
type directorDelivery = control.DirectorDelivery

type directorPane struct {
	fleetID, directorID int64
	backend             string
	session             *directorSession
}

type directorSession struct {
	identity      directorStatusIdentity
	canonicalPath string
	observed      *time.Time
	sample        *directorDelivery
	size          *directorSize
	lastUncertain *directorUncertainty
}

type directorSize struct {
	rows, columns, minRows, minColumns int64
}

type directorUncertainty struct {
	id int64
	at string
}

func directorChecks(conn *sqlite3.Conn, databaseURL string, explicit bool) ([]Check, error) {
	return directorChecksWith(conn, databaseURL, explicit, time.Now, directorProcessLive, control.ProbeStatus)
}

func directorChecksWith(
	conn *sqlite3.Conn, databaseURL string, explicit bool,
	now func() time.Time,
	live func(pid int64, startIdentity string) (bool, error),
	probe func(directorStatusIdentity) (directorDelivery, error),
) ([]Check, error) {
	panes, err := readDirectorPanes(conn)
	if err != nil {
		return nil, err
	}
	return directorRowsWith(panes, databaseURL, explicit, now, live, probe), nil
}

func directorRows(panes []directorPane, databaseURL string, explicit bool) []Check {
	return directorRowsWith(panes, databaseURL, explicit, time.Now, directorProcessLive, control.ProbeStatus)
}

func directorRowsWith(
	panes []directorPane, databaseURL string, explicit bool,
	now func() time.Time, live func(int64, string) (bool, error), probe func(directorStatusIdentity) (directorDelivery, error),
) []Check {
	var checks []Check
	for _, pane := range panes {
		checks = append(checks, pane.checks(databaseURL, explicit, now, live, probe)...)
	}
	return checks
}

func readDirectorPanes(conn *sqlite3.Conn) (_ []directorPane, err error) {
	const query = `SELECT f.fleet_id, f.director_member_id, m.status, p.member_id,
		` + broker.PlacementColumns + `
		FROM fleets AS f
		LEFT JOIN members AS m ON m.member_id=f.director_member_id AND m.fleet_id=f.fleet_id
		LEFT JOIN member_placements AS p ON p.member_id=m.member_id
		WHERE f.deleted_at IS NULL ORDER BY f.fleet_id`
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		return nil, err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	var panes []directorPane
	for stmt.Step() {
		pane, err := readDirectorPane(conn, stmt)
		if err != nil {
			return nil, err
		}
		if pane != nil {
			panes = append(panes, *pane)
		}
	}
	return panes, stmt.Err()
}

func readDirectorPane(conn *sqlite3.Conn, stmt *sqlite3.Stmt) (*directorPane, error) {
	row := directorColumns{stmt: stmt}
	fleetID, directorID := row.integer(0), row.integer(1)
	status := row.optionalText(2)
	if row.err != nil {
		return nil, row.err
	}
	if status == nil || *status == "deregistered" {
		return nil, nil
	}
	if *status != "active" {
		return nil, fmt.Errorf("invalid stored value for members.status: %s", *status)
	}
	if stmt.ColumnType(3) == sqlite3.NULL {
		return nil, fmt.Errorf("fleet %d has no recorded Director placement; re-create the fleet with 'cafleet fleet create'.", fleetID)
	}
	placement, err := broker.ReadPlacement(stmt, 4)
	if err != nil {
		return nil, err
	}
	if placement.MuxPaneID == nil {
		return nil, nil
	}
	session, err := readDirectorBinding(conn, fleetID, directorID, placement)
	if err != nil {
		return nil, err
	}
	return &directorPane{fleetID: fleetID, directorID: directorID, backend: placement.CodingAgent, session: session}, nil
}

func readDirectorBinding(conn *sqlite3.Conn, fleetID, directorID int64, placement broker.Placement) (_ *directorSession, err error) {
	if placement.MuxWindowID == nil || placement.MuxPaneID == nil {
		return nil, nil
	}
	const query = `SELECT s.database_identity, db.instance_id, s.session_id, s.runner_pid, s.runner_started_at,
		s.native_pid, s.native_started_at, s.observed_at, s.rows, s.columns, s.min_rows, s.min_columns,
		s.delivery_state, s.reason, s.message_id, s.last_uncertain_at, s.last_uncertain_message_id
		FROM director_sessions AS s
		LEFT JOIN runtime_database_identity AS db ON db.singleton_id=1
		WHERE s.fleet_id=?1 AND s.coding_agent=?2 AND s.mux_backend=?3 AND s.mux_server=?4
			AND s.mux_session=?5 AND s.mux_window_id=?6 AND s.mux_pane_id=?7`
	stmt, _, err := conn.Prepare(query)
	if err != nil {
		return nil, err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := stmt.BindInt64(1, fleetID); err != nil {
		return nil, err
	}
	for index, value := range []string{placement.CodingAgent, placement.Backend, placement.MuxServer,
		placement.MuxSession, *placement.MuxWindowID, *placement.MuxPaneID} {
		if err := stmt.BindText(index+2, value); err != nil {
			return nil, err
		}
	}
	if !stmt.Step() {
		return nil, stmt.Err()
	}
	row := directorColumns{stmt: stmt}
	raw, instance := row.text(0), row.text(1)
	if row.err != nil {
		return nil, row.err
	}
	identity, err := storage.DecodeIdentity(raw)
	if err != nil {
		return nil, fmt.Errorf("invalid stored value for director_sessions.database_identity: %s", raw)
	}
	var fields map[string]jsontext.Value
	if err := json.Unmarshal([]byte(raw), &fields); err != nil {
		return nil, fmt.Errorf("invalid stored value for director_sessions.database_identity: %s", raw)
	}
	if len(fields) != 4 || identity.InstanceID != instance || identity.CheckFile(conn) != nil {
		return nil, nil
	}
	return readDirectorSession(&row, raw, identity.CanonicalPath(), fleetID, directorID)
}

func readDirectorSession(row *directorColumns, identity, canonicalPath string, fleetID, directorID int64) (*directorSession, error) {
	session := &directorSession{canonicalPath: canonicalPath, identity: directorStatusIdentity{
		DatabaseIdentity: identity, FleetID: fleetID, DirectorID: directorID,
		SessionID: row.text(2), RunnerPID: row.integer(3), RunnerStartIdentity: row.text(4),
		NativePID: row.integer(5), NativeStartIdentity: row.text(6),
	}}
	stamp := row.optionalText(7)
	size, err := readDirectorSize(row)
	if err != nil {
		return nil, err
	}
	state, reason := row.optionalText(12), row.optionalText(13)
	message := row.optionalInteger(14)
	uncertainAt, uncertainID := row.optionalText(15), row.optionalInteger(16)
	if row.err != nil {
		return nil, row.err
	}
	if stamp != nil {
		value, err := time.Parse(time.RFC3339Nano, *stamp)
		if err != nil {
			return nil, fmt.Errorf("invalid stored value for director_sessions.observed_at: %s", *stamp)
		}
		session.observed = &value
	}
	switch {
	case stamp == nil && state == nil && reason == nil:
	case stamp != nil && state != nil && reason != nil:
		if !slices.Contains([]string{"ready", "held", "unavailable"}, *state) {
			return nil, fmt.Errorf("invalid stored value for director_sessions.delivery_state: %s", *state)
		}
		delivery := directorDelivery{State: *state, Reason: *reason, MessageID: message}
		if err := delivery.Validate(); err != nil {
			return nil, fmt.Errorf("invalid stored value for director_sessions.reason: %s: %w", *reason, err)
		}
		session.sample = &delivery
	default:
		return nil, fmt.Errorf("invalid stored value for director_sessions.delivery_state: incomplete delivery sample: %s, %s, %s",
			directorDebugOption(stamp), directorDebugOption(state), directorDebugOption(reason))
	}
	session.size = size
	if uncertainAt != nil && uncertainID != nil {
		session.lastUncertain = &directorUncertainty{*uncertainID, *uncertainAt}
	}
	if (uncertainAt == nil) != (uncertainID == nil) {
		return nil, errors.New("invalid stored value for director_sessions.last_uncertain_message_id: incomplete uncertainty sample")
	}
	return session, nil
}

func directorDebugOption(value *string) string {
	if value == nil {
		return "None"
	}
	return "Some(" + strconv.Quote(*value) + ")"
}

func readDirectorSize(row *directorColumns) (*directorSize, error) {
	rows, minRows := row.optionalInteger(8), row.optionalInteger(10)
	if row.err != nil || rows == nil || minRows == nil {
		return nil, row.err
	}
	columns, minColumns := row.integer(9), row.integer(11)
	if row.err != nil {
		return nil, row.err
	}
	if min(*rows, columns, *minRows, minColumns) < 0 || max(*rows, columns, *minRows, minColumns) > math.MaxUint16 {
		return nil, errors.New("invalid stored value for director_sessions geometry: dimension out of range")
	}
	return &directorSize{*rows, columns, *minRows, minColumns}, nil
}

func directorProcessLive(pid int64, start string) (bool, error) {
	if pid <= 0 || pid > math.MaxInt32 {
		return false, fmt.Errorf("invalid process ID %d", pid)
	}
	identity := host.ProcessIdentity{PID: int(pid), StartIdentity: start}
	matching, err := identity.Matches()
	if err != nil || !matching {
		return false, err
	}
	process, err := host.InspectProcess(int(pid))
	if err != nil {
		return false, err
	}
	return process != nil && process.Identity == identity && !process.Zombie, nil
}

func (pane directorPane) checks(
	databaseURL string, explicit bool, now func() time.Time,
	live func(int64, string) (bool, error), probe func(directorStatusIdentity) (directorDelivery, error),
) []Check {
	row := func(kind, status, detail string) Check {
		return Check{Name: fmt.Sprintf("fleet.%d.director.%s", pane.fleetID, kind), Status: status,
			Detail: fmt.Sprintf("director=%d %s", pane.directorID, detail)}
	}
	recreate := func(reason string) []Check {
		return []Check{row("delivery", "warn", reason+"; inspect or tear down this fleet, then start a supported Director and register a new fleet")}
	}
	session := pane.session
	if session == nil {
		return recreate("no live Director launch binding")
	}
	alive, err := session.live(live)
	if err != nil {
		return []Check{row("delivery", "warn", "process unavailable: "+err.Error()),
			row("geometry", "info", "geometry=unavailable: process unavailable")}
	}
	if !alive {
		return recreate("Director launch process exited")
	}
	delivery, source, fresh := session.delivery(now, probe)
	deliveryRow := row("delivery", "warn", "missing or stale sample; check that cafleet launch is responsive and rerun doctor")
	if delivery != nil {
		var uncertainty *directorUncertainty
		if fresh {
			uncertainty = session.lastUncertain
		}
		includeURL := explicit && !doctorSelectsDefaultDatabase(session.canonicalPath)
		status, detail := directorDeliveryDetail(*delivery, source, databaseURL, includeURL, uncertainty)
		deliveryRow = row("delivery", status, detail)
	}
	geometry := row("geometry", "info", "geometry=unavailable: no fresh size and minimum")
	if fresh && session.size != nil {
		size := session.size
		status, detail := "ok", fmt.Sprintf("rows=%d columns=%d", size.rows, size.columns)
		if size.rows < size.minRows || size.columns < size.minColumns {
			status = "warn"
			detail += fmt.Sprintf(" below the %s minimum %dx%d; Director notifications wait until the pane grows",
				pane.backend, size.minRows, size.minColumns)
		}
		geometry = row("geometry", status, detail)
	}
	return []Check{deliveryRow, geometry}
}

func (session *directorSession) live(live func(int64, string) (bool, error)) (bool, error) {
	identity := session.identity
	alive, err := live(identity.RunnerPID, identity.RunnerStartIdentity)
	if err != nil || !alive {
		return alive, err
	}
	return live(identity.NativePID, identity.NativeStartIdentity)
}

func (session *directorSession) delivery(now func() time.Time, probe func(directorStatusIdentity) (directorDelivery, error)) (*directorDelivery, string, bool) {
	delivery, err := probe(session.identity)
	checkedAt := now()
	fresh := session.observed != nil && !checkedAt.Before(*session.observed) && checkedAt.Sub(*session.observed) <= 5*time.Second
	if err == nil && delivery.Validate() == nil {
		return &delivery, "live", fresh
	}
	if fresh {
		return session.sample, "sampled", true
	}
	return nil, "", false
}

type MessageDelivery struct {
	State     string `json:"state"`
	MessageID int64  `json:"message_id"`
	Source    string `json:"source"`
	Recovery  string `json:"recovery"`
}

func (delivery MessageDelivery) Detail(key string) string {
	return fmt.Sprintf("%s=%s message=%d source=%s. %s", key, delivery.State, delivery.MessageID, delivery.Source, delivery.Recovery)
}

func DirectorMessageDelivery(conn *sqlite3.Conn, member broker.MemberRecord, databaseURL string, explicit bool) (*MessageDelivery, error) {
	session, err := readDirectorBinding(conn, member.FleetID, member.MemberID, member.Placement)
	if err != nil || session == nil {
		return nil, err
	}
	if alive, err := session.live(directorProcessLive); err != nil || !alive {
		return nil, nil
	}
	delivery, source, _ := session.delivery(time.Now, control.ProbeStatus)
	if delivery == nil {
		return nil, nil
	}
	return FormatMessageDelivery(delivery.Reason, delivery.MessageID, source, databaseURL, explicit, session.canonicalPath), nil
}

func FormatMessageDelivery(state string, messageID *int64, source, databaseURL string, explicit bool, canonicalPath string) *MessageDelivery {
	includeURL := explicit && !doctorSelectsDefaultDatabase(canonicalPath)
	return exceptionalMessageDelivery(state, messageID, source, databaseURL, includeURL)
}

func directorDeliveryDetail(delivery directorDelivery, source, databaseURL string, explicit bool, uncertainty *directorUncertainty) (string, string) {
	if detail, ok := exceptionalDeliveryDetail(delivery.Reason, delivery.MessageID, source, databaseURL, explicit); ok {
		return "warn", detail
	}
	detail := delivery.State + " reason=" + delivery.Reason
	if delivery.MessageID != nil {
		detail += fmt.Sprintf(" message=%d", *delivery.MessageID)
	}
	if uncertainty != nil {
		detail += fmt.Sprintf(" last_uncertain=%d at=%s", uncertainty.id, uncertainty.at)
	}
	detail += " source=" + source
	switch delivery.State {
	case "ready":
		return "ok", detail
	case "held":
		return "info", detail
	case "unavailable":
		return "warn", detail + "; resolve the reported reason (check database availability for storage_unavailable)"
	}
	panic("unvalidated Director delivery state")
}

func exceptionalDeliveryDetail(reason string, messageID *int64, source, databaseURL string, explicit bool) (string, bool) {
	delivery := exceptionalMessageDelivery(reason, messageID, source, databaseURL, explicit)
	if delivery == nil {
		return "", false
	}
	return delivery.Detail("reason"), true
}

func exceptionalMessageDelivery(reason string, messageID *int64, source, databaseURL string, explicit bool) *MessageDelivery {
	var recovery string
	switch reason {
	case "accounting_pending":
		recovery = "Restore write access to the original database and rerun this check. The same PTY owner retries recording automatically. Inspect %s and the pane before submitting the draft or arranging a resend."
	case "fenced":
		recovery = "Inspect %s and the pane or transcript. End or recover the affected runner or Director session through CAFleet to retire its reservation, then check later queued messages before arranging a resend."
	default:
		return nil
	}
	if messageID == nil || *messageID <= 0 {
		panic("exceptional delivery must name a positive message ID")
	}
	lookup := fmt.Sprintf("cafleet message show %d --json%s", *messageID, doctorDatabaseOption(databaseURL, explicit))
	return &MessageDelivery{State: reason, MessageID: *messageID, Source: source, Recovery: fmt.Sprintf(recovery, lookup)}
}

type directorColumns struct {
	stmt *sqlite3.Stmt
	err  error
}

func (row *directorColumns) text(index int) string {
	if row.err != nil {
		return ""
	}
	if row.stmt.ColumnType(index) != sqlite3.TEXT {
		row.err = fmt.Errorf("database error: text required for %s", row.stmt.ColumnName(index))
		return ""
	}
	value := row.stmt.ColumnText(index)
	if !utf8.ValidString(value) {
		row.err = fmt.Errorf("database error: invalid UTF-8 for %s", row.stmt.ColumnName(index))
	}
	return value
}

func (row *directorColumns) integer(index int) int64 {
	if row.err != nil {
		return 0
	}
	if row.stmt.ColumnType(index) != sqlite3.INTEGER {
		row.err = fmt.Errorf("database error: integer required for %s", row.stmt.ColumnName(index))
		return 0
	}
	return row.stmt.ColumnInt64(index)
}

func (row *directorColumns) optionalText(index int) *string {
	if row.stmt.ColumnType(index) == sqlite3.NULL {
		return nil
	}
	value := row.text(index)
	return &value
}

func (row *directorColumns) optionalInteger(index int) *int64 {
	if row.stmt.ColumnType(index) == sqlite3.NULL {
		return nil
	}
	value := row.integer(index)
	return &value
}
