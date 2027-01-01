package cli

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"strconv"
	"strings"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/ncruces/go-sqlite3"
)

const (
	eventSummary     = "Read a durable runtime event and current state"
	eventShowSummary = "Read a durable runtime event and its current run/interaction state"
	eventShow        = "cafleet event show"
	eventIDArgument  = "<EVENT_ID>"
)

var eventCommand = commandSpec{
	usage: "cafleet event [OPTIONS] <COMMAND>",
	help: eventSummary + `

Usage: cafleet event [OPTIONS] <COMMAND>

Commands:
  show  ` + eventShowSummary + `
  help  Print this message or the help of the given subcommand(s)

Options:
` + brokerDatabaseHelp + brokerHelpOption,
	children: map[string]commandSpec{
		"show": brokerReadCommand(eventShow, eventIDArgument, eventShowSummary, "The runtime event to read", parseAssignedID, runEventShow),
	},
}

func runEventShow(ctx commandContext, args []string) error {
	parsed, err := parseBrokerArgumentsWithID(&ctx, args, eventShow, eventIDArgument, parseAssignedID)
	if err != nil {
		return err
	}
	return withBrokerDatabase(ctx, func(conn *sqlite3.Conn) error {
		view, err := broker.GetEvent(conn, parsed.positionID)
		if err != nil {
			return err
		}
		runtime := projectRuntimeSnapshot(view.Run)
		if !parsed.jsonOutput {
			return writeOutput(ctx.stdout, formatRuntimeEvent(view, runtime))
		}
		interaction, err := projectEventInteraction(view.Interaction)
		if err != nil {
			return err
		}
		return writeBrokerJSON(ctx.stdout, runtimeEventJSON{
			Event: jsontext.Value(view.Event.PayloadJSON), NotificationState: view.Event.NotificationState,
			MessageID: view.Event.MessageID, ArchiveReason: view.Event.ArchiveReason, Run: runtime, Interaction: interaction,
		})
	})
}

func parseAssignedID(value, label string) (int64, error) {
	id, err := strconv.ParseInt(value, 10, 64)
	if err != nil || id <= 0 {
		return 0, usageError("", "invalid value '%s' for '%s': a positive assigned ID is required", value, label)
	}
	return id, nil
}

type runtimeSnapshotJSON struct {
	RunID                int64            `json:"run_id"`
	ResolvedMode         string           `json:"resolved_mode"`
	Status               broker.RunStatus `json:"status"`
	OwnerEpoch           int64            `json:"owner_epoch"`
	LastHealthAt         *string          `json:"last_health_at"`
	Coverage             string           `json:"coverage"`
	CurrentInteractionID *int64           `json:"current_interaction_id"`
	UnresolvedInputIDs   []int64          `json:"unresolved_input_ids"`
	OwnerKind            broker.OwnerKind `json:"owner_kind"`
	OwnerPID             int64            `json:"owner_pid"`
	OwnerStartIdentity   string           `json:"owner_start_identity"`
	RunnerPID            *int64           `json:"runner_pid"`
	RunnerStartIdentity  *string          `json:"runner_start_identity"`
	ChildPID             *int64           `json:"child_pid"`
	ChildStartIdentity   *string          `json:"child_start_identity"`
}

func projectRuntimeSnapshot(snapshot broker.RuntimeSnapshot) runtimeSnapshotJSON {
	run := snapshot.Run
	coverage := "unknown"
	switch run.Backend {
	case "claude", "codex", "opencode":
		coverage = "tested"
	}
	return runtimeSnapshotJSON{
		RunID: run.RunID, ResolvedMode: run.ResolvedMode, Status: run.Status, OwnerEpoch: run.OwnerEpoch,
		LastHealthAt: run.LastHealthAt, Coverage: coverage, CurrentInteractionID: snapshot.CurrentInteractionID,
		UnresolvedInputIDs: snapshot.UnresolvedInputIDs, OwnerKind: run.OwnerKind, OwnerPID: run.OwnerPID,
		OwnerStartIdentity: run.OwnerStartIdentity, RunnerPID: run.RunnerPID, RunnerStartIdentity: run.RunnerStartIdentity,
		ChildPID: run.ChildPID, ChildStartIdentity: run.ChildStartIdentity,
	}
}

func (runtime runtimeSnapshotJSON) label() string {
	return fmt.Sprintf("Runtime: run=%d mode=%s status=%s", runtime.RunID, runtime.ResolvedMode, runtime.Status)
}

type runtimeEventJSON struct {
	Event             jsontext.Value           `json:"event"`
	NotificationState broker.NotificationState `json:"notification_state"`
	MessageID         *int64                   `json:"message_id"`
	ArchiveReason     *broker.ArchiveReason    `json:"archive_reason"`
	Run               runtimeSnapshotJSON      `json:"run"`
	Interaction       *eventInteractionJSON    `json:"interaction"`
}

type eventInteractionJSON struct {
	InteractionID  int64                          `json:"interaction_id"`
	RunID          int64                          `json:"run_id"`
	EpisodeSeq     int64                          `json:"episode_seq"`
	Classification broker.InteractionClass        `json:"classification"`
	EvidenceDigest string                         `json:"evidence_digest"`
	OpenedAt       string                         `json:"opened_at"`
	EvidenceJSON   jsontext.Value                 `json:"evidence_json"`
	ClosedAt       *string                        `json:"closed_at"`
	CloseReason    *broker.InteractionCloseReason `json:"close_reason"`
}

func projectEventInteraction(row *broker.InteractionRecord) (*eventInteractionJSON, error) {
	if row == nil {
		return nil, nil
	}
	var evidence struct {
		Digest *string `json:"evidence_digest"`
	}
	if err := json.Unmarshal(row.EvidenceJSON, &evidence); err != nil {
		return nil, fmt.Errorf("decode verified interaction evidence: %w", err)
	}
	if evidence.Digest == nil {
		return nil, errors.New("verified interaction evidence requires a digest")
	}
	return &eventInteractionJSON{
		InteractionID: row.InteractionID, RunID: row.RunID, EpisodeSeq: row.EpisodeSeq,
		Classification: row.Classification, EvidenceDigest: *evidence.Digest, OpenedAt: row.OpenedAt,
		EvidenceJSON: jsontext.Value(row.EvidenceJSON), ClosedAt: row.ClosedAt, CloseReason: row.CloseReason,
	}, nil
}

func formatRuntimeEvent(view broker.RuntimeEventView, runtime runtimeSnapshotJSON) string {
	event := view.Event
	message := "-"
	if event.MessageID != nil {
		message = strconv.FormatInt(*event.MessageID, 10)
	}
	var out strings.Builder
	fmt.Fprintf(&out, "Event: %d run=%d seq=%d kind=%s notification=%s message=%s\n%s\n",
		event.EventID, event.RunID, event.EventSeq, event.Kind, event.NotificationState, message, runtime.label())
	if interaction := view.Interaction; interaction != nil {
		closedAt, closeReason := "-", "-"
		if interaction.ClosedAt != nil {
			closedAt = *interaction.ClosedAt
		}
		if interaction.CloseReason != nil {
			closeReason = string(*interaction.CloseReason)
		}
		fmt.Fprintf(&out, "Interaction: %d classification=%s closed_at=%s close_reason=%s\n",
			interaction.InteractionID, interaction.Classification, closedAt, closeReason)
	}
	return out.String()
}
