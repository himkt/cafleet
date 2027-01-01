package doctor

import (
	"fmt"
	"time"

	"github.com/himkt/cafleet/internal/backend"
)

const backendVersionTimeout = 2 * time.Second

func backendMinimumVersion(agent string) string {
	switch backend.Agent(agent) {
	case backend.Claude:
		return "2.1.337"
	case backend.Codex:
		return "0.177.3"
	case backend.OpenCode:
		return "2.4.5"
	default:
		panic("missing Director PTY minimum for " + agent)
	}
}

func backendVersionCheck(agent, path string) Check {
	name := agent + ".version"
	if path == "" {
		return Check{Name: name, Status: "info", Detail: "unavailable: executable is absent"}
	}
	minimum := backendMinimumVersion(agent)
	version, err := backend.ProbeNativeVersion(agent, path, time.Now().Add(backendVersionTimeout))
	if err != nil {
		detail := fmt.Sprintf("%s (minimum Director version: %s)", err, minimum)
		return Check{Name: name, Status: "warn", Detail: detail}
	}
	if backend.MeetsReleaseMinimum(version, minimum) {
		return Check{Name: name, Status: "ok", Detail: version + " supports Director PTY delivery"}
	}
	return Check{Name: name, Status: "warn", Detail: version + " is below the Director PTY minimum of " + minimum}
}
