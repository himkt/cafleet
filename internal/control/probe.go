package control

import (
	jsonv2 "encoding/json/v2"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
)

func ProbeHealth(run broker.RunRecord, deadline time.Time) (HealthSnapshot, error) {
	paths, err := artifact.ForRun(run.DatabaseIdentity, run.RunID)
	if err != nil {
		return HealthSnapshot{}, err
	}
	client, err := Connect(paths.ControlSocket, deadline)
	if err != nil {
		return HealthSnapshot{}, err
	}
	defer client.Close()

	body, err := jsonv2.Marshal(struct {
		Kind            string          `json:"kind"`
		ProtocolVersion int             `json:"protocol_version"`
		Identity        ControlIdentity `json:"identity"`
	}{
		Kind:            "health",
		ProtocolVersion: 3,
		Identity:        controlIdentityFromRun(run),
	})
	if err != nil {
		return HealthSnapshot{}, err
	}
	reply, err := client.Exchange(body, deadline)
	if err != nil {
		return HealthSnapshot{}, err
	}
	return DecodeHealth(reply.Body, run)
}
