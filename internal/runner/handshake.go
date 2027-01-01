//go:build darwin || linux

package runner

import (
	"context"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"math"
	"net"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/broker"
	"github.com/himkt/cafleet/internal/control"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
)

const (
	startupCeiling       = 10 * time.Second
	startupIOPoll        = 2 * time.Millisecond
	startupMaxPeers      = 32
	startupMaxFrameBatch = 16
)

var (
	errHandshakeDeadline = errors.New("operation exceeded its deadline")
	errHandshakeIdentity = errors.New("control run/database/nonce/epoch identity mismatch")
)

type HandshakeHost interface {
	Now() time.Time
	WallStamp() string
	RunnerIdentity() (host.ProcessIdentity, error)
	CreatorMatches(host.ProcessIdentity) (bool, error)
	ValidateSpawn(broker.RunRecord, artifact.SpawnSpec) error
	Spawn(artifact.SpawnSpec, time.Time) (host.ProcessIdentity, error)
}

type Handshake struct {
	conn           *sqlite3.Conn
	host           HandshakeHost
	descriptor     artifact.LaunchDescriptor
	descriptorPath string
	descriptorInfo os.FileInfo
	run            broker.RunRecord
	runLock        *artifact.RunLock
	identity       artifact.ControlIdentity
	creator        host.ProcessIdentity
	runner         host.ProcessIdentity
	child          host.ProcessIdentity
	deadline       time.Time
	listener       *net.UnixListener
	socketPath     string
	socketInfo     os.FileInfo
	peers          []*handshakePeer
	preparedPeer   *handshakePeer
	waited         bool
}

type handshakePeer struct {
	conn    *net.UnixConn
	decoder control.Decoder
	frames  []control.AdmittedFrame
	pending []byte
}

func NewHandshake(conn *sqlite3.Conn, descriptorPath string, service HandshakeHost) (_ *Handshake, err error) {
	if !filepath.IsAbs(descriptorPath) {
		return nil, errors.New("absolute runner descriptor path required")
	}
	descriptorInfo, err := os.Lstat(descriptorPath)
	if err != nil {
		return nil, err
	}
	descriptor, err := artifact.LoadDescriptor(conn, descriptorPath)
	if err != nil {
		return nil, err
	}
	if err := confirmStartupDescriptor(descriptorPath, descriptorInfo); err != nil {
		return nil, err
	}
	original, err := broker.GetRun(conn, descriptor.Identity.RunID)
	if err != nil {
		return nil, err
	}
	if !artifact.ControlIdentityFromRun(original).Same(descriptor.Identity) || original.OwnerKind != "creator" {
		return nil, errors.New("launch descriptor identity mismatch")
	}
	creator := host.ProcessIdentity{PID: int(original.OwnerPID), StartIdentity: original.OwnerStartIdentity}
	matches, err := service.CreatorMatches(creator)
	if err != nil {
		return nil, err
	}
	if !matches {
		return nil, errors.New("launch creator process identity changed")
	}
	lock, err := artifact.AcquireRunLock(conn, original.Owner())
	if err != nil {
		return nil, err
	}
	if lock == nil {
		return nil, errors.New("run ownership lock is held")
	}
	h := &Handshake{
		conn: conn, host: service, descriptor: descriptor, descriptorPath: descriptorPath,
		descriptorInfo: descriptorInfo, runLock: lock, creator: creator,
	}
	defer func() {
		if err != nil {
			err = errors.Join(err, h.Close())
		}
	}()
	h.runner, err = service.RunnerIdentity()
	if err != nil {
		return nil, err
	}
	if !validStartupProcess(h.runner) {
		return nil, errors.New("runner process identity is unavailable")
	}
	h.deadline = service.Now().Add(startupCeiling)
	if err := h.transfer(original); err != nil {
		return nil, err
	}
	if err := h.runLock.Validate(conn, h.run.Owner()); err != nil {
		return nil, err
	}
	h.identity = artifact.ControlIdentityFromRun(h.run)
	paths, err := artifact.ValidateRunPaths(conn, h.run)
	if err != nil {
		return nil, err
	}
	if err := h.publishSocket(paths.ControlSocket); err != nil {
		return nil, err
	}
	return h, nil
}

func validStartupProcess(process host.ProcessIdentity) bool {
	return process.PID > 0 && process.PID <= math.MaxInt32 && strings.TrimSpace(process.StartIdentity) != ""
}

func (h *Handshake) transfer(original broker.RunRecord) error {
	if original.OwnerEpoch == math.MaxInt64 {
		return errors.New("owner epoch exhausted")
	}
	var transferred broker.RunRecord
	err := startupTransaction(h.conn, h.deadline, func() (err error) {
		if err := h.runLock.Validate(h.conn, original.Owner()); err != nil {
			return err
		}
		current, err := broker.GetRun(h.conn, original.RunID)
		if err != nil {
			return err
		}
		if !artifact.ControlIdentityFromRun(current).Same(h.descriptor.Identity) || !freshStartupRun(current) ||
			current.RunnerPID != nil || current.RunnerStartIdentity != nil {
			return errors.New("live startup requires fresh run")
		}
		if matches, err := h.host.CreatorMatches(h.creator); err != nil {
			return err
		} else if !matches {
			return errors.New("launch creator process identity changed")
		}
		stmt, _, err := h.conn.Prepare(`UPDATE member_runs
			SET owner_epoch=owner_epoch+1,owner_kind='runner',owner_pid=?1,owner_start_identity=?2,
			    runner_pid=?1,runner_start_identity=?2,last_health_at=?3
			WHERE run_id=?4 AND owner_epoch=?5 AND owner_kind='creator' AND status='starting'`)
		if err != nil {
			return err
		}
		defer func() { err = errors.Join(err, stmt.Close()) }()
		if err := errors.Join(stmt.BindInt64(1, int64(h.runner.PID)), stmt.BindText(2, h.runner.StartIdentity),
			stmt.BindText(3, h.host.WallStamp()), stmt.BindInt64(4, original.RunID), stmt.BindInt64(5, original.OwnerEpoch)); err != nil {
			return err
		}
		if err := stmt.Exec(); err != nil {
			return err
		}
		if h.conn.Changes() != 1 {
			return errors.New("creator ownership transfer lost CAS")
		}
		transferred, err = broker.GetRun(h.conn, original.RunID)
		if err != nil {
			return err
		}
		if !freshStartupRun(transferred) {
			return errors.New("live startup requires fresh run")
		}
		return checkStartupHistory(h.conn, transferred.RunID)
	})
	if err == nil {
		h.run = transferred
	}
	return err
}

func freshStartupRun(run broker.RunRecord) bool {
	return run.Status == "starting" && run.ChildPID == nil && run.ChildStartIdentity == nil &&
		run.StartedAt == nil && run.EndedAt == nil && run.RecoveryOriginStatus == nil
}

func checkStartupHistory(conn *sqlite3.Conn, runID int64) (err error) {
	stmt, _, err := conn.Prepare(`SELECT EXISTS(SELECT 1 FROM member_interactions WHERE run_id=?1)
		OR EXISTS(SELECT 1 FROM member_runtime_events WHERE run_id=?1)`)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, stmt.Close()) }()
	if err := stmt.BindInt64(1, runID); err != nil {
		return err
	}
	if !stmt.Step() {
		return errors.Join(errors.New("cannot read runtime startup history"), stmt.Err())
	}
	if stmt.ColumnBool(0) {
		return errors.New("live startup refuses durable history")
	}
	return nil
}

func startupTransaction(conn *sqlite3.Conn, deadline time.Time, work func() error) error {
	err := storage.WithBudget(conn, deadline, func() (err error) {
		tx, err := conn.BeginImmediate()
		if err != nil {
			return err
		}
		defer func() {
			if !conn.GetAutocommit() {
				err = errors.Join(err, tx.Rollback())
			}
		}()
		if err := work(); err != nil {
			return err
		}
		if err := conn.GetInterrupt().Err(); err != nil {
			return err
		}
		return tx.Commit()
	})
	if errors.Is(err, context.DeadlineExceeded) {
		return errHandshakeDeadline
	}
	return err
}

func (h *Handshake) publishSocket(path string) error {
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		return fmt.Errorf("cannot bind private runtime control socket: %w", err)
	}
	listener.SetUnlinkOnClose(false)
	h.listener, h.socketPath = listener, path
	info, err := os.Lstat(path)
	if err != nil {
		return err
	}
	if !ownedStartupEndpoint(info, os.ModeSocket) {
		return errors.New("private control socket identity required")
	}
	h.socketInfo = info
	if err := os.Chmod(path, 0o600); err != nil {
		return err
	}
	current, err := os.Lstat(path)
	if err != nil {
		return err
	}
	if !os.SameFile(info, current) || !ownedStartupEndpoint(current, os.ModeSocket) || current.Mode().Perm() != 0o600 {
		return errors.New("private control socket identity required")
	}
	return nil
}

func ownedStartupEndpoint(info os.FileInfo, mode os.FileMode) bool {
	stat, ok := info.Sys().(*syscall.Stat_t)
	return ok && int(stat.Uid) == os.Geteuid() && info.Mode().Type() == mode
}

func (h *Handshake) Close() error {
	var err error
	for _, peer := range h.peers {
		if closeErr := peer.conn.Close(); !errors.Is(closeErr, net.ErrClosed) {
			err = errors.Join(err, closeErr)
		}
	}
	h.peers = nil
	if h.listener != nil {
		if closeErr := h.listener.Close(); !errors.Is(closeErr, net.ErrClosed) {
			err = errors.Join(err, closeErr)
		}
		h.listener = nil
	}
	if h.socketInfo != nil {
		current, statErr := os.Lstat(h.socketPath)
		if statErr == nil && os.SameFile(current, h.socketInfo) {
			err = errors.Join(err, os.Remove(h.socketPath))
		} else if statErr != nil && !errors.Is(statErr, os.ErrNotExist) {
			err = errors.Join(err, statErr)
		}
		h.socketInfo = nil
	}
	if h.runLock != nil {
		err = errors.Join(err, h.runLock.Close())
		h.runLock = nil
	}
	return err
}

func (h *Handshake) WaitStart(ctx context.Context) (control.StartedReply, error) {
	if h.waited || h.listener == nil {
		return control.StartedReply{}, errors.New("startup handshake is single-use")
	}
	h.waited = true
	for {
		if err := ctx.Err(); err != nil {
			return control.StartedReply{}, err
		}
		if err := h.checkCreator(); err != nil {
			if h.preparedPeer != nil {
				body, encodeErr := startupReply(nil, err)
				if encodeErr == nil {
					h.preparedPeer.pending = append(h.preparedPeer.pending, body...)
					_ = h.preparedPeer.flush(startupPollDeadline(ctx))
				}
			}
			return control.StartedReply{}, err
		}
		if err := h.acceptPeer(ctx); err != nil {
			return control.StartedReply{}, err
		}
		for i := 0; i < len(h.peers); {
			peer := h.peers[i]
			started, terminal, disconnected, err := h.servicePeer(ctx, peer)
			if terminal {
				if err == nil {
					err = h.clearStartupDeadlines()
				}
				return started, err
			}
			if disconnected {
				_ = peer.conn.Close()
				h.peers = slices.Delete(h.peers, i, i+1)
				if peer == h.preparedPeer {
					return control.StartedReply{}, errors.New("creator control disconnected before start")
				}
				continue
			}
			i++
		}
	}
}

func (h *Handshake) clearStartupDeadlines() error {
	var err error
	for _, peer := range h.peers {
		err = errors.Join(err, peer.conn.SetDeadline(time.Time{}))
	}
	return errors.Join(err, h.listener.SetDeadline(time.Time{}))
}

func (h *Handshake) checkCreator() error {
	if !h.host.Now().Before(h.deadline) {
		return errHandshakeDeadline
	}
	matches, err := h.host.CreatorMatches(h.creator)
	if err != nil {
		return err
	}
	if !matches {
		return errors.New("creator disconnected before native start")
	}
	return nil
}

func startupPollDeadline(ctx context.Context) time.Time {
	until := time.Now().Add(startupIOPoll)
	if deadline, ok := ctx.Deadline(); ok && deadline.Before(until) {
		return deadline
	}
	return until
}

func (h *Handshake) acceptPeer(ctx context.Context) error {
	if err := h.listener.SetDeadline(startupPollDeadline(ctx)); err != nil {
		return err
	}
	conn, err := h.listener.AcceptUnix()
	if errors.Is(err, os.ErrDeadlineExceeded) {
		return nil
	}
	if err != nil {
		return err
	}
	if len(h.peers) >= startupMaxPeers {
		_ = conn.Close()
		return nil
	}
	h.peers = append(h.peers, &handshakePeer{conn: conn})
	return nil
}

func (peer *handshakePeer) flush(deadline time.Time) error {
	if len(peer.pending) == 0 {
		return nil
	}
	if err := peer.conn.SetWriteDeadline(deadline); err != nil {
		return err
	}
	count, err := peer.conn.Write(peer.pending)
	peer.pending = peer.pending[count:]
	return err
}

func (h *Handshake) servicePeer(ctx context.Context, peer *handshakePeer) (control.StartedReply, bool, bool, error) {
	if err := peer.flush(startupPollDeadline(ctx)); err != nil && !errors.Is(err, os.ErrDeadlineExceeded) {
		return control.StartedReply{}, false, true, err
	}
	if len(peer.pending) != 0 {
		return control.StartedReply{}, false, false, nil
	}
	if len(peer.frames) == 0 {
		if err := peer.conn.SetReadDeadline(startupPollDeadline(ctx)); err != nil {
			return control.StartedReply{}, false, true, err
		}
		var buffer [4096]byte
		n, err := peer.conn.Read(buffer[:])
		if err != nil && !errors.Is(err, os.ErrDeadlineExceeded) {
			return control.StartedReply{}, false, true, err
		}
		frames, err := peer.decoder.Feed(buffer[:n], h.host.Now())
		if err != nil || len(frames) > startupMaxFrameBatch {
			return control.StartedReply{}, false, true, err
		}
		peer.frames = frames
		if len(peer.frames) == 0 {
			return control.StartedReply{}, false, false, nil
		}
	}
	frame := peer.frames[0]
	peer.frames = slices.Delete(peer.frames, 0, 1)
	result, started, terminal, cause := h.dispatchStartup(peer, frame)
	encoded, err := startupReply(result, cause)
	if err != nil {
		return started, terminal, true, errors.Join(cause, err)
	}
	peer.pending = encoded
	if !terminal {
		return started, false, false, nil
	}
	return started, true, false, errors.Join(cause, h.flushStartupResult(ctx, peer, cause == nil))
}

func (h *Handshake) flushStartupResult(ctx context.Context, peer *handshakePeer, started bool) error {
	budget := 100 * time.Millisecond
	if started {
		budget = h.deadline.Sub(h.host.Now())
	}
	until := time.Now().Add(budget)
	if deadline, ok := ctx.Deadline(); ok && deadline.Before(until) {
		until = deadline
	}
	if err := peer.flush(until); err != nil {
		return err
	}
	if len(peer.pending) != 0 {
		return io.ErrShortWrite
	}
	return nil
}

type startupProcess struct {
	PID           int    `json:"pid"`
	StartIdentity string `json:"start_identity"`
}

type startupResult struct {
	Identity artifact.ControlIdentity `json:"identity"`
	Runner   startupProcess           `json:"runner"`
	Child    *startupProcess          `json:"child,omitzero"`
}

func startupReply(result *startupResult, cause error) ([]byte, error) {
	var message *string
	if cause != nil {
		text := cause.Error()
		message = &text
	}
	body, err := json.Marshal(struct {
		Version int            `json:"protocol_version"`
		Result  *startupResult `json:"result,omitzero"`
		Error   *string        `json:"error,omitzero"`
	}{Version: 3, Result: result, Error: message})
	if err != nil {
		return nil, err
	}
	return control.EncodeFrame(body)
}

func (h *Handshake) dispatchStartup(peer *handshakePeer, frame control.AdmittedFrame) (
	*startupResult, control.StartedReply, bool, error) {
	request, err := control.DecodeLifecycleRequest(frame.Body)
	if err != nil {
		return nil, control.StartedReply{}, false, err
	}
	switch request.Kind {
	case "prepare":
		result, terminal, err := h.prepare(peer, frame.AdmittedAt, request)
		return result, control.StartedReply{}, terminal, err
	case "start":
		if !request.Identity.Same(h.identity) {
			return nil, control.StartedReply{}, false, errHandshakeIdentity
		}
		if h.preparedPeer != peer {
			return nil, control.StartedReply{}, false, errors.New("start requires prepared creator connection")
		}
		started, err := h.start(*request.PaneID)
		if err != nil {
			return nil, control.StartedReply{}, true, err
		}
		child := startupProcess(started.Child)
		return &startupResult{Identity: h.identity, Runner: startupProcess(h.runner), Child: &child}, started, true, nil
	default:
		return nil, control.StartedReply{}, false, errors.New("control request requires a started runner")
	}
}

func (h *Handshake) prepare(peer *handshakePeer, admitted time.Time, request control.LifecycleRequest) (*startupResult, bool, error) {
	if h.preparedPeer != nil {
		return nil, false, errors.New("preparation is single-use")
	}
	if !request.Identity.Same(h.descriptor.Identity) {
		return nil, false, errHandshakeIdentity
	}
	remaining := *request.RemainingMS
	if remaining == 0 || remaining > 10_000 {
		return nil, false, errors.New("invalid handshake budget")
	}
	if until := admitted.Add(time.Duration(remaining) * time.Millisecond); until.Before(h.deadline) {
		h.deadline = until
	}
	if err := h.checkCreator(); err != nil {
		return nil, true, err
	}
	if err := h.host.ValidateSpawn(h.run, h.descriptor.Spawn); err != nil {
		return nil, false, err
	}
	if err := h.runLock.Validate(h.conn, h.run.Owner()); err != nil {
		return nil, true, err
	}
	if err := h.consumeDescriptor(); err != nil {
		return nil, true, err
	}
	h.preparedPeer = peer
	return &startupResult{Identity: h.identity, Runner: startupProcess(h.runner)}, false, nil
}

func (h *Handshake) consumeDescriptor() error {
	if err := confirmStartupDescriptor(h.descriptorPath, h.descriptorInfo); err != nil {
		return err
	}
	return os.Remove(h.descriptorPath)
}

func confirmStartupDescriptor(path string, expected os.FileInfo) error {
	info, err := os.Lstat(path)
	if err != nil {
		return err
	}
	if !ownedStartupEndpoint(info, 0) || info.Mode().Perm() != 0o600 ||
		!os.SameFile(info, expected) || info.Size() != expected.Size() ||
		!info.ModTime().Equal(expected.ModTime()) {
		return errors.New("descriptor identity changed before unlink")
	}
	return nil
}

func (h *Handshake) start(pane string) (control.StartedReply, error) {
	if err := h.checkCreator(); err != nil {
		return control.StartedReply{}, err
	}
	err := storage.WithBudget(h.conn, h.deadline, func() error { return h.validateStart(pane) })
	if err != nil {
		if errors.Is(err, context.DeadlineExceeded) {
			err = errHandshakeDeadline
		}
		return control.StartedReply{}, err
	}
	if err := h.checkCreator(); err != nil {
		return control.StartedReply{}, err
	}
	child, err := h.host.Spawn(h.descriptor.Spawn, h.deadline)
	h.child = child
	if err != nil {
		return control.StartedReply{}, err
	}
	if !validStartupProcess(child) {
		return control.StartedReply{}, errors.New("native child process identity is unavailable")
	}
	if err := h.publishChild(pane, child); err != nil {
		return control.StartedReply{}, err
	}
	return control.StartedReply{Identity: h.identity, Runner: h.runner, Child: child}, nil
}

func (h *Handshake) validateStart(pane string) error {
	if err := h.runLock.Validate(h.conn, h.run.Owner()); err != nil {
		return err
	}
	current, err := broker.GetRun(h.conn, h.run.RunID)
	if err != nil {
		return err
	}
	if !artifact.ControlIdentityFromRun(current).Same(h.identity) {
		return errHandshakeIdentity
	}
	if current.RunnerPID == nil || *current.RunnerPID != int64(h.runner.PID) ||
		current.RunnerStartIdentity == nil || *current.RunnerStartIdentity != h.runner.StartIdentity {
		return errors.New("registered runner process identity changed")
	}
	if current.Status != "prepared" || current.ChildPID != nil || current.ChildStartIdentity != nil || current.StartedAt != nil {
		return errors.New("start requires published prepared state")
	}
	member, err := broker.GetMember(h.conn, current.MemberID, current.FleetID)
	if err != nil {
		return err
	}
	if member == nil {
		return errors.New("prepared member became inactive")
	}
	if pane == "" || member.Placement.MuxPaneID == nil || *member.Placement.MuxPaneID != pane {
		return errors.New("start placement changed")
	}
	return nil
}

func (h *Handshake) publishChild(pane string, child host.ProcessIdentity) error {
	var running broker.RunRecord
	err := startupTransaction(h.conn, h.deadline, func() (err error) {
		if err := h.validateStart(pane); err != nil {
			return err
		}
		stmt, _, err := h.conn.Prepare(`UPDATE member_runs
			SET status='running',child_pid=?1,child_start_identity=?2,started_at=?3,last_health_at=?3
			WHERE run_id=?4 AND owner_epoch=?5 AND status='prepared' AND child_pid IS NULL AND child_start_identity IS NULL`)
		if err != nil {
			return err
		}
		defer func() { err = errors.Join(err, stmt.Close()) }()
		if err := errors.Join(stmt.BindInt64(1, int64(child.PID)), stmt.BindText(2, child.StartIdentity),
			stmt.BindText(3, h.host.WallStamp()), stmt.BindInt64(4, h.run.RunID), stmt.BindInt64(5, h.run.OwnerEpoch)); err != nil {
			return err
		}
		if err := stmt.Exec(); err != nil {
			return err
		}
		if h.conn.Changes() != 1 {
			return errors.New("native spawn storage lost ownership")
		}
		running, err = broker.GetRun(h.conn, h.run.RunID)
		return err
	})
	if err == nil {
		h.run = running
	}
	return err
}
