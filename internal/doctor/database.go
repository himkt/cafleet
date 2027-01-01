package doctor

import (
	"errors"
	"time"

	"github.com/himkt/cafleet"
	"github.com/himkt/cafleet/internal/config"
	"github.com/himkt/cafleet/internal/storage"
)

func databaseChecks(databaseURL string, explicit bool) (Check, []Check) {
	path, err := config.DatabasePath(databaseURL)
	if err != nil {
		return Check{Name: "database", Status: "error", Detail: err.Error()}, nil
	}
	checks, err := readDatabaseChecks(path, databaseURL, explicit)
	if err != nil {
		return Check{Name: "database", Status: "error", Detail: err.Error()}, nil
	}
	return Check{Name: "database", Status: "ok", Detail: "cafleet " + cafleet.Version + " at " + path}, checks
}

func readDatabaseChecks(path, databaseURL string, explicit bool) (_ []Check, err error) {
	conn, err := storage.ReadOnly(path, time.Now().Add(5*time.Second))
	if err != nil {
		return nil, err
	}
	defer func() { err = errors.Join(err, conn.Close()) }()
	return runtimeChecks(conn, databaseURL, explicit)
}
