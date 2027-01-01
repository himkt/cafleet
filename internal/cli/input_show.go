package cli

import (
	"fmt"
	"io"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/ncruces/go-sqlite3"
)

const (
	inputSummary     = "Read / settle a durable input receipt"
	inputShowSummary = "Read a durable programmatic-input receipt"
	inputShow        = "cafleet input show"
	inputIDArgument  = "<INPUT_ID>"
)

var inputCommand = commandSpec{
	usage: "cafleet input [OPTIONS] <COMMAND>",
	help: inputSummary + `

Usage: cafleet input [OPTIONS] <COMMAND>

Commands:
  show       ` + inputShowSummary + `
  reconcile  ` + inputReconcileSummary + `
  help       Print this message or the help of the given subcommand(s)

Options:
` + brokerDatabaseHelp + brokerHelpOption,
	children: map[string]commandSpec{
		"show":      brokerReadCommand(inputShow, inputIDArgument, inputShowSummary, "The programmatic-input receipt to read", parseAssignedID, runInputShow),
		"reconcile": inputReconcileCommand,
	},
}

func runInputShow(ctx commandContext, args []string) error {
	parsed, err := parseBrokerArgumentsWithID(&ctx, args, inputShow, inputIDArgument, parseAssignedID)
	if err != nil {
		return err
	}
	return withBrokerDatabase(ctx, func(conn *sqlite3.Conn) error {
		input, err := broker.GetInput(conn, parsed.positionID)
		if err != nil {
			return err
		}
		return writeInputOperation(ctx.stdout, input, parsed.jsonOutput)
	})
}

type inputOperationJSON struct {
	InputID       int64                     `json:"input_id"`
	RunID         int64                     `json:"run_id"`
	OperationKey  string                    `json:"operation_key"`
	Kind          broker.InputKind          `json:"kind"`
	PayloadDigest string                    `json:"payload_digest"`
	State         broker.InputState         `json:"state"`
	CreatedAt     string                    `json:"created_at"`
	UpdatedAt     string                    `json:"updated_at"`
	Disposition   *broker.InputDisposition  `json:"disposition"`
	EvidenceRef   *string                   `json:"evidence_ref"`
	Delivery      broker.DeliveryProjection `json:"delivery"`
	DeferredAt    *string                   `json:"deferred_at"`
	DeferReason   *string                   `json:"defer_reason"`
	StopCause     *broker.StopCause         `json:"stop_cause"`
}

func writeInputOperation(out io.Writer, input broker.InputOperation, jsonOutput bool) error {
	if !jsonOutput {
		disposition := "-"
		if input.Disposition != nil {
			disposition = string(*input.Disposition)
		}
		return writeOutput(out, fmt.Sprintf("Input: %d run=%d kind=%s state=%s disposition=%s\n",
			input.InputID, input.RunID, input.Kind, input.State, disposition))
	}
	return writeBrokerJSON(out, struct {
		Input inputOperationJSON `json:"input"`
	}{Input: inputOperationJSON{
		InputID: input.InputID, RunID: input.RunID, OperationKey: input.OperationKey, Kind: input.Kind,
		PayloadDigest: input.PayloadDigest, State: input.State, CreatedAt: input.CreatedAt, UpdatedAt: input.UpdatedAt,
		Disposition: input.Disposition, EvidenceRef: input.EvidenceRef, Delivery: input.Delivery(),
		DeferredAt: input.DeferredAt, DeferReason: input.DeferReason, StopCause: input.StopCause,
	}})
}
