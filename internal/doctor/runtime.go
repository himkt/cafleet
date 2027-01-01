package doctor

import (
	"fmt"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/clock"
	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/control"
	"github.com/ncruces/go-sqlite3"
)

type memberProbe struct {
	attempted bool
	health    control.HealthSnapshot
	err       error
}

func runtimeChecks(conn *sqlite3.Conn, databaseURL string, explicit bool) ([]Check, error) {
	runs, err := broker.LiveMemberRuns(conn)
	if err != nil {
		return nil, err
	}
	panes, err := readDirectorPanes(conn)
	if err != nil {
		return nil, err
	}
	probes := make([]memberProbe, len(runs))
	var live sync.WaitGroup
	for i, run := range runs {
		if run.Status != "running" && run.Status != "degraded" {
			continue
		}
		live.Go(func() {
			health, err := control.ProbeHealth(run, time.Now().Add(time.Second))
			probes[i] = memberProbe{attempted: true, health: health, err: err}
		})
	}
	live.Wait()
	now := time.Now()

	var checks []Check
	for i, run := range runs {
		checks = append(checks, memberChecks(run, probes[i], now, databaseURL, explicit)...)
	}
	return append(checks, directorRows(panes, databaseURL, explicit)...), nil
}

func memberChecks(run broker.RunRecord, probe memberProbe, now time.Time, databaseURL string, explicit bool) []Check {
	name := fmt.Sprintf("member.%d", run.MemberID)
	label := fmt.Sprintf("run=%d ", run.RunID)
	observation := Check{Name: name + ".runtime", Status: "info"}
	geometry := Check{Name: name + ".geometry", Status: "info", Detail: label + "geometry=unavailable"}
	switch {
	case !probe.attempted:
		observation.Detail = label + "status=" + string(run.Status) + ": not probed"
	case probe.err != nil:
		observation.Status = "error"
		observation.Detail = label + "health probe failed: " + probe.err.Error() + "; " + memberRecoveryHint(run.MemberID, databaseURL, explicit)
	case probe.health.Observation == nil:
		observation.Detail = label + "observation=pending"
	default:
		health := probe.health.Observation
		observation.Status = "ok"
		observation.Detail = label + "observation=" + health.Eligibility
		if health.Degraded {
			observation.Status = "warn"
			observation.Detail += " diagnostic=" + *health.Diagnostic
			if health.GapOpenSince != nil && memberGapExceedsLimit(*health.GapOpenSince, now) {
				observation.Status = "error"
				observation.Detail += " gap_open_since=" + *health.GapOpenSince + "; " + memberRecoveryHint(run.MemberID, databaseURL, explicit)
			}
		}
		if size := health.Geometry; size != nil {
			geometry.Status = "ok"
			geometry.Detail = fmt.Sprintf("%srows=%d columns=%d", label, size.Rows, size.Columns)
			if size.BelowMinimum {
				geometry.Status = "warn"
				geometry.Detail += fmt.Sprintf(" below the %s minimum %dx%d; notifications wait until the pane grows", run.Backend, size.MinRows, size.MinColumns)
			}
		}
	}
	checks := []Check{observation, geometry}
	if delivery := probe.health.MessageDelivery; probe.err == nil && delivery != nil {
		includeURL := explicit && !doctorSelectsDefaultDatabase(run.DatabaseIdentity.CanonicalPath())
		detail, ok := exceptionalDeliveryDetail(delivery.State, &delivery.MessageID, "live", databaseURL, includeURL)
		if !ok {
			panic("validated member health has an invalid message delivery state")
		}
		checks = append(checks, Check{Name: name + ".delivery", Status: "warn", Detail: detail})
	}
	return checks
}

func memberGapExceedsLimit(since string, now time.Time) bool {
	opened, err := clock.ParseRFC3339(since)
	if err != nil {
		panic("validated member health has an invalid gap timestamp: " + err.Error())
	}
	return now.Sub(opened) > 30*time.Second
}

func memberRecoveryHint(memberID int64, databaseURL string, explicit bool) string {
	option := doctorDatabaseOption(databaseURL, explicit)
	return fmt.Sprintf("inspect with `cafleet member show %d --json%s`; if it does not recover, run `cafleet member delete %d%s` and create a replacement member", memberID, option, memberID, option)
}

func doctorDatabaseOption(databaseURL string, explicit bool) string {
	if !explicit {
		return ""
	}
	return " --database-url " + doctorShellWord(databaseURL)
}

func doctorShellWord(value string) string {
	if strings.ContainsAny(value, "\r\n") {
		escape := strings.NewReplacer(`\`, `\\`, `'`, `\'`, "\r", `\r`, "\n", `\n`)
		return "$'" + escape.Replace(value) + "'"
	}
	if value != "" && strings.IndexFunc(value, func(c rune) bool {
		return !(c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c >= '0' && c <= '9' || strings.ContainsRune("_./:~@%+=,-", c))
	}) == -1 {
		return value
	}
	return "'" + strings.ReplaceAll(value, "'", `'\''`) + "'"
}

func doctorSelectsDefaultDatabase(canonicalPath string) bool {
	url, err := config.DatabaseURL(nil)
	if err != nil {
		return false
	}
	path, err := config.DatabasePath(url)
	if err != nil {
		panic("invalid default database URL: " + err.Error())
	}
	resolved, err := filepath.EvalSymlinks(path)
	return err == nil && resolved == canonicalPath
}
