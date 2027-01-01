//go:build darwin || linux

package runner

import (
	"context"
	json "encoding/json/v2"
	"errors"
	"io"
	"math"
	"net"
	"os"
	"slices"
	"syscall"
	"time"

	"github.com/himkt/cafleet/internal/artifact"
	"github.com/himkt/cafleet/internal/clock"
	"github.com/himkt/cafleet/internal/control"
	"golang.org/x/sys/unix"
)

const runningReplyLimit = 65_536 + 4
const runningPollInterval = 2 * time.Millisecond

type RunningControlHost interface {
	Now() time.Time
	Sample() (clock.Sample, error)
	ShutdownUnit() time.Duration
	Health() (control.HealthSnapshot, error)
	HandleInput(request control.InputRequest, deadline time.Time) (control.InputReply, error)
	Shutdown(deadline time.Time) (control.ShutdownReply, error)
}

func (h *Handshake) ServeRunning(ctx context.Context, host RunningControlHost) error {
	pump, err := h.takeRunningControl()
	if err != nil {
		return err
	}
	return runControlHarness(ctx, pump, host)
}

type runningPeer struct {
	*handshakePeer
	id           uint64
	waitingInput bool
}

type runningControlPump struct {
	listener        *net.UnixListener
	identity        artifact.ControlIdentity
	peers           []*runningPeer
	lastPeerID      uint64
	shutdownPeer    *runningPeer
	shutdownReplied bool
}

type runningRequestHandler interface {
	Now() time.Time
	Sample() (clock.Sample, error)
	Health() (control.HealthSnapshot, error)
	ReceiveInput(peerID uint64, request control.InputRequest, deadline time.Time) (*control.InputReply, error)
	RequestShutdown(peerID uint64, admitted time.Time) error
}

func (h *Handshake) takeRunningControl() (*runningControlPump, error) {
	if !h.waited || h.run.Status != "running" || h.listener == nil || h.runLock == nil || h.preparedPeer == nil {
		return nil, errors.New("running control requires a completed startup handoff")
	}
	pump := newRunningControlPump(h.listener, h.peers, h.identity)
	h.peers, h.preparedPeer = nil, nil
	return pump, nil
}

func serveRunningControl(ctx context.Context, listener *net.UnixListener, inherited []*handshakePeer,
	identity artifact.ControlIdentity, host RunningControlHost) error {
	return runControlHarness(ctx, newRunningControlPump(listener, inherited, identity), host)
}

func newRunningControlPump(listener *net.UnixListener, inherited []*handshakePeer,
	identity artifact.ControlIdentity) *runningControlPump {
	p := &runningControlPump{listener: listener, identity: identity}
	for _, peer := range inherited {
		p.addPeer(peer)
	}
	return p
}

func (p *runningControlPump) addPeer(peer *handshakePeer) {
	if len(p.peers) == startupMaxPeers {
		_ = peer.conn.Close()
		return
	}
	p.lastPeerID++
	p.peers = append(p.peers, &runningPeer{handshakePeer: peer, id: p.lastPeerID})
}

func (p *runningControlPump) Close() error {
	var err error
	for _, peer := range p.peers {
		err = errors.Join(err, peer.conn.Close())
	}
	p.peers, p.shutdownPeer = nil, nil
	return err
}

func (p *runningControlPump) dropPeer(index int) {
	_ = p.peers[index].conn.Close()
	p.peers = slices.Delete(p.peers, index, index+1)
}

func (p *runningControlPump) Poll(ctx context.Context, host runningRequestHandler) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	if p.shutdownPeer != nil {
		return nil
	}
	conn, err := acceptRunningPeer(p.listener)
	if err != nil && !runningSocketRetry(err) && !errors.Is(err, syscall.ECONNABORTED) {
		return err
	}
	if conn != nil {
		p.addPeer(&handshakePeer{conn: conn})
	}
	for index := 0; index < len(p.peers); {
		peer := p.peers[index]
		if !p.servicePeer(ctx, peer, host) {
			p.dropPeer(index)
			continue
		}
		if p.shutdownPeer != nil {
			break
		}
		index++
	}
	return ctx.Err()
}

func acceptRunningPeer(listener *net.UnixListener) (*net.UnixConn, error) {
	raw, err := listener.SyscallConn()
	if err != nil {
		return nil, err
	}
	var fd int
	var acceptErr error
	err = raw.Control(func(listenerFD uintptr) {
		if !syscall.ForkLock.TryRLock() {
			acceptErr = syscall.EAGAIN
			return
		}
		defer syscall.ForkLock.RUnlock()
		fd, _, acceptErr = unix.Accept(int(listenerFD))
		if acceptErr == nil {
			unix.CloseOnExec(fd)
		}
	})
	if err = errors.Join(err, acceptErr); err != nil {
		return nil, err
	}
	accepted := os.NewFile(uintptr(fd), "runner control peer")
	defer accepted.Close()
	if err := unix.SetNonblock(fd, true); err != nil {
		return nil, err
	}
	conn, err := net.FileConn(accepted)
	if err != nil {
		return nil, err
	}
	peer, ok := conn.(*net.UnixConn)
	if !ok {
		_ = conn.Close()
		return nil, errors.New("runner control accepted a non-Unix connection")
	}
	return peer, nil
}

type runningControlHarness struct {
	RunningControlHost
	deadline time.Time
}

func (h *runningControlHarness) ReceiveInput(_ uint64, request control.InputRequest, deadline time.Time) (*control.InputReply, error) {
	reply, err := h.HandleInput(request, deadline)
	return &reply, err
}

func (h *runningControlHarness) RequestShutdown(_ uint64, _ time.Time) error {
	unit := h.ShutdownUnit()
	if unit <= 0 || unit > math.MaxInt64/4 {
		return errors.New("invalid runner shutdown unit")
	}
	h.deadline = h.Now().Add(4 * unit)
	return nil
}

func runControlHarness(ctx context.Context, pump *runningControlPump, host RunningControlHost) (err error) {
	defer func() { err = errors.Join(err, pump.Close()) }()
	handler := &runningControlHarness{RunningControlHost: host}
	for {
		if err := pump.Poll(ctx, handler); err != nil {
			return err
		}
		if pump.shutdownPeer != nil {
			reply, cause := host.Shutdown(handler.deadline)
			return errors.Join(cause, pump.ReplyShutdown(ctx, reply, cause, handler.deadline))
		}
		if err := waitRunningPoll(ctx, runningPollInterval); err != nil {
			return err
		}
	}
}

func waitRunningPoll(ctx context.Context, interval time.Duration) error {
	timer := time.NewTimer(interval)
	defer timer.Stop()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-timer.C:
		return nil
	}
}

func (p *runningControlPump) servicePeer(ctx context.Context, peer *runningPeer, host runningRequestHandler) bool {
	if len(peer.pending) > runningReplyLimit || !flushRunningPeer(peer.handshakePeer) {
		return false
	}
	if !receiveRunningBatch(peer.handshakePeer, host) || len(peer.frames) > startupMaxFrameBatch {
		return false
	}
	for !peer.waitingInput && len(peer.frames) > 0 && ctx.Err() == nil {
		frame := peer.frames[0]
		peer.frames = slices.Delete(peer.frames, 0, 1)
		reply, err := p.dispatchFrame(peer, frame, host)
		if err != nil || !queueRunningReply(peer.handshakePeer, reply) {
			return false
		}
		if p.shutdownPeer != nil {
			break
		}
	}
	return true
}

func receiveRunningBatch(peer *handshakePeer, host runningRequestHandler) bool {
	if len(peer.frames) != 0 {
		return true
	}
	var buf [4096]byte
	count, err := runningSocketIO(peer.conn, func(fd int) (int, error) {
		n, _, err := unix.Recvfrom(fd, buf[:], unix.MSG_DONTWAIT)
		return n, err
	})
	if runningSocketRetry(err) {
		return true
	}
	if err != nil || count == 0 {
		return false
	}
	peer.frames, err = peer.decoder.Feed(buf[:count], host.Now())
	return err == nil
}

func queueRunningReply(peer *handshakePeer, reply []byte) bool {
	if len(reply) == 0 {
		return true
	}
	if len(reply) > runningReplyLimit-len(peer.pending) {
		return false
	}
	peer.pending = append(peer.pending, reply...)
	return flushRunningPeer(peer)
}

func flushRunningPeer(peer *handshakePeer) bool {
	if len(peer.pending) == 0 {
		return true
	}
	count, err := runningSocketIO(peer.conn, func(fd int) (int, error) {
		return unix.SendmsgN(fd, peer.pending, nil, nil, unix.MSG_DONTWAIT|unix.MSG_NOSIGNAL)
	})
	if count > 0 {
		peer.pending = peer.pending[count:]
	}
	return runningSocketRetry(err) || err == nil && count > 0
}

func runningSocketIO(conn *net.UnixConn, use func(int) (int, error)) (int, error) {
	raw, err := conn.SyscallConn()
	if err != nil {
		return 0, err
	}
	var count int
	var operationErr error
	// Startup deadlines belong to the old loop. A single nonblocking syscall
	// lets the running loop service other peers even while this socket is full.
	if err := raw.Control(func(fd uintptr) { count, operationErr = use(int(fd)) }); err != nil {
		return 0, err
	}
	return count, operationErr
}

func runningSocketRetry(err error) bool {
	return errors.Is(err, syscall.EAGAIN) || errors.Is(err, syscall.EINTR)
}

func (p *runningControlPump) dispatchFrame(peer *runningPeer, frame control.AdmittedFrame,
	host runningRequestHandler) ([]byte, error) {
	fields, err := control.DecodeBody(frame.Body)
	if err != nil {
		return control.EncodeInputReply(control.InputReply{}, err)
	}
	var kind string
	_ = json.Unmarshal(fields["kind"], &kind)
	switch kind {
	case "submit_prompt", "submit_exec", "permission_inspect", "permission_respond", "receipt":
		request, deadline, err := admitRunningInput(frame, p.identity, host)
		if err != nil {
			return control.EncodeInputReply(control.InputReply{}, err)
		}
		reply, err := host.ReceiveInput(peer.id, request, deadline)
		if err != nil {
			return control.EncodeInputReply(control.InputReply{}, err)
		}
		if reply == nil {
			peer.waitingInput = true
			return nil, nil
		}
		return control.EncodeInputReply(*reply, nil)
	}
	request, err := control.DecodeLifecycleRequest(frame.Body)
	if err == nil && !request.Identity.Same(p.identity) {
		err = errHandshakeIdentity
	}
	if err != nil {
		return control.EncodeInputReply(control.InputReply{}, err)
	}
	switch request.Kind {
	case "shutdown":
		if err := host.RequestShutdown(peer.id, frame.AdmittedAt); err != nil {
			return control.EncodeInputReply(control.InputReply{}, err)
		}
		p.shutdownPeer = peer
		return nil, nil
	case "health":
		reply, err := host.Health()
		return encodeRunningHealth(reply, err)
	case "prepare":
		return control.EncodeInputReply(control.InputReply{}, errors.New("preparation is single-use"))
	case "start":
		return control.EncodeInputReply(control.InputReply{}, errors.New("start requires prepared creator connection"))
	default:
		return control.EncodeInputReply(control.InputReply{}, errors.New("control request requires startup handshake"))
	}
}

func admitRunningInput(frame control.AdmittedFrame, identity artifact.ControlIdentity,
	host runningRequestHandler) (control.InputRequest, time.Time, error) {
	request, err := control.DecodeInputRequest(frame.Body)
	if err != nil {
		return control.InputRequest{}, time.Time{}, err
	}
	if !request.Identity.Same(identity) {
		return control.InputRequest{}, time.Time{}, errHandshakeIdentity
	}
	sample, err := host.Sample()
	if err != nil {
		return control.InputRequest{}, time.Time{}, err
	}
	deadline, err := clock.Receive(request.ExpiresAtMonoNS, frame.AdmittedAt, sample)
	if err != nil {
		if err.Error() == "input deadline elapsed" {
			return control.InputRequest{}, time.Time{}, errHandshakeDeadline
		}
		return control.InputRequest{}, time.Time{}, err
	}
	if !host.Now().Before(deadline) {
		return control.InputRequest{}, time.Time{}, errHandshakeDeadline
	}
	return request, deadline, nil
}

func (p *runningControlPump) ReplyInput(peerID uint64, reply *control.InputReply, cause error) error {
	for index, peer := range p.peers {
		if peer.id != peerID {
			continue
		}
		if !peer.waitingInput {
			return errors.New("runner control peer has no pending input reply")
		}
		var result control.InputReply
		if cause == nil {
			if reply == nil {
				return errors.New("runner control completed input without a reply")
			}
			result = *reply
		}
		encoded, err := control.EncodeInputReply(result, cause)
		if err != nil {
			return err
		}
		peer.waitingInput = false
		if !queueRunningReply(peer.handshakePeer, encoded) {
			p.dropPeer(index)
		}
		return nil
	}
	return nil
}

func encodeRunningHealth(snapshot control.HealthSnapshot, cause error) ([]byte, error) {
	return encodeRunningResult(struct {
		Identity        artifact.ControlIdentity   `json:"identity"`
		Runner          startupProcess             `json:"runner"`
		Child           *startupProcess            `json:"child"`
		OutputSeq       uint64                     `json:"output_seq"`
		Observation     *control.ObservationHealth `json:"observation"`
		MessageDelivery *control.MessageDelivery   `json:"message_delivery"`
	}{
		Identity: snapshot.Identity, Runner: startupProcess(snapshot.Runner), Child: (*startupProcess)(snapshot.Child),
		OutputSeq: snapshot.OutputSeq, Observation: snapshot.Observation, MessageDelivery: snapshot.MessageDelivery,
	}, cause)
}

func (p *runningControlPump) ReplyShutdown(ctx context.Context, reply control.ShutdownReply, cause error, deadline time.Time) error {
	if p.shutdownPeer == nil {
		return nil
	}
	if p.shutdownReplied {
		return errors.New("runner control shutdown reply is single-use")
	}
	p.shutdownReplied = true
	peer := p.shutdownPeer.handshakePeer
	encoded, err := encodeRunningShutdown(reply, cause)
	if err != nil {
		return err
	}
	if until, ok := ctx.Deadline(); ok && until.Before(deadline) {
		deadline = until
	}
	if len(encoded) > runningReplyLimit-len(peer.pending) {
		return io.ErrShortBuffer
	}
	peer.pending = append(peer.pending, encoded...)
	for len(peer.pending) != 0 {
		remaining := time.Until(deadline)
		if remaining <= 0 || ctx.Err() != nil || !flushRunningPeer(peer) {
			break
		}
		if len(peer.pending) != 0 {
			if err := waitRunningPoll(ctx, min(remaining, runningPollInterval)); err != nil {
				break
			}
		}
	}
	return nil
}

func encodeRunningShutdown(reply control.ShutdownReply, cause error) ([]byte, error) {
	var nativeExit *map[string]int32
	if reply.NativeExit != nil {
		nativeExit = &map[string]int32{reply.NativeExit.Kind: reply.NativeExit.Value}
	}
	return encodeRunningResult(struct {
		NativeExit   *map[string]int32 `json:"native_exit"`
		CleanupState string            `json:"cleanup_state"`
		Diagnostics  []string          `json:"diagnostics"`
	}{NativeExit: nativeExit, CleanupState: reply.CleanupState, Diagnostics: reply.Diagnostics}, cause)
}

func encodeRunningResult[T any](result T, cause error) ([]byte, error) {
	if cause != nil {
		return control.EncodeInputReply(control.InputReply{}, cause)
	}
	body, err := json.Marshal(struct {
		Version int `json:"protocol_version"`
		Result  T   `json:"result"`
	}{Version: 3, Result: result})
	if err != nil {
		return nil, err
	}
	return control.EncodeFrame(body)
}
