//go:build darwin || linux

package director

import (
	"context"
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"time"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
	"golang.org/x/sys/unix"
)

const (
	attachmentRoot          = "/tmp"
	attachmentRequestBudget = 5 * time.Second
	attachmentReceiveBudget = 250 * time.Millisecond
	attachmentLimit         = 8192
)

func RequestAttachment(runner host.ProcessIdentity, agent string, conn *sqlite3.Conn) error {
	ctx, cancel := context.WithTimeout(context.Background(), attachmentRequestBudget)
	defer cancel()
	return requestAttachment(ctx, attachmentRoot, runner, agent, conn, wakeAttachmentRunner)
}

func ReceiveRequest(attach func(agent string, database storage.Identity) error) (bool, error) {
	ctx, cancel := context.WithTimeout(context.Background(), attachmentReceiveBudget)
	defer cancel()
	return receiveRequest(ctx, attachmentRoot, attach)
}

func requestAttachment(ctx context.Context, root string, runner host.ProcessIdentity, agent string,
	conn *sqlite3.Conn, notify func(host.ProcessIdentity) error,
) (err error) {
	ctx, cancel := context.WithTimeout(ctx, attachmentRequestBudget)
	defer cancel()
	if err := ctx.Err(); err != nil {
		return err
	}
	if !attachmentAgent(agent) {
		return fmt.Errorf("unsupported Director attachment agent %q", agent)
	}
	if notify == nil {
		return errors.New("Director attachment requires a notifier")
	}
	if err := checkAttachmentRunner(runner); err != nil {
		return err
	}
	body, err := attachmentBody(ctx, agent, conn)
	if err != nil {
		return err
	}
	if err := ctx.Err(); err != nil {
		return err
	}
	dir, err := attachmentPath(root, runner)
	if err != nil {
		return err
	}
	if err := os.Mkdir(dir, 0o700); err != nil {
		return err
	}
	directory, err := os.Lstat(dir)
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, removeAttachmentEntry(dir, directory)) }()
	if !attachmentPrivateDirectory(directory) {
		return errors.New("Director attachment directory must be private")
	}
	path := filepath.Join(dir, "pty")
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		return err
	}
	defer func() { err = errors.Join(err, listener.Close()) }()
	socket, err := os.Lstat(path)
	if err != nil {
		return err
	}
	listener.SetUnlinkOnClose(false)
	defer func() { err = errors.Join(err, removeAttachmentEntry(path, socket)) }()
	if !attachmentOwnedSocket(socket) {
		return errors.New("Director attachment requires a private socket")
	}
	stop, err := setAttachmentDeadline(ctx, listener)
	if err != nil {
		return err
	}
	defer stop()
	if err := checkAttachmentRendezvous(dir, directory, path, socket); err != nil {
		return err
	}
	if err := checkAttachmentRunner(runner); err != nil {
		return err
	}
	if err := ctx.Err(); err != nil {
		return err
	}
	if err := notify(runner); err != nil {
		return err
	}
	stream, err := listener.AcceptUnix()
	if err != nil {
		if errors.Is(err, os.ErrDeadlineExceeded) && !errors.Is(ctx.Err(), context.Canceled) {
			return errors.New("PTY did not answer the registration request")
		}
		return attachmentIOError(ctx, err)
	}
	defer func() { err = errors.Join(err, stream.Close()) }()
	return exchangeAttachment(ctx, stream, body)
}

func receiveRequest(ctx context.Context, root string, attach func(agent string, database storage.Identity) error) (_ bool, err error) {
	return receiveBoundedRequest(ctx, root, 0, attach)
}

func receiveBoundedRequest(ctx context.Context, root string, readBudget time.Duration, attach func(agent string, database storage.Identity) error) (_ bool, err error) {
	if err := ctx.Err(); err != nil {
		return false, err
	}
	process, err := host.InspectProcessState(os.Getpid())
	if err != nil {
		return false, err
	}
	if process == nil || process.Zombie {
		return false, errors.New("current Director process generation is unavailable")
	}
	dir, err := attachmentPath(root, process.Identity)
	if err != nil {
		return false, err
	}
	directory, err := os.Lstat(dir)
	if errors.Is(err, os.ErrNotExist) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	if !attachmentPrivateDirectory(directory) {
		return false, errors.New("Director attachment directory must be private")
	}
	path := filepath.Join(dir, "pty")
	socket, err := os.Lstat(path)
	if errors.Is(err, os.ErrNotExist) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	if !attachmentOwnedSocket(socket) {
		return false, errors.New("Director attachment requires a private socket")
	}
	if attach == nil {
		return false, errors.New("Director attachment requires a receiver")
	}
	var dialer net.Dialer
	stream, err := dialer.DialContext(ctx, "unix", path)
	if errors.Is(err, os.ErrNotExist) {
		return false, nil
	}
	if err != nil {
		return false, attachmentIOError(ctx, err)
	}
	defer func() { err = errors.Join(err, stream.Close()) }()
	if err := checkAttachmentRendezvous(dir, directory, path, socket); err != nil {
		return false, err
	}
	stop, err := setAttachmentDeadline(ctx, stream)
	if err != nil {
		return false, err
	}
	defer stop()
	if readBudget > 0 {
		deadline := time.Now().Add(readBudget)
		if overall, ok := ctx.Deadline(); ok && overall.Before(deadline) {
			deadline = overall
		}
		if err := stream.SetReadDeadline(deadline); err != nil {
			return false, err
		}
	}
	if err := ctx.Err(); err != nil {
		return false, err
	}
	body, err := io.ReadAll(io.LimitReader(stream, attachmentLimit+1))
	if err != nil {
		return false, attachmentIOError(ctx, err)
	}
	if len(body) > attachmentLimit {
		return false, errors.New("Director attachment request exceeds 8192 bytes")
	}
	agent, identity, err := decodeAttachment(body)
	if err != nil {
		return false, err
	}
	if err := ctx.Err(); err != nil {
		return false, err
	}
	reply := "ok"
	if err := attach(agent, identity); err != nil {
		reply = err.Error()
	}
	if _, err := io.WriteString(stream, reply); err != nil {
		return true, attachmentIOError(ctx, err)
	}
	return true, nil
}

func attachmentBody(ctx context.Context, agent string, conn *sqlite3.Conn) ([]byte, error) {
	deadline, ok := ctx.Deadline()
	if !ok {
		return nil, errors.New("Director attachment requires a deadline")
	}
	parent := conn.GetInterrupt()
	budget, cancel := context.WithDeadline(parent, deadline)
	defer cancel()
	stop := context.AfterFunc(ctx, cancel)
	defer stop()
	conn.SetInterrupt(budget)
	defer conn.SetInterrupt(parent)
	database, err := storage.ReadIdentity(conn)
	if err != nil {
		return nil, err
	}
	raw, err := database.CanonicalJSON()
	if err != nil {
		return nil, err
	}
	body, err := json.Marshal([2]any{agent, jsontext.Value(raw)})
	if err != nil {
		return nil, err
	}
	if len(body) > attachmentLimit {
		return nil, errors.New("Director attachment request exceeds 8192 bytes")
	}
	return body, nil
}

func decodeAttachment(body []byte) (string, storage.Identity, error) {
	var tuple []jsontext.Value
	if err := json.Unmarshal(body, &tuple); err != nil || len(tuple) != 2 {
		return "", storage.Identity{}, errors.New("invalid Director attachment tuple")
	}
	var agent string
	if err := json.Unmarshal(tuple[0], &agent); err != nil || !attachmentAgent(agent) {
		return "", storage.Identity{}, errors.New("invalid Director attachment agent")
	}
	var fields map[string]jsontext.Value
	if err := json.Unmarshal(tuple[1], &fields); err != nil || len(fields) != 4 {
		return "", storage.Identity{}, errors.New("invalid Director attachment database identity")
	}
	identity, err := storage.DecodeIdentity(string(tuple[1]))
	if err != nil {
		return "", storage.Identity{}, err
	}
	return agent, identity, nil
}

func exchangeAttachment(ctx context.Context, stream *net.UnixConn, body []byte) error {
	stop, err := setAttachmentDeadline(ctx, stream)
	if err != nil {
		return err
	}
	defer stop()
	if _, err := stream.Write(body); err != nil {
		return attachmentIOError(ctx, err)
	}
	if err := stream.CloseWrite(); err != nil {
		return attachmentIOError(ctx, err)
	}
	reply, err := io.ReadAll(io.LimitReader(stream, attachmentLimit))
	if err != nil {
		return attachmentIOError(ctx, err)
	}
	if err := ctx.Err(); err != nil {
		return err
	}
	if !utf8.Valid(reply) {
		return errors.New("Director attachment reply is not UTF-8")
	}
	switch string(reply) {
	case "ok":
		return nil
	case "":
		return errors.New("PTY closed during registration")
	default:
		return errors.New(string(reply))
	}
}

func wakeAttachmentRunner(runner host.ProcessIdentity) error {
	process, err := os.FindProcess(runner.PID)
	if err != nil {
		return err
	}
	defer process.Release()
	if err := checkAttachmentRunner(runner); err != nil {
		return err
	}
	return process.Signal(unix.SIGURG)
}

func checkAttachmentRunner(runner host.ProcessIdentity) error {
	process, err := host.InspectProcess(runner.PID)
	if err != nil {
		return err
	}
	if process == nil || process.Zombie || process.Identity != runner || process.EffectiveUID != os.Geteuid() {
		return errors.New("Director attachment runner generation changed or is unavailable")
	}
	return nil
}

func attachmentPath(root string, runner host.ProcessIdentity) (string, error) {
	if !filepath.IsAbs(root) || runner.PID <= 0 || runner.StartIdentity == "" ||
		strings.ContainsAny(runner.StartIdentity, "/\x00") {
		return "", errors.New("invalid Director attachment path identity")
	}
	return filepath.Join(root, fmt.Sprintf("cafleet-%d-%d-%s", os.Geteuid(), runner.PID, runner.StartIdentity)), nil
}

func attachmentPrivateDirectory(info os.FileInfo) bool {
	return info.Mode() == os.ModeDir|0o700 && attachmentOwned(info)
}

func attachmentOwnedSocket(info os.FileInfo) bool {
	return info.Mode().Type() == os.ModeSocket && attachmentOwned(info)
}

func attachmentOwned(info os.FileInfo) bool {
	stat, ok := info.Sys().(*syscall.Stat_t)
	return ok && int(stat.Uid) == os.Geteuid()
}

func checkAttachmentRendezvous(dir string, directory os.FileInfo, path string, socket os.FileInfo) error {
	currentDir, err := os.Lstat(dir)
	if err != nil {
		return err
	}
	if !os.SameFile(directory, currentDir) || !attachmentPrivateDirectory(currentDir) {
		return errors.New("Director attachment directory changed")
	}
	currentSocket, err := os.Lstat(path)
	if err != nil {
		return err
	}
	if !os.SameFile(socket, currentSocket) || !attachmentOwnedSocket(currentSocket) {
		return errors.New("Director attachment socket changed")
	}
	return nil
}

func removeAttachmentEntry(path string, created os.FileInfo) error {
	current, err := os.Lstat(path)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	if !os.SameFile(created, current) {
		return errors.New("Director attachment path changed before cleanup")
	}
	return os.Remove(path)
}

func setAttachmentDeadline(ctx context.Context, socket interface{ SetDeadline(time.Time) error }) (func() bool, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if deadline, ok := ctx.Deadline(); ok {
		if err := socket.SetDeadline(deadline); err != nil {
			return nil, err
		}
	}
	return context.AfterFunc(ctx, func() { _ = socket.SetDeadline(time.Now()) }), nil
}

func attachmentIOError(ctx context.Context, err error) error {
	if cause := ctx.Err(); cause != nil {
		return cause
	}
	return err
}

func attachmentAgent(agent string) bool {
	switch agent {
	case "claude", "codex", "opencode":
		return true
	default:
		return false
	}
}
