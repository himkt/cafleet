package runner

import (
	"errors"
	"io"
	"reflect"
	"slices"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/authority"
	"github.com/himkt/cafleet/internal/backend"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/detector"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

type CoordinatorOptions struct {
	Run                    broker.RunRecord
	Placement              broker.Placement
	DatabaseURL            string
	Transport              *Transport
	Now                    func() time.Time
	DeliveryStallBound     time.Duration
	EnqueueDeliveryResult  func(broker.UnpublishedDeliveryResult) error
	EnqueueDeliveryStalled func(inputID, blockedByInputID *int64, waitingSince time.Time) error
}

type CoordinatorObservation struct {
	View            detector.View
	PreviewOccupied bool
	Ordered         *ObservationController
}

type CoordinatorTurn struct {
	Observation CoordinatorObservation
	Proof       *DrainedInput
	Outer       io.Reader
	Native      io.ReadWriter
}

type InputCoordinator struct {
	conn                *sqlite3.Conn
	options             CoordinatorOptions
	agent               backend.Agent
	writer              *NativeWriter
	active              *coordinatorAttempt
	queue               []coordinatorInput
	last                *control.InputSubmission
	permission          *coordinatorPermission
	permissionAuthority *authority.Controller
	validateBoundary    func() error
	reconciliation      *coordinatorReconciliation
	closing             bool
	deferredFailure     bool
	previewReadError    error
	deliveryStage       retainedDeliveryStage
	deliveryResult      *broker.UnpublishedDeliveryResult
	deliveryResultError error
	deliveryHead        deliveryWait
	deliveryBlocker     deliveryWait
}

type coordinatorInput struct {
	receipt          broker.InputOperation
	literal          string
	tooSmallAtResize *uint64
}

func NewInputCoordinator(conn *sqlite3.Conn, options CoordinatorOptions) (*InputCoordinator, error) {
	if conn == nil || options.Transport == nil || options.Now == nil || options.Run.OwnerKind != "runner" {
		return nil, errors.New("input coordinator requires a runner owner, database, transport and clock")
	}
	if options.DeliveryStallBound < 0 {
		return nil, errors.New("input delivery stall bound must be positive")
	}
	if options.DeliveryStallBound == 0 {
		options.DeliveryStallBound = defaultDeliveryStallBound
	}
	agent, ok := backend.Lookup(options.Run.Backend)
	if !ok {
		return nil, errors.New("input coordinator run backend is unknown")
	}
	c := &InputCoordinator{conn: conn, options: options, agent: agent, writer: NewNativeWriter(options.Transport)}
	if err := c.checkOwner(); err != nil {
		return nil, err
	}
	return c, nil
}

func (c *InputCoordinator) checkOwner() error {
	run, err := broker.ValidateOwner(c.conn, c.options.Run.Owner())
	if err != nil {
		return err
	}
	member, err := broker.GetMember(c.conn, run.MemberID, run.FleetID)
	if err != nil {
		return err
	}
	if run.Status != "running" || run.Backend != c.options.Run.Backend || member == nil || member.Runtime == nil ||
		!artifact.ControlIdentityFromRun(c.options.Run).Same(artifact.ControlIdentityFromRun(member.Runtime.Run)) {
		return errors.New("input coordinator current run changed")
	}
	if !reflect.DeepEqual(member.Placement, c.options.Placement) {
		return errors.New("input member placement changed")
	}
	return nil
}

func (c *InputCoordinator) checkDeadline(deadline time.Time) error {
	if !c.options.Now().Before(deadline) {
		return errTransportDeadline
	}
	return nil
}

func (c *InputCoordinator) withBudget(deadline time.Time, work func() error) error {
	remaining := deadline.Sub(c.options.Now())
	if remaining <= 0 {
		return errTransportDeadline
	}
	return storage.WithBudget(c.conn, time.Now().Add(remaining), func() error {
		err := work()
		if interrupted := c.conn.GetInterrupt().Err(); errors.Is(err, sqlite3.INTERRUPT) && interrupted != nil {
			return interrupted
		}
		return err
	})
}

func (c *InputCoordinator) Receive(request control.InputRequest, observation CoordinatorObservation, deadline time.Time) (reply *control.InputReply, err error) {
	if !request.Identity.Same(artifact.ControlIdentityFromRun(c.options.Run)) {
		return nil, errors.New("input request identity changed")
	}
	err = c.withBudget(deadline, func() error {
		if err := c.checkOwner(); err != nil {
			return err
		}
		var err error
		switch request.Kind {
		case "submit_prompt", "submit_exec":
			reply, err = c.receiveInput(request, observation, deadline)
		case "receipt":
			reply, err = c.receiptOperation(request, deadline, nil)
		case "permission_inspect":
			reply, err = c.receivePermission(request, observation, deadline)
		case "permission_respond":
			blocked, err := broker.HasUnresolvedOrdinaryAttempt(c.conn, c.options.Run.RunID)
			if err != nil {
				return err
			}
			if c.reconciliation != nil {
				reply = c.permissionReply(request, authority.Reply{Status: authority.Held, Reason: "input reconciliation is pending"}, c.options.Transport.Snapshot().OutputSequence)
				return nil
			}
			if c.active != nil || blocked || c.closing {
				return errors.New("an ordinary input attempt is unresolved")
			}
			reply, err = c.receivePermission(request, observation, deadline)
			return err
		default:
			return errors.New("unknown input operation")
		}
		return err
	})
	return reply, err
}

func (c *InputCoordinator) CanStagePreview() bool {
	if len(c.queue) != 0 {
		return false
	}
	return c.CanEnterPreview()
}

func coordinatorLine(value string) bool {
	return utf8.ValidString(value) && strings.TrimSpace(value) != "" &&
		!strings.ContainsFunc(value, func(r rune) bool { return r < 32 || r == 127 })
}

func (c *InputCoordinator) receiveInput(request control.InputRequest, observation CoordinatorObservation, deadline time.Time) (*control.InputReply, error) {
	if strings.TrimSpace(request.OperationKey) == "" || !utf8.ValidString(request.OperationKey) || !coordinatorLine(request.Literal) {
		return nil, errors.New("composer submission requires an operation key and one nonempty line without control characters")
	}
	kind := broker.InputKind(strings.TrimPrefix(request.Kind, "submit_"))
	digest, err := broker.InputPayloadDigest(c.options.Run.RunID, kind, request.Literal)
	if err != nil {
		return nil, err
	}
	prior, err := broker.FindInput(c.conn, c.options.Run.RunID, request.OperationKey)
	if err != nil {
		return nil, err
	}
	if prior != nil {
		if prior.Kind != kind || prior.PayloadDigest != digest {
			return nil, errors.New("conflicting input operation key reuse")
		}
		return c.submission(*prior, nil), nil
	}
	if c.closing || c.deferredFailure {
		return nil, errors.New("input coordinator is fenced")
	}
	plan := c.agent.ComposerPlan(backend.ComposerOperation(kind))
	if _, err := plan.LiteralStage(request.Literal, plan.LiteralFraming()); err != nil {
		return &control.InputReply{Submission: &control.InputSubmission{Status: "rejected", Stage: "zero_bytes", Reason: new(err.Error())}}, nil
	}
	blocked, err := broker.HasUnresolvedOrdinaryAttempt(c.conn, c.options.Run.RunID)
	if err != nil {
		return nil, err
	}
	var deferReason *string
	if observation.PreviewOccupied || c.active != nil || c.permission != nil || c.reconciliation != nil ||
		c.deliveryResult != nil || len(c.queue) > 0 || blocked {
		deferReason = new("earlier_input")
	} else {
		inspection, err := c.inspectComposer(observation.View, kind, coordinatorChunks(kind, request.Literal))
		if err != nil {
			return nil, err
		}
		if !emptyCoordinatorComposer(inspection) {
			deferReason = new("composer_unavailable")
		} else if reason := c.plainLimit(plan, observation.View, request.Literal); reason != "" {
			return &control.InputReply{Submission: &control.InputSubmission{Status: "rejected", Stage: "zero_bytes", Reason: &reason}}, nil
		} else if !inspection.Fits {
			deferReason = new("composer_too_small")
		}
	}
	if err := c.checkDeadline(deadline); err != nil {
		return nil, err
	}
	reservation, err := broker.ReserveInputWithProvenance(c.conn, c.options.Run.Owner(), broker.NewInput{
		OperationKey: request.OperationKey, Kind: kind, PayloadDigest: digest,
	}, deferReason)
	if err != nil {
		return nil, err
	}
	if !reservation.Inserted {
		return c.submission(reservation.Input, nil), nil
	}
	input := coordinatorInput{receipt: reservation.Input, literal: request.Literal}
	if deferReason != nil {
		if *deferReason == "composer_too_small" {
			input.tooSmallAtResize = new(c.options.Transport.ResizeGeneration())
		}
		c.queue = append(c.queue, input)
		return c.submission(reservation.Input, nil), nil
	}
	c.active = &coordinatorAttempt{input: input, expires: deadline}
	return nil, nil
}

func (c *InputCoordinator) receiptOperation(request control.InputRequest, deadline time.Time, pending *coordinatorReconciliation) (_ *control.InputReply, err error) {
	if request.Action == "query" {
		if strings.TrimSpace(request.OperationKey) == "" {
			return nil, errors.New("input query requires an operation key")
		}
		input, err := broker.FindInput(c.conn, c.options.Run.RunID, request.OperationKey)
		if err != nil || input == nil {
			return &control.InputReply{Receipt: &control.InputReceiptReply{Status: "missing"}}, err
		}
		return receiptReply("present", input.InputID), nil
	}
	if request.InputID <= 0 || (request.Action != "reconcile" && request.Action != "retire") {
		return nil, errors.New("receipt operation requires a positive receipt ID and a valid action")
	}
	if c.active != nil || c.permission != nil {
		return nil, errors.New("receipt operation requires no active input writer")
	}
	if c.reconciliation != pending {
		return nil, errors.New("another reconciliation is pending")
	}
	tx, err := c.conn.BeginImmediate()
	if err != nil {
		return nil, err
	}
	defer tx.End(&err)
	if err := c.checkOwner(); err != nil {
		return nil, err
	}
	input, err := broker.GetInput(c.conn, request.InputID)
	if err != nil {
		return nil, err
	}
	if input.RunID != c.options.Run.RunID {
		return nil, errors.New("receipt belongs to another run")
	}
	if pending != nil && !reflect.DeepEqual(pending.input, input) {
		return nil, errors.New("pinned input changed while awaiting its first delivery result")
	}
	if err := c.checkDeadline(deadline); err != nil {
		return nil, err
	}
	if request.Action == "retire" {
		if input.State != "settled" {
			return nil, errors.New("retirement requires a settled receipt")
		}
		return receiptReply("retired", input.InputID), nil
	}
	if err := validateCoordinatorSettlement(input, request); err != nil {
		return nil, err
	}
	if input.State == "accepted" && input.DeferredAt != nil && request.Disposition != "submitted" {
		committed, err := broker.SubmittedResultCommitted(c.conn, input)
		if err != nil {
			return nil, err
		}
		if !committed {
			if err := tx.Commit(); err != nil {
				return nil, err
			}
			if pending == nil {
				c.reconciliation = &coordinatorReconciliation{request: request, input: input, deadline: deadline}
			}
			return nil, nil
		}
	}
	if input.State != "settled" {
		if _, err := broker.SettleOwnedInputInTransaction(c.conn, c.options.Run.Owner(), input, request.Disposition, request.EvidenceRef); err != nil {
			return nil, err
		}
	}
	if err := c.checkDeadline(deadline); err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, err
	}
	c.queue = slices.DeleteFunc(c.queue, func(item coordinatorInput) bool { return item.receipt.InputID == input.InputID })
	return receiptReply("settled", input.InputID), nil
}

func validateCoordinatorSettlement(input broker.InputOperation, request control.InputRequest) error {
	if len(request.EvidenceRef) > 2048 || !coordinatorLine(request.EvidenceRef) {
		return errors.New("reconciliation requires valid evidence")
	}
	if input.State == "settled" {
		if input.Disposition == nil || *input.Disposition != request.Disposition {
			return errors.New("settled input disposition changed")
		}
		return nil
	}
	if input.State != request.ExpectedState {
		return errors.New("input state changed")
	}
	switch request.Disposition {
	case "not_submitted":
		return nil
	case "submitted", "abandoned_uncertain":
		if input.State != "ready" {
			return nil
		}
	}
	return errors.New("invalid reconciliation disposition for input state")
}

func receiptReply(status string, id int64) *control.InputReply {
	return &control.InputReply{Receipt: &control.InputReceiptReply{Status: status, InputID: &id}}
}

func (c *InputCoordinator) submission(input broker.InputOperation, progress *coordinatorAttempt) *control.InputReply {
	delivery := input.Delivery()
	reply := &control.InputSubmission{InputID: &input.InputID, Delivery: &delivery}
	switch {
	case delivery.Status == "submitted":
		reply.Status, reply.Stage = "accepted", "submitted"
	case delivery.Status == "queued":
		reply.Status, reply.Stage, reply.Reason = "queued", "zero_bytes", delivery.Reason
	case delivery.Status == "held":
		reply.Status, reply.Stage, reply.Reason = "held", "zero_bytes", new("input requires live proven-zero revalidation")
	case input.State == "settled":
		reply.Status, reply.Stage, reply.Reason = "rejected", "zero_bytes", new("input operation key is consumed")
	case delivery.Status == "uncertain":
		reply.Status, reply.Stage = "uncertain", "unknown"
		if input.StopCause != nil {
			reply.Reason = new(string(*input.StopCause))
			switch *input.StopCause {
			case "submit_unconfirmed":
				reply.Stage = "submitted"
			case "short_write", "literal_mismatch", "composer_clipped", "composer_unreadable":
				reply.Stage = "partial"
			}
		}
	default:
		panic("invalid ordinary input delivery projection")
	}
	if progress == nil && c.active != nil && c.active.input.receipt.InputID == input.InputID {
		progress = c.active
	}
	if progress != nil && progress.stage != "" {
		reply.Stage, reply.OutputSeq = progress.stage, &progress.outputSequence
	} else if c.last != nil && *c.last.InputID == input.InputID && c.last.Status == reply.Status {
		reply.Stage, reply.OutputSeq = c.last.Stage, c.last.OutputSeq
	}
	return &control.InputReply{Submission: reply}
}
