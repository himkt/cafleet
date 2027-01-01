package lifecycle

import (
	"context"
	"encoding/json/v2"
	"errors"
	"fmt"
	"reflect"
	"strings"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/clock"
	"github.com/himkt/cafleet/internal/control"
	"github.com/ncruces/go-sqlite3"
)

type PermissionInspectInput struct {
	InteractionID, EventID, DirectorMemberID int64
}

type PermissionRespondInput struct {
	InteractionID, EventID, DirectorMemberID int64
	ExpectedRunID, ExpectedOwnerEpoch        int64
	RequestToken                             string
	Decision, Choice                         *string
}

type MissingEvidence string

const permissionOpenMismatch = "permission inspection current event/interaction/message mismatch"

type permissionTarget struct {
	run       broker.RunRecord
	placement broker.Placement
	opening   broker.RuntimeEventView
}

func InspectPermission(conn *sqlite3.Conn, settings InputSettings, input PermissionInspectInput, deadline time.Time) (control.InputInspection, []MissingEvidence, error) {
	return InspectPermissionWithHost(conn, settings, input, deadline, NativeInputHost())
}

func InspectPermissionWithHost(conn *sqlite3.Conn, settings InputSettings, input PermissionInspectInput, deadline time.Time, host InputCommandHost) (control.InputInspection, []MissingEvidence, error) {
	ctx := InputContext{InteractionID: &input.InteractionID}
	if min(input.InteractionID, input.EventID, input.DirectorMemberID) <= 0 {
		return control.InputInspection{}, nil, ctx.Failure(errors.New("positive permission request IDs are required"))
	}
	deadline, err := InheritedInputDeadline(conn, deadline, host.Now)
	if err != nil {
		return control.InputInspection{}, nil, ctx.Failure(err)
	}
	target, err := resolvePermissionTarget(conn, settings, input, 0, 0, deadline, host.Now, &ctx)
	if err != nil {
		return control.InputInspection{}, nil, ctx.Failure(err)
	}
	request := control.InputRequest{Kind: "permission_inspect", InteractionID: input.InteractionID, EventID: input.EventID}
	var inspection control.InputInspection
	err = exchangePermission(conn, settings, target, request, deadline, host, func(reply control.InputReply) error {
		if reply.Inspection == nil {
			return errors.New("permission inspection requires its typed reply")
		}
		if err := validatePermissionInspection(*reply.Inspection, target); err != nil {
			return err
		}
		inspection = *reply.Inspection
		return nil
	})
	if err != nil {
		return control.InputInspection{}, nil, ctx.Failure(err)
	}
	missing := []MissingEvidence{}
	if target.opening.Interaction.Classification != "question" {
		missing = []MissingEvidence{"operation", "arguments", "cwd", "environment", "targets", "effects", "choice_scope"}
	}
	return inspection, missing, nil
}

func RespondPermission(conn *sqlite3.Conn, settings InputSettings, input PermissionRespondInput, deadline time.Time) (control.InputPermissionResponse, error) {
	return RespondPermissionWithHost(conn, settings, input, deadline, NativeInputHost())
}

func RespondPermissionWithHost(conn *sqlite3.Conn, settings InputSettings, input PermissionRespondInput, deadline time.Time, host InputCommandHost) (_ control.InputPermissionResponse, err error) {
	ctx := InputContext{RunID: &input.ExpectedRunID, InteractionID: &input.InteractionID}
	defer func() {
		if err != nil {
			if token := input.RequestToken; token != "" && strings.Contains(err.Error(), token) {
				err = permissionRedactedError{cause: err, message: strings.ReplaceAll(err.Error(), token, "[redacted]")}
			}
			err = ctx.Failure(err)
		}
	}()
	if min(input.InteractionID, input.EventID, input.DirectorMemberID, input.ExpectedRunID, input.ExpectedOwnerEpoch) <= 0 {
		return control.InputPermissionResponse{}, errors.New("positive permission request IDs and owner epoch are required")
	}
	if len(input.RequestToken) != 64 || strings.ContainsFunc(input.RequestToken, func(r rune) bool {
		return !(r >= '0' && r <= '9' || r >= 'a' && r <= 'f')
	}) {
		return control.InputPermissionResponse{}, errors.New("a lowercase 64-hex request token is required")
	}
	deadline, err = InheritedInputDeadline(conn, deadline, host.Now)
	if err != nil {
		return control.InputPermissionResponse{}, err
	}
	inspection := PermissionInspectInput{InteractionID: input.InteractionID, EventID: input.EventID, DirectorMemberID: input.DirectorMemberID}
	target, err := resolvePermissionTarget(conn, settings, inspection, input.ExpectedRunID, input.ExpectedOwnerEpoch, deadline, host.Now, &ctx)
	if err != nil {
		return control.InputPermissionResponse{}, err
	}
	request := control.InputRequest{Kind: "permission_respond", InteractionID: input.InteractionID, EventID: input.EventID,
		RequestToken: input.RequestToken, Decision: input.Decision, Choice: input.Choice}
	var response control.InputPermissionResponse
	err = exchangePermission(conn, settings, target, request, deadline, host, func(reply control.InputReply) error {
		if reply.PermissionResponse == nil {
			return errors.New("permission response requires its typed reply")
		}
		if err := validatePermissionResponse(*reply.PermissionResponse, target.run, input); err != nil {
			return err
		}
		response = *reply.PermissionResponse
		return nil
	})
	if err != nil {
		return control.InputPermissionResponse{}, err
	}
	return response, nil
}

type permissionRedactedError struct {
	cause   error
	message string
}

func (err permissionRedactedError) Error() string { return err.message }
func (err permissionRedactedError) Unwrap() error { return err.cause }

func resolvePermissionTarget(conn *sqlite3.Conn, settings InputSettings, input PermissionInspectInput,
	expectedRun, expectedEpoch int64, deadline time.Time, now func() time.Time, ctx *InputContext) (permissionTarget, error) {
	var target permissionTarget
	err := withPermissionView(conn, deadline, now, func() error {
		if expectedRun == 0 {
			if err := requirePermissionInteraction(conn, input.InteractionID); err != nil {
				return err
			}
		} else if _, err := broker.GetRun(conn, expectedRun); err != nil {
			return err
		}
		opening, err := broker.GetEvent(conn, input.EventID)
		if err != nil {
			return err
		}
		run := opening.Run.Run
		if expectedRun == 0 {
			ctx.RunID = &run.RunID
			if run.DirectorMemberID != input.DirectorMemberID {
				return errors.New("permission inspection identity mismatch")
			}
		} else {
			if run.RunID != expectedRun || run.DirectorMemberID != input.DirectorMemberID ||
				!permissionOpeningMatches(opening, run, input.InteractionID, input.EventID) {
				return errors.New("permission run/event/interaction/Director association mismatch")
			}
			if run.OwnerEpoch != expectedEpoch {
				return errors.New("permission owner epoch changed")
			}
		}
		if err := verifyPermissionOpening(conn, opening, run, input.InteractionID, input.EventID, false); err != nil {
			return err
		}
		member, err := broker.GetMember(conn, run.MemberID, run.FleetID)
		if err != nil {
			return err
		}
		if member == nil {
			return errors.New("permission member placement unavailable")
		}
		if err := ValidateSubmissionTarget(conn, settings, run, member.Placement); err != nil {
			return err
		}
		target = permissionTarget{run: run, placement: member.Placement, opening: opening}
		return nil
	})
	return target, err
}

func requirePermissionInteraction(conn *sqlite3.Conn, interactionID int64) (err error) {
	stmt, _, err := conn.Prepare("SELECT 1 FROM member_interactions WHERE interaction_id=?1")
	if err != nil {
		return err
	}
	defer func() {
		if closeErr := stmt.Close(); err == nil {
			err = closeErr
		}
	}()
	if err := stmt.BindInt64(1, interactionID); err != nil {
		return err
	}
	if !stmt.Step() {
		if err := stmt.Err(); err != nil {
			return err
		}
		return fmt.Errorf("Interaction %d not found", interactionID)
	}
	return nil
}

func exchangePermission(conn *sqlite3.Conn, settings InputSettings, target permissionTarget, request control.InputRequest,
	deadline time.Time, host InputCommandHost, accept func(control.InputReply) error) (err error) {
	sample, err := host.Sample()
	if err != nil {
		return err
	}
	expires, err := clock.Capture(deadline, sample)
	if err != nil {
		return err
	}
	request.Identity = artifact.ControlIdentityFromRun(target.run)
	request.ExpiresAtMonoNS = expires
	if _, err := control.EncodeInputRequest(request); err != nil {
		return err
	}
	held, err := host.Lock(settings.DatabaseURL, target.placement, deadline)
	if err != nil {
		return err
	}
	if held == nil {
		return errors.New("permission pane input lock is busy")
	}
	defer func() { err = errors.Join(err, held.Close()) }()
	revalidate := func(allowClosure bool) error {
		if err := checkLaunchDeadline(host.Now(), deadline); err != nil {
			return err
		}
		if err := ValidateInputBinding(settings, target.placement, held); err != nil {
			return err
		}
		return withPermissionView(conn, deadline, host.Now, func() error {
			if err := ValidateSubmissionTarget(conn, settings, target.run, target.placement); err != nil {
				return err
			}
			opening, err := broker.GetEvent(conn, request.EventID)
			if err != nil {
				return err
			}
			if err := verifyPermissionOpening(conn, opening, target.run, request.InteractionID, request.EventID, allowClosure); err != nil {
				return err
			}
			if !samePermissionOpening(opening, target.opening) {
				if request.Kind == "permission_inspect" {
					return errors.New("permission inspection association changed")
				}
				return errors.New("permission response association changed")
			}
			return nil
		})
	}
	if err := revalidate(false); err != nil {
		return err
	}
	if err := VerifyInputHealth(host, target.run, deadline); err != nil {
		return err
	}
	if err := revalidate(false); err != nil {
		return err
	}
	reply, err := host.Exchange(target.run, request, deadline)
	if err != nil {
		return err
	}
	if request.Kind == "permission_inspect" {
		if err := revalidate(false); err != nil {
			return err
		}
	}
	if err := accept(reply); err != nil {
		return err
	}
	if request.Kind == "permission_respond" {
		if err := revalidate(true); err != nil {
			return err
		}
	}
	return checkLaunchDeadline(host.Now(), deadline)
}

func withPermissionView(conn *sqlite3.Conn, deadline time.Time, now func() time.Time, work func() error) error {
	return inputDatabaseBudget(conn, deadline, now, func() (err error) {
		if !conn.GetAutocommit() {
			return errors.New("permission client requires an idle SQLite connection")
		}
		if err := conn.Exec("BEGIN DEFERRED"); err != nil {
			return err
		}
		defer func() {
			if !conn.GetAutocommit() {
				interrupt := conn.GetInterrupt()
				conn.SetInterrupt(context.WithoutCancel(interrupt))
				defer conn.SetInterrupt(interrupt)
				if cleanup := conn.Exec("ROLLBACK"); cleanup != nil {
					err = errors.Join(err, fmt.Errorf("roll back permission view: %w", cleanup))
				}
			}
		}()
		if err := work(); err != nil {
			return err
		}
		if err := checkLaunchDeadline(now(), deadline); err != nil {
			return err
		}
		return conn.Exec("COMMIT")
	})
}

func permissionOpeningMatches(opening broker.RuntimeEventView, run broker.RunRecord, interactionID, eventID int64) bool {
	event, interaction := opening.Event, opening.Interaction
	return event.EventID == eventID && event.RunID == run.RunID && event.Kind == "interaction_opened" &&
		event.NotificationState == "inbox" && event.MessageID != nil && *event.MessageID > 0 &&
		launchValueMatches(event.InteractionID, interactionID) && interaction != nil && interaction.InteractionID == interactionID &&
		interaction.RunID == run.RunID && (interaction.Classification == "permission_request" || interaction.Classification == "question")
}

func verifyPermissionOpening(conn *sqlite3.Conn, opening broker.RuntimeEventView, run broker.RunRecord, interactionID, eventID int64, allowClosure bool) error {
	if !permissionOpeningMatches(opening, run, interactionID, eventID) || (!allowClosure && opening.Interaction.ClosedAt != nil) {
		if allowClosure {
			return errors.New("permission run/event/interaction/Director association mismatch")
		}
		return errors.New(permissionOpenMismatch)
	}
	director, err := broker.GetMember(conn, run.DirectorMemberID, run.FleetID)
	if err != nil {
		return err
	}
	if director == nil {
		return errors.New("permission Director is absent")
	}
	if director.Kind != "director" {
		return errors.New("permission Director is inactive")
	}
	return nil
}

func samePermissionOpening(current, original broker.RuntimeEventView) bool {
	a, b := current.Interaction, original.Interaction
	return reflect.DeepEqual(current.Event, original.Event) && a != nil && b != nil &&
		a.InteractionID == b.InteractionID && a.RunID == b.RunID && a.EpisodeSeq == b.EpisodeSeq && a.Classification == b.Classification
}

func validatePermissionInspection(reply control.InputInspection, target permissionTarget) error {
	run, opening := target.run, target.opening
	interaction := opening.Interaction
	if reply.EventID != opening.Event.EventID || !launchValueMatches(opening.Event.MessageID, reply.MessageID) ||
		reply.MemberID != run.MemberID || reply.FleetID != run.FleetID || reply.DirectorMemberID != run.DirectorMemberID ||
		reply.RunID != run.RunID || reply.OwnerEpoch != run.OwnerEpoch || reply.InteractionID != interaction.InteractionID ||
		reply.EpisodeSeq != interaction.EpisodeSeq || reply.Backend != run.Backend || !samePermissionOption(reply.NativeVersion, run.NativeVersion) {
		return errors.New("permission inspection reply identity mismatch")
	}
	var evidence struct {
		Backend       string  `json:"backend"`
		NativeVersion *string `json:"native_version"`
		ScreenSeq     *uint64 `json:"screen_seq"`
	}
	if err := json.Unmarshal(reply.Evidence, &evidence); err != nil || evidence.Backend != run.Backend ||
		!samePermissionOption(evidence.NativeVersion, run.NativeVersion) || !launchValueMatches(evidence.ScreenSeq, reply.OutputSeq) {
		return errors.New("permission inspection evidence identity mismatch")
	}
	if err := broker.ValidateEvidence(reply.Evidence); err != nil {
		return err
	}
	switch reply.AnswerCapability {
	case "tested":
		decisionChoices := len(reply.SupportedDecisions) > 0 && len(reply.SupportedChoices) == 0
		questionChoices := len(reply.SupportedDecisions) == 0 && len(reply.SupportedChoices) > 0
		if reply.RequestToken == nil || reply.Visibility != "visible" || reply.CapabilityReason != nil ||
			!launchValueMatches(reply.Classification, string(interaction.Classification)) ||
			(interaction.Classification == "question" && !questionChoices) || (interaction.Classification != "question" && !decisionChoices) {
			return errors.New("permission inspection capability fields disagree")
		}
	case "unknown":
		if reply.RequestToken != nil || len(reply.SupportedDecisions) != 0 || len(reply.SupportedChoices) != 0 ||
			reply.CapabilityReason == nil || strings.TrimSpace(*reply.CapabilityReason) == "" {
			return errors.New("permission inspection unavailable fields disagree")
		}
	default:
		return errors.New("permission inspection capability fields disagree")
	}
	if rule := reply.AnswerRuleID; rule != nil && (len(*rule) > 256 || strings.TrimSpace(*rule) == "") {
		return errors.New("permission inspection answer rule is invalid")
	}
	return nil
}

func validatePermissionResponse(reply control.InputPermissionResponse, run broker.RunRecord, input PermissionRespondInput) error {
	if reply.MemberID != run.MemberID || reply.RunID != input.ExpectedRunID || reply.OwnerEpoch != input.ExpectedOwnerEpoch ||
		reply.InteractionID != input.InteractionID || reply.EventID != input.EventID ||
		!samePermissionOption(reply.Decision, input.Decision) || !samePermissionOption(reply.Choice, input.Choice) {
		return errors.New("permission response reply identity mismatch")
	}
	return nil
}

func samePermissionOption(a, b *string) bool {
	if a == nil || b == nil {
		return a == b
	}
	return *a == *b
}
