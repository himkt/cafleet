package doctor

import (
	"encoding/json/v2"
	"errors"
	"strings"
)

type Check struct {
	Name   string `json:"name"`
	Status string `json:"status"`
	Detail string `json:"detail"`
}

func Report(databaseURL string, explicit bool, jsonOutput bool) (string, error) {
	checks := CallerChecks()
	backend := make(chan []Check, 1)
	go func() {
		backend <- BackendChecks()
	}()

	database, runtime := databaseChecks(databaseURL, explicit)
	checks = append(checks, database)
	checks = append(checks, runtime...)
	checks = append(checks, (<-backend)...)

	line, err := render(checks, jsonOutput)
	if err != nil {
		return "", err
	}
	for _, check := range checks {
		if check.Status == "error" {
			return line, errors.New("doctor found errors")
		}
	}
	return line, nil
}

func render(checks []Check, jsonOutput bool) (string, error) {
	if jsonOutput {
		body, err := json.Marshal(checks)
		return string(body), err
	}
	escape := strings.NewReplacer("\n", `\n`, "\r", `\r`)
	lines := make([]string, 0, len(checks))
	for _, check := range checks {
		lines = append(lines, check.Status+" "+check.Name+": "+escape.Replace(check.Detail))
	}
	return strings.Join(lines, "\n"), nil
}
