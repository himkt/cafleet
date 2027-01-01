package cli

import (
	"errors"
	"fmt"
	"os"
	"strings"
	"time"
	"unicode"

	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/doctor"
	"github.com/ncruces/go-sqlite3"
)

const (
	memberSummary = "Member lifecycle and pane interaction"
	memberList    = "cafleet member list"
	memberShow    = "cafleet member show"
	memberID      = "<MEMBER_ID>"
	memberPending = "(pending)"
)

func memberCommands() map[string]commandSpec {
	return map[string]commandSpec{
		"member": {
			usage: "cafleet member [OPTIONS] <COMMAND>",
			help: memberSummary + `

Usage: cafleet member [OPTIONS] <COMMAND>

Commands:
  create   Register a member and spawn its coding-agent pane
  delete   Tear down a member's pane (when one exists) and deregister it
  show     Show one member's detail
  list     List every active registry entry of the fleet
  prompt   Keystroke a prompt into a member's pane
  exec     Submit or queue a native shell command through the member's runner
  press    Send an ordered vector of explicit native keys to a member pane
  capture  Capture the tail of a member's pane
  help     Print this message or the help of the given subcommand(s)

Options:
` + brokerDatabaseHelp + brokerHelpOption,
			children: map[string]commandSpec{
				"list": memberReadCommand(memberList, brokerFleetID, "List every active registry entry of the fleet", "The fleet whose roster is listed", runMemberList),
				"show": memberReadCommand(memberShow, memberID, "Show one member's detail", "The member to show", runMemberShow),
			},
		},
	}
}

func memberReadCommand(command, arg, summary, description string, run func(commandContext, []string) error) commandSpec {
	usage := command + " [OPTIONS] " + arg
	return commandSpec{
		usage: usage, options: []string{"--json"},
		help: summary + "\n\nUsage: " + usage + "\n\nArguments:\n  " + arg + "  " + description + "\n\nOptions:\n" +
			brokerDatabaseHelp + "      --json                Output in JSON format\n" + brokerHelpOption,
		run: run,
	}
}

func runMemberList(ctx commandContext, args []string) error {
	parsed, err := parseBrokerArguments(&ctx, args, memberList, brokerFleetID)
	if err != nil {
		return err
	}
	return withBrokerDatabase(ctx, func(conn *sqlite3.Conn) error {
		members, err := broker.MemberActivities(conn, parsed.positionID, time.Now())
		if err != nil {
			return err
		}
		if parsed.jsonOutput {
			rows := make([]memberListJSON, len(members))
			for i, activity := range members {
				member := activity.Member
				rows[i] = memberListJSON{
					MemberID: member.MemberID, Name: member.Name, Kind: member.Kind,
					Placement: memberPlacement(member.Placement), LastSent: activity.LastSent,
					LastRecv: activity.LastRecv, Idle: activity.Idle,
				}
			}
			return writeBrokerJSON(ctx.stdout, rows)
		}
		return writeOutput(ctx.stdout, formatMemberRoster(members))
	})
}

func runMemberShow(ctx commandContext, args []string) error {
	parsed, err := parseBrokerArguments(&ctx, args, memberShow, memberID)
	if err != nil {
		return err
	}
	databaseURL, err := ctx.databaseURL()
	if err != nil {
		return err
	}
	explicit := ctx.explicitDatabaseURL != nil
	return withBrokerDatabase(ctx, func(conn *sqlite3.Conn) error {
		member, err := broker.ActiveMember(conn, parsed.positionID)
		if err != nil {
			return err
		}
		var runtime *memberRuntimeJSON
		var health control.HealthSnapshot
		if member.Runtime != nil {
			runtime, health, err = readMemberRuntime(conn, *member.Runtime)
			if err != nil {
				return err
			}
		}
		var delivery *doctor.MessageDelivery
		if member.Kind == "director" {
			delivery, err = doctor.DirectorMessageDelivery(conn, member, databaseURL, explicit)
			if err != nil {
				return err
			}
		} else if message := health.MessageDelivery; message != nil {
			delivery = doctor.FormatMessageDelivery(message.State, &message.MessageID, "live",
				databaseURL, explicit, member.Runtime.Run.DatabaseIdentity.CanonicalPath())
		}
		if parsed.jsonOutput {
			return writeBrokerJSON(ctx.stdout, memberDetailJSON{
				MemberID: member.MemberID, Name: member.Name, Description: member.Description, Status: "active",
				RegisteredAt: member.RegisteredAt, Kind: member.Kind, Placement: memberPlacement(member.Placement),
				Runtime: runtime, MessageDelivery: delivery,
			})
		}
		return writeOutput(ctx.stdout, formatMemberDetail(member, runtime, delivery))
	})
}

type memberListJSON struct {
	MemberID  int64               `json:"member_id"`
	Name      string              `json:"name"`
	Kind      broker.MemberKind   `json:"kind"`
	Placement memberPlacementJSON `json:"placement"`
	LastSent  *string             `json:"last_sent"`
	LastRecv  *string             `json:"last_recv"`
	Idle      *int64              `json:"idle"`
}

type memberDetailJSON struct {
	MemberID        int64                   `json:"member_id"`
	Name            string                  `json:"name"`
	Description     string                  `json:"description"`
	Status          string                  `json:"status"`
	RegisteredAt    string                  `json:"registered_at"`
	Kind            broker.MemberKind       `json:"kind"`
	Placement       memberPlacementJSON     `json:"placement"`
	Runtime         *memberRuntimeJSON      `json:"runtime"`
	MessageDelivery *doctor.MessageDelivery `json:"message_delivery"`
}

type memberPlacementJSON struct {
	Backend       string            `json:"backend"`
	MuxSession    string            `json:"mux_session"`
	MuxWindowID   *string           `json:"mux_window_id"`
	MuxWindowName *string           `json:"mux_window_name"`
	WindowOrdinal int64             `json:"window_ordinal"`
	ColumnSide    broker.ColumnSide `json:"column_side"`
	MuxPaneID     *string           `json:"mux_pane_id"`
	CodingAgent   string            `json:"coding_agent"`
	CreatedAt     string            `json:"created_at"`
}

func memberPlacement(placement broker.Placement) memberPlacementJSON {
	return memberPlacementJSON{
		Backend: placement.Backend, MuxSession: placement.MuxSession,
		MuxWindowID: placement.MuxWindowID, MuxWindowName: placement.MuxWindowName,
		WindowOrdinal: placement.WindowOrdinal, ColumnSide: placement.ColumnSide, MuxPaneID: placement.MuxPaneID,
		CodingAgent: placement.CodingAgent, CreatedAt: placement.CreatedAt,
	}
}

type memberRuntimeJSON struct {
	RunID                int64                      `json:"run_id"`
	ResolvedMode         string                     `json:"resolved_mode"`
	Status               broker.RunStatus           `json:"status"`
	OwnerEpoch           int64                      `json:"owner_epoch"`
	LastHealthAt         *string                    `json:"last_health_at"`
	Coverage             string                     `json:"coverage"`
	CurrentInteractionID *int64                     `json:"current_interaction_id"`
	UnresolvedInputIDs   []int64                    `json:"unresolved_input_ids"`
	OwnerKind            broker.OwnerKind           `json:"owner_kind"`
	OwnerPID             int64                      `json:"owner_pid"`
	OwnerStartIdentity   string                     `json:"owner_start_identity"`
	RunnerPID            *int64                     `json:"runner_pid"`
	RunnerStartIdentity  *string                    `json:"runner_start_identity"`
	ChildPID             *int64                     `json:"child_pid"`
	ChildStartIdentity   *string                    `json:"child_start_identity"`
	ObservationProbe     string                     `json:"observation_probe"`
	Observation          *control.ObservationHealth `json:"observation"`
	ObservationError     *string                    `json:"observation_error"`
	Diagnostics          []memberDiagnosticJSON     `json:"diagnostics"`
}

type memberDiagnosticJSON struct {
	Source  broker.RunnerDiagnosticSource `json:"source"`
	Message string                        `json:"message"`
	FirstAt string                        `json:"first_at"`
	LastAt  string                        `json:"last_at"`
	Count   int64                         `json:"count"`
}

func readMemberRuntime(conn *sqlite3.Conn, snapshot broker.RuntimeSnapshot) (*memberRuntimeJSON, control.HealthSnapshot, error) {
	run := snapshot.Run
	entries, err := broker.LatestRunnerDiagnostics(conn, run.RunID)
	if err != nil {
		return nil, control.HealthSnapshot{}, err
	}
	diagnostics := make([]memberDiagnosticJSON, len(entries))
	for i, entry := range entries {
		diagnostics[i] = memberDiagnosticJSON{
			Source: entry.Source, Message: entry.Message, FirstAt: entry.FirstAt, LastAt: entry.LastAt, Count: entry.Count,
		}
	}
	coverage := "unknown"
	switch run.Backend {
	case "claude", "codex", "opencode":
		coverage = "tested"
	}
	runtime := &memberRuntimeJSON{
		RunID: run.RunID, ResolvedMode: run.ResolvedMode, Status: run.Status, OwnerEpoch: run.OwnerEpoch,
		LastHealthAt: run.LastHealthAt, Coverage: coverage, CurrentInteractionID: snapshot.CurrentInteractionID,
		UnresolvedInputIDs: snapshot.UnresolvedInputIDs, OwnerKind: run.OwnerKind, OwnerPID: run.OwnerPID,
		OwnerStartIdentity: run.OwnerStartIdentity, RunnerPID: run.RunnerPID, RunnerStartIdentity: run.RunnerStartIdentity,
		ChildPID: run.ChildPID, ChildStartIdentity: run.ChildStartIdentity, ObservationProbe: "skipped",
		Diagnostics: diagnostics,
	}
	if run.Status != "running" && run.Status != "degraded" {
		return runtime, control.HealthSnapshot{}, nil
	}
	health, err := control.ProbeHealth(run, time.Now().Add(time.Second))
	if err != nil {
		var filesystem *os.PathError
		message := err.Error()
		if errors.As(err, &filesystem) && filesystem.Op == "lstat" {
			message = "member runtime: " + brokerFileDiagnostic(filesystem.Err)
		}
		runtime.ObservationProbe, runtime.ObservationError = "failed", &message
		return runtime, control.HealthSnapshot{}, nil
	}
	runtime.ObservationProbe, runtime.Observation = "answered", health.Observation
	return runtime, health, nil
}

func formatMemberRoster(members []broker.MemberActivity) string {
	if len(members) == 0 {
		return "0 members.\n"
	}
	var out strings.Builder
	if len(members) == 1 {
		out.WriteString("1 member:\n")
	} else {
		fmt.Fprintf(&out, "%d members:\n", len(members))
	}
	out.WriteString("  member_id  name           kind      backend   window         pane_id  idle\n")
	for _, activity := range members {
		member := activity.Member
		pane := memberPending
		if member.Placement.MuxPaneID != nil {
			pane = *member.Placement.MuxPaneID
		}
		fmt.Fprintf(&out, "  %-9d  %-13s  %-8s  %-8s  %-13s  %-7s  %s\n",
			member.MemberID, member.Name, member.Kind, member.Placement.CodingAgent,
			memberWindowLabel(member.Placement.MuxWindowName), pane, memberIdleLabel(activity.Idle))
	}
	return out.String()
}

func memberWindowLabel(window *string) string {
	if window == nil {
		return memberPending
	}
	label := *window
	if !strings.ContainsFunc(label, func(r rune) bool {
		return unicode.IsControl(r) || r == '\u2028' || r == '\u2029'
	}) {
		return label
	}
	var out strings.Builder
	out.WriteByte('"')
	for _, r := range label {
		switch r {
		case '\x00':
			out.WriteString(`\0`)
		case '\t':
			out.WriteString(`\t`)
		case '\r':
			out.WriteString(`\r`)
		case '\n':
			out.WriteString(`\n`)
		case '\\', '"':
			out.WriteByte('\\')
			out.WriteRune(r)
		default:
			if !unicode.IsPrint(r) || unicode.Is(unicode.Mn, r) || unicode.Is(unicode.Me, r) {
				fmt.Fprintf(&out, `\u{%x}`, r)
			} else {
				out.WriteRune(r)
			}
		}
	}
	out.WriteByte('"')
	return out.String()
}

func memberIdleLabel(idle *int64) string {
	switch {
	case idle == nil:
		return "-"
	case *idle < 0:
		panic("member idle must be nonnegative")
	case *idle < 60:
		return fmt.Sprintf("%ds", *idle)
	case *idle < 3600:
		return fmt.Sprintf("%dm", *idle/60)
	default:
		return fmt.Sprintf("%dh", *idle/3600)
	}
}

func formatMemberDetail(member broker.MemberRecord, runtime *memberRuntimeJSON, delivery *doctor.MessageDelivery) string {
	var out strings.Builder
	fmt.Fprintf(&out, "%d %s window=%s\n", member.MemberID, member.Name, memberWindowLabel(member.Placement.MuxWindowName))
	if runtime != nil {
		fmt.Fprintf(&out, "Runtime: run=%d mode=%s status=%s observation=%s\n",
			runtime.RunID, runtime.ResolvedMode, runtime.Status, runtime.observationLabel())
	}
	if delivery != nil {
		detail := strings.NewReplacer("\n", `\n`, "\r", `\r`).Replace(delivery.Detail("state"))
		fmt.Fprintf(&out, "Message delivery: %s\n", detail)
	}
	return out.String()
}

func (runtime memberRuntimeJSON) observationLabel() string {
	switch runtime.ObservationProbe {
	case "skipped":
		return "-"
	case "failed":
		return "unavailable"
	case "answered":
		health := runtime.Observation
		if health == nil {
			return "pending"
		}
		text := health.Eligibility
		if health.Degraded {
			text += " degraded"
		}
		if geometry := health.Geometry; geometry != nil && geometry.BelowMinimum {
			text += fmt.Sprintf(" geometry=%dx%d below_minimum", geometry.Rows, geometry.Columns)
		}
		return text
	default:
		panic("unknown member observation probe: " + runtime.ObservationProbe)
	}
}
