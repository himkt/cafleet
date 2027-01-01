//go:build darwin || linux

package director

import (
	"context"
	"errors"
	"fmt"
	"io"
	"reflect"
	"time"

	"github.com/himkt/cafleet/internal/backend"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/detector"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/lifecycle"
	"github.com/himkt/cafleet/internal/lookup"
	"github.com/himkt/cafleet/internal/mux"
	"github.com/himkt/cafleet/internal/runner"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

type RelayHost interface {
	Next() (RelayTick, error)
	WriteChild([]byte) (int, error)
	DrainAfterExit(time.Time) error
	Shutdown() error
	RestoreTerminal() error
	Diagnostic(string)
}

type RelayTick struct {
	Now                                                         time.Time
	Observation                                                 *RelayObservation
	Attachment                                                  *RelayAttachment
	NativeExit                                                  *lifecycle.ChildExit
	ChildEOF, OuterEOF, Terminating, EditorInput, ResizePending bool
}

type RelayObservation struct {
	View                            detector.View
	Sequence                        uint64
	Current, Failed, BracketedPaste bool
}

type RelayAttachment struct {
	Conn            *sqlite3.Conn
	Database        storage.Identity
	Agent, Version  string
	Native          host.ProcessIdentity
	Server          mux.CallerServer
	Context         mux.PaneContext
	Complete        func(error)
	Close           func() error
	Lookup          *lookup.Lookup
	requestDeadline time.Time
}

const (
	relayTurnBudget  = 200 * time.Millisecond
	relayDrainBudget = 250 * time.Millisecond
)

type relayState struct {
	host                         RelayHost
	conn                         *sqlite3.Conn
	connClose                    func() error
	session                      *Session
	agent                        backend.Agent
	lookup                       *lookup.Lookup
	binding                      *Binding
	preview                      *runner.Preview
	status                       *StatusEndpoint
	now, nextSample, nextPreview time.Time
	latest                       *RelayObservation
	generation, gaps             uint64
	verifiedSubmit               uint64
	delivery                     control.DirectorDelivery
	lastUncertain                *int64
}

func RunRelay(host RelayHost) (_ int, err error) {
	relay := relayState{host: host}
	defer func() { err = errors.Join(err, host.RestoreTerminal()) }()
	defer func() { err = errors.Join(err, host.Shutdown()) }()
	defer relay.cleanup()
	for {
		tick, nextErr := host.Next()
		relay.now = tick.Now
		if tick.NativeExit != nil {
			relay.completeAttachment(tick.Attachment, errors.New("native Director exited before attachment"))
			status, statusErr := lifecycle.RunnerExitStatus(tick.NativeExit, true)
			return int(status), errors.Join(nextErr, statusErr, host.DrainAfterExit(tick.Now.Add(relayDrainBudget)))
		}
		if nextErr != nil || tick.ChildEOF || tick.OuterEOF || tick.Terminating {
			refusal := nextErr
			if refusal == nil {
				refusal = errors.New("Director relay stopped before attachment")
			}
			relay.completeAttachment(tick.Attachment, refusal)
			if errors.Is(nextErr, io.EOF) {
				nextErr = nil
			}
			return 1, nextErr
		}
		if tick.Attachment != nil {
			relay.completeAttachment(tick.Attachment, relay.attach(tick))
		}
		relay.advance(tick)
	}
}

func (relay *relayState) completeAttachment(attachment *RelayAttachment, cause error) {
	if attachment == nil {
		return
	}
	if cause != nil {
		relay.host.Diagnostic("PTY request failed: " + cause.Error())
	}
	if attachment.Close != nil && attachment.Conn != relay.conn {
		if err := attachment.Close(); err != nil {
			relay.host.Diagnostic("Director attachment connection cleanup failed: " + err.Error())
		}
		attachment.Close = nil
	}
	if complete := attachment.Complete; complete != nil {
		attachment.Complete = nil
		complete(cause)
	}
}

func (relay *relayState) attach(tick RelayTick) error {
	attachment := tick.Attachment
	deadline := tick.Now.Add(relayTurnBudget)
	if !attachment.requestDeadline.IsZero() && attachment.requestDeadline.Before(deadline) {
		deadline = attachment.requestDeadline
	}
	if !attachment.requestDeadline.IsZero() && !time.Now().Before(deadline) {
		return context.DeadlineExceeded
	}
	agent, ok := backend.Lookup(attachment.Agent)
	if !ok {
		return fmt.Errorf("unsupported Director attachment agent %q", attachment.Agent)
	}
	if err := requireRelayVersion(agent, attachment.Version); err != nil {
		return err
	}
	guard := relayChatGuard(agent, tick)
	if guard == "" || (relay.latest != nil && tick.Observation.Sequence < relay.latest.Sequence) {
		return errors.New("fleet create requires an interactive chat editor")
	}
	if attachment.Conn == nil {
		return errors.New("Director attachment requires a registry connection")
	}
	if (attachment.Server.Backend != "tmux" && attachment.Server.Backend != "herdr") ||
		attachment.Server.Name == "" || attachment.Context.Session == "" || attachment.Context.WindowID == "" || attachment.Context.PaneID == "" {
		return errors.New("Director attachment requires a concrete multiplexer pane")
	}
	return storage.WithBudget(attachment.Conn, deadline, func() error {
		selected, err := storage.ReadIdentity(attachment.Conn)
		if err != nil {
			return err
		}
		if !attachment.Database.Same(selected) {
			return errors.New("runtime database identity changed")
		}
		if relay.session != nil {
			if !relay.session.Database.Same(selected) || relay.session.Agent != attachment.Agent || relay.session.Server != attachment.Server ||
				relay.session.Context != attachment.Context || relay.session.Native == nil || *relay.session.Native != attachment.Native {
				return errors.New("Director session identity changed")
			}
			_, err := relay.session.reload(attachment.Conn, "Director session identity changed")
			return err
		}
		session, err := Attach(attachment.Conn, attachment.Agent, attachment.Server, attachment.Context, attachment.Native)
		if err != nil {
			return err
		}
		relay.conn, relay.connClose, relay.session = attachment.Conn, attachment.Close, session
		attachment.Close = nil
		relay.agent, relay.lookup = agent, attachment.Lookup
		relay.lookup.Bind(attachment.Agent, attachment.Version, attachment.Native)
		return nil
	})
}

func requireRelayVersion(agent backend.Agent, version string) (err error) {
	var minimum string
	switch agent {
	case backend.Claude:
		minimum = "2.1.337"
	case backend.Codex:
		minimum = "0.177.3"
	case backend.OpenCode:
		minimum = "2.4.5"
	}
	unavailable := fmt.Errorf("Director delivery unavailable for %s %s. Use version %s or later", agent, version, minimum)
	defer func() {
		if failure := recover(); failure != nil {
			if failure != "version comparison requires a valid native version and a release minimum" {
				panic(failure)
			}
			err = unavailable
		}
	}()
	if !backend.MeetsReleaseMinimum(version, minimum) {
		return unavailable
	}
	return nil
}

func relayChatGuard(agent backend.Agent, tick RelayTick) string {
	obs := tick.Observation
	if tick.ResizePending || obs == nil || !obs.Current || obs.Failed || !obs.View.CursorKnown ||
		!obs.View.AlternateScreenKnown || obs.View.Screen.SynchronizedOutput {
		return ""
	}
	inspection, err := detector.InspectComposer(string(agent), obs.View, detector.ComposerContext{
		Source: "director", Phase: "admission", Operation: "prompt", FitCols: obs.View.PaintedCols,
	})
	if err != nil || inspection.Clipped || inspection.Scrolled || (inspection.Guard != "clear" && inspection.Guard != "queue") {
		return ""
	}
	if inspection.Guard == "queue" {
		return inspection.Guard
	}
	if inspection.Observation.VerifiedNoninteraction && inspection.Observation.MatchEvidence == "complete" &&
		(inspection.Observation.Kind == "composer_empty" || inspection.Observation.Kind == "composer_text") {
		return inspection.Guard
	}
	return ""
}

func (relay *relayState) advance(tick RelayTick) {
	host, native := relay.host.(*nativeRelayHost)
	if native {
		relay.generation = host.generation
	} else {
		if tick.EditorInput {
			relay.generation++
			relay.lookup.Cancel()
		}
		relay.lookup.Poll(tick.Now)
	}
	if tick.Observation != nil && tick.Observation.Failed {
		relay.gaps++
	}
	fresh := tick.Observation != nil && tick.Observation.Current && !tick.Observation.Failed && !tick.ResizePending &&
		(relay.latest == nil || tick.Observation.Sequence >= relay.latest.Sequence)
	if fresh {
		relay.latest = tick.Observation
	}
	if native {
		relay.trackManualSubmit(host, tick, fresh)
	}
	if relay.session == nil {
		return
	}
	defer relay.serviceStatus()
	if native {
		if tick.Now.Before(relay.nextPreview) {
			return
		}
		relay.nextPreview = tick.Now.Add(50 * time.Millisecond)
	}
	deadline := tick.Now.Add(relayTurnBudget)
	var binding *Binding
	err := storage.WithBudget(relay.conn, deadline, func() (err error) {
		tx := relay.conn.Begin()
		defer rollbackSession(relay.conn, tx, &err)
		binding, err = relay.session.Binding(relay.conn)
		if err != nil {
			return err
		}
		return tx.Commit()
	})
	if err != nil {
		var status runner.PreviewStatus
		if relay.preview != nil {
			status = relay.preview.Status()
		}
		relay.delivery = relaySample(runner.PreviewReport{Reason: "storage_unavailable"}, status)
		if !errors.Is(err, sqlite3.BUSY) && !errors.Is(err, context.DeadlineExceeded) {
			relay.gaps++
			relay.closeStatus()
			relay.host.Diagnostic("Director binding unavailable: " + err.Error())
		}
		return
	}
	if !reflect.DeepEqual(relay.binding, binding) {
		relay.closeStatus()
		relay.preview, relay.binding = nil, binding
		relay.lastUncertain = nil
		if native {
			relay.verifiedSubmit = host.transport.ManualSubmitGeneration()
			host.transport.InvalidatePreviewChat()
		}
		relay.nextSample = tick.Now
		relay.delivery = control.DirectorDelivery{State: "held", Reason: "composer_busy"}
	}
	if binding != nil && relay.status == nil {
		relay.bindStatus(*binding)
	}
	if binding == nil || relay.latest == nil {
		return
	}
	if relay.preview == nil {
		relay.preview, err = relay.newPreview(*binding)
		if err != nil {
			relay.host.Diagnostic("Director preview unavailable: " + err.Error())
			return
		}
	}
	obs := *relay.latest
	obs.View.Screen.BracketedPaste = obs.BracketedPaste && obs.View.Screen.BracketedPaste
	report, err := relay.preview.Step(runner.PreviewObservation{
		View: obs.View, ScreenSeq: obs.Sequence, EditorGeneration: relay.generation, ObservationGaps: relay.gaps,
		Quiescent: fresh, ManualInputPending: tick.EditorInput, AllowStage: fresh, AllowEnter: fresh,
	}, deadline, func(bytes []byte, cutoff time.Time) (int, error) {
		if host, ok := relay.host.(*nativeRelayHost); ok {
			return host.writePreview(bytes, cutoff)
		}
		return relay.host.WriteChild(bytes)
	})
	relay.delivery = relaySample(report, relay.preview.Status())
	if report.UncertainID != nil {
		relay.lastUncertain = report.UncertainID
	}
	if err != nil {
		relay.host.Diagnostic("Director preview failed: " + err.Error())
	}
	if fresh && !tick.Now.Before(relay.nextSample) {
		relay.nextSample = tick.Now.Add(time.Second)
		relay.publishSample(*binding, obs, deadline)
	}
}

func (relay *relayState) trackManualSubmit(host *nativeRelayHost, tick RelayTick, fresh bool) {
	transport := host.transport
	manualGeneration := transport.ManualSubmitGeneration()
	if relay.preview == nil || relay.preview.Status().OccupiedID == 0 {
		relay.verifiedSubmit = manualGeneration
		transport.InvalidatePreviewChat()
		return
	}
	if generation, outputSequence, ok := transport.VerifiedManualSubmit(); ok && generation == manualGeneration && generation > relay.verifiedSubmit {
		relay.verifiedSubmit = generation
		relay.preview.ObserveManualSubmit(outputSequence)
	}
	if !fresh || host.proof == nil || host.proof.OutputSequence != tick.Observation.Sequence || relayChatGuard(relay.agent, tick) != "clear" {
		transport.InvalidatePreviewChat()
		return
	}
	if err := transport.VerifyPreviewChat(host.proof.OutputSequence); err != nil {
		transport.InvalidatePreviewChat()
		relay.host.Diagnostic("Director manual submit observation unavailable: " + err.Error())
	}
}

func (relay *relayState) newPreview(binding Binding) (*runner.Preview, error) {
	options := runner.PreviewOptions{
		RecipientID: binding.DirectorID, Source: "director", Backend: relay.agent, Framing: relay.agent.ComposerPlan("prompt").LiteralFraming(),
		DatabaseURL: "sqlite:///" + relay.session.Database.CanonicalPath(), Placement: binding.Placement,
		Validate: func(conn *sqlite3.Conn) (bool, error) {
			current, err := relay.session.Binding(conn)
			return current != nil && reflect.DeepEqual(binding, *current), err
		},
		Now: func() time.Time { return relay.now },
	}
	if relay.lookup != nil {
		options.Submitted = relay.lookup.Submitted
		options.LookupDiagnostic = func(err error) { relay.host.Diagnostic("Director lookup unavailable: " + err.Error()) }
	}
	if host, ok := relay.host.(*nativeRelayHost); ok {
		if err := host.configureManualSubmit(relay.agent.ComposerPlan("prompt").Submit()); err != nil {
			return nil, err
		}
		options.Now = time.Now
		options.PreparePasteCleanup = host.preparePasteCleanup
	}
	return runner.NewPreview(relay.conn, options)
}

func relaySample(report runner.PreviewReport, status runner.PreviewStatus) control.DirectorDelivery {
	if status.FencedID != 0 {
		return control.DirectorDelivery{State: "unavailable", Reason: "fenced", MessageID: &status.FencedID}
	}
	if status.AccountingPending {
		return control.DirectorDelivery{State: "held", Reason: "accounting_pending", MessageID: &status.OccupiedID}
	}
	if status.OccupiedID != 0 && (report.Reason == "ready" || report.Reason == "composer_busy") {
		return control.DirectorDelivery{State: "held", Reason: "waiting_for_clear", MessageID: &status.OccupiedID}
	}
	switch report.Reason {
	case "ready":
		return control.DirectorDelivery{State: "ready", Reason: "ready"}
	case "storage_unavailable", "":
		return control.DirectorDelivery{State: "unavailable", Reason: "storage_unavailable"}
	default:
		return control.DirectorDelivery{State: "held", Reason: report.Reason}
	}
}

func (relay *relayState) publishSample(binding Binding, observation RelayObservation, deadline time.Time) {
	minimumRows, minimumCols := relay.agent.ComposerMinimum()
	screen, sample := observation.View.Screen, relay.delivery
	err := storage.WithBudget(relay.conn, deadline, func() error {
		if err := relay.session.requireDatabase(relay.conn); err != nil {
			return err
		}
		return changeSession(relay.conn, "Director binding changed before sample publication", `UPDATE director_sessions
			SET observed_at=?3,rows=?4,columns=?5,min_rows=?6,min_columns=?7,delivery_state=?8,reason=?9,message_id=?10,
				last_uncertain_at=CASE WHEN ?11 IS NOT NULL THEN ?3 ELSE last_uncertain_at END,
				last_uncertain_message_id=coalesce(?11,last_uncertain_message_id)
			WHERE session_id=?1 AND fleet_id=?2`, func(stmt *sqlite3.Stmt) error {
			bindID := func(column int, id *int64) error {
				if id == nil {
					return stmt.BindNull(column)
				}
				return stmt.BindInt64(column, *id)
			}
			return errors.Join(stmt.BindText(1, relay.session.ID), stmt.BindInt64(2, binding.FleetID),
				stmt.BindText(3, relay.now.UTC().Format("2006-01-02T15:04:05.000000+00:00")),
				stmt.BindInt(4, int(screen.Rows)), stmt.BindInt(5, int(screen.Cols)), stmt.BindInt(6, int(minimumRows)),
				stmt.BindInt(7, int(minimumCols)), stmt.BindText(8, sample.State), stmt.BindText(9, sample.Reason),
				bindID(10, sample.MessageID), bindID(11, relay.lastUncertain))
		})
	})
	if err == nil {
		relay.lastUncertain = nil
	}
}

func (relay *relayState) bindStatus(binding Binding) {
	if _, ok := relay.host.(*nativeRelayHost); !ok {
		return
	}
	identity, err := relay.session.Database.CanonicalJSON()
	if err != nil {
		relay.host.Diagnostic("Director status identity unavailable: " + err.Error())
		return
	}
	relay.status, err = BindStatusEndpoint(control.StatusIdentity{
		DatabaseIdentity: string(identity), SessionID: relay.session.ID, RunnerPID: int64(relay.session.Runner.PID),
		RunnerStartIdentity: relay.session.Runner.StartIdentity, NativePID: int64(relay.session.Native.PID),
		NativeStartIdentity: relay.session.Native.StartIdentity, FleetID: binding.FleetID, DirectorID: binding.DirectorID,
	})
	if err != nil {
		relay.host.Diagnostic("Director status endpoint unavailable: " + err.Error())
	}
}

func (relay *relayState) serviceStatus() {
	if relay.status != nil {
		relay.status.Service(time.Now(), func() control.DirectorDelivery { return relay.delivery })
	}
}

func (relay *relayState) closeStatus() {
	if relay.status != nil {
		if err := relay.status.Close(); err != nil {
			relay.host.Diagnostic("Director status cleanup failed: " + err.Error())
		}
		relay.status = nil
	}
}

func (relay *relayState) cleanup() {
	relay.closeStatus()
	if relay.session != nil {
		var attempt *broker.PreviewAttempt
		if relay.preview != nil {
			attempt = relay.preview.RetirementEvidence()
		}
		if err := storage.WithBudget(relay.conn, time.Now().Add(relayTurnBudget), func() error {
			return relay.session.removeWithPreview(relay.conn, relay.binding, attempt)
		}); err != nil {
			relay.host.Diagnostic("Director session cleanup failed: " + err.Error())
		}
	}
	if relay.connClose != nil {
		if err := relay.connClose(); err != nil {
			relay.host.Diagnostic("Director attachment connection cleanup failed: " + err.Error())
		}
	}
}
