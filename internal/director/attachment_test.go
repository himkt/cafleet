//go:build darwin || linux

package director

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/ncruces/go-sqlite3"
	"golang.org/x/sys/unix"
)

const attachmentRejected = "fixture rejected Director attachment"
const attachmentReplyPrefixBytes = 8192

func TestAttachmentRoundTripWakesOnlyAPrivateChild(t *testing.T) {
	for _, outcome := range []string{"accepted", "rejected"} {
		t.Run(outcome, func(t *testing.T) {
			root := attachmentTempRoot(t)
			conn, database := attachmentDatabase(t)
			ctx, cancel := context.WithTimeout(t.Context(), 8*time.Second)
			defer cancel()
			binary, err := os.Executable()
			if err != nil {
				t.Fatal(err)
			}
			cmd := exec.CommandContext(ctx, binary, "-test.run=^TestAttachmentSignalPeer$")
			cmd.Env = append(cmd.Environ(), "CAFLEET_TEST_ATTACH_ROOT="+root,
				"CAFLEET_TEST_ATTACH_DATABASE="+database, "CAFLEET_TEST_ATTACH_OUTCOME="+outcome)
			var output bytes.Buffer
			cmd.Stdout, cmd.Stderr = &output, &output
			if err := cmd.Start(); err != nil {
				t.Fatal(err)
			}
			done := make(chan error, 1)
			go func() { done <- cmd.Wait() }()
			defer func() {
				if done != nil {
					cancel()
					<-done
				}
			}()
			ready := filepath.Join(root, "ready")
			ticker := time.NewTicker(10 * time.Millisecond)
			defer ticker.Stop()
			for {
				if _, err := os.Stat(ready); err == nil {
					break
				} else if !errors.Is(err, os.ErrNotExist) {
					t.Fatal(err)
				}
				select {
				case err := <-done:
					done = nil
					t.Fatalf("attachment peer exited before readiness: %v\n%s", err, &output)
				case <-ctx.Done():
					t.Fatal("attachment peer did not become ready")
				case <-ticker.C:
				}
			}
			runner := attachmentProcess(t, cmd.Process.Pid)
			request, stopRequest := context.WithTimeout(ctx, 4*time.Second)
			defer stopRequest()
			err = requestAttachment(request, root, runner, "codex", conn, func(target host.ProcessIdentity) error {
				if target != runner || target.PID != cmd.Process.Pid {
					t.Fatalf("unexpected signal target: %+v", target)
				}
				attachmentCheckPrivateDirectory(t, attachmentDirectory(root, runner))
				return cmd.Process.Signal(unix.SIGURG)
			})
			if outcome == "accepted" && err != nil || outcome == "rejected" && (err == nil || err.Error() != attachmentRejected) {
				t.Fatalf("attachment sender got %v for %s", err, outcome)
			}
			attachmentCheckRemoved(t, attachmentDirectory(root, runner))
			err = <-done
			done = nil
			if err != nil {
				t.Fatalf("attachment peer: %v\n%s", err, &output)
			}
		})
	}
}

func TestAttachmentSignalPeer(t *testing.T) {
	root := os.Getenv("CAFLEET_TEST_ATTACH_ROOT")
	if root == "" {
		t.Skip("re-executed by TestAttachmentRoundTripWakesOnlyAPrivateChild")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 6*time.Second)
	defer cancel()
	conn, err := storage.ReadOnly(os.Getenv("CAFLEET_TEST_ATTACH_DATABASE"), time.Now().Add(3*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := conn.Close(); err != nil {
			t.Error(err)
		}
	})
	want, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	wakeup := make(chan os.Signal, 1)
	signal.Notify(wakeup, unix.SIGURG)
	defer signal.Stop(wakeup)
	if err := os.WriteFile(filepath.Join(root, "ready"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	for {
		select {
		case <-ctx.Done():
			t.Fatal("peer did not receive an attachment request")
		case <-wakeup:
			called := false
			handled, err := receiveBoundedRequest(ctx, root, 0, func(agent string, database storage.Identity) error {
				called = true
				if agent != "codex" || !database.Same(want) {
					t.Errorf("request agent %q and database %+v differ from the fixture", agent, database)
					return errors.New("wrong attachment tuple")
				}
				if os.Getenv("CAFLEET_TEST_ATTACH_OUTCOME") == "rejected" {
					return errors.New(attachmentRejected)
				}
				return nil
			})
			if err != nil || handled != called {
				t.Fatalf("receiver = %t, %v; attach called %t", handled, err, called)
			}
			if handled {
				return
			}
		}
	}
}

func TestAttachmentSendsIdentityTupleAndReadsBoundedReply(t *testing.T) {
	conn, _ := attachmentDatabase(t)
	want, err := storage.ReadIdentity(conn)
	if err != nil {
		t.Fatal(err)
	}
	runner := attachmentProcess(t, os.Getpid())
	rejection := strings.Repeat("01234567", attachmentReplyPrefixBytes/8)
	for _, tc := range []struct{ name, reply, wantError string }{
		{"empty reply", "", "PTY closed during registration"},
		{"large rejection", rejection + "!", rejection},
	} {
		t.Run(tc.name, func(t *testing.T) {
			root := attachmentTempRoot(t)
			dir := attachmentDirectory(root, runner)
			ctx, cancel := context.WithTimeout(t.Context(), 3*time.Second)
			defer cancel()
			type peerOutcome struct {
				wire []byte
				err  error
			}
			done := make(chan peerOutcome, 1)
			err := requestAttachment(ctx, root, runner, "codex", conn, func(host.ProcessIdentity) error {
				go func() {
					wire, err := attachmentReplyToSender(ctx, filepath.Join(dir, "pty"), tc.reply)
					done <- peerOutcome{wire, err}
				}()
				return nil
			})
			if err == nil {
				t.Fatal("sender accepted the rejection reply")
			}
			if got := err.Error(); got != tc.wantError {
				t.Fatalf("sender rejection (%d bytes) differs from the expected %d bytes", len(got), len(tc.wantError))
			}
			select {
			case got := <-done:
				if got.err != nil {
					t.Fatal(got.err)
				}
				var tuple []json.RawMessage
				if err := json.Unmarshal(got.wire, &tuple); err != nil || len(tuple) != 2 || string(tuple[0]) != `"codex"` {
					t.Fatalf("wire request = %q, %v; want the agent and identity tuple", got.wire, err)
				}
				identity, err := storage.DecodeIdentity(string(tuple[1]))
				if err != nil || !identity.Same(want) {
					t.Fatalf("wire database identity = %s, %v; want the selected database", tuple[1], err)
				}
			case <-ctx.Done():
				t.Fatal("sender did not publish and half-close its wire request")
			}
			attachmentCheckRemoved(t, dir)
		})
	}
}

func TestAttachmentSenderCleansUpWithoutAnAnswer(t *testing.T) {
	conn, _ := attachmentDatabase(t)
	runner := attachmentProcess(t, os.Getpid())
	for _, tc := range []struct{ name, notifyError, want string }{
		{"notification fails", "fixture refused wake", "fixture refused wake"},
		{"accept times out", "", "PTY did not answer the registration request"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			root := attachmentTempRoot(t)
			dir := attachmentDirectory(root, runner)
			ctx, cancel := context.WithTimeout(t.Context(), 150*time.Millisecond)
			defer cancel()
			notified := false
			err := requestAttachment(ctx, root, runner, "codex", conn, func(host.ProcessIdentity) error {
				notified = true
				attachmentCheckPrivateDirectory(t, dir)
				if tc.notifyError != "" {
					return errors.New(tc.notifyError)
				}
				return nil
			})
			if !notified || err == nil || !strings.Contains(err.Error(), tc.want) {
				t.Fatalf("sender error = %v, notified=%t; want %q after notification", err, notified, tc.want)
			}
			attachmentCheckRemoved(t, dir)
		})
	}
}

func TestAttachmentSenderPreservesExistingRendezvous(t *testing.T) {
	root := attachmentTempRoot(t)
	runner := attachmentProcess(t, os.Getpid())
	dir := attachmentDirectory(root, runner)
	if err := os.Mkdir(dir, 0o700); err != nil {
		t.Fatal(err)
	}
	socket := attachmentListen(t, dir)
	conn, _ := attachmentDatabase(t)
	ctx, cancel := context.WithTimeout(t.Context(), time.Second)
	defer cancel()
	if err := requestAttachment(ctx, root, runner, "codex", conn, func(host.ProcessIdentity) error {
		t.Fatal("second requester notified a runner with an existing rendezvous")
		return nil
	}); err == nil {
		t.Fatal("second requester reused an existing rendezvous")
	}
	attachmentCheckPrivateDirectory(t, dir)
	if info, err := os.Lstat(socket.Addr().String()); err != nil || info.Mode()&os.ModeSocket == 0 {
		t.Fatalf("existing socket changed: %v, %v", info, err)
	}
}

func TestAttachmentReceiverRequiresPrivateRendezvous(t *testing.T) {
	runner := attachmentProcess(t, os.Getpid())
	for _, tc := range []struct {
		name     string
		wantFail bool
	}{
		{"no directory", false},
		{"no socket", false},
		{"group-readable directory", true},
		{"symlink to private directory", true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			root := attachmentTempRoot(t)
			dir := attachmentDirectory(root, runner)
			var listener *net.UnixListener
			if tc.name != "no directory" {
				target := dir
				if tc.name == "symlink to private directory" {
					target = filepath.Join(root, "private")
					if err := os.Symlink(target, dir); err != nil {
						t.Fatal(err)
					}
				}
				if err := os.Mkdir(target, 0o700); err != nil {
					t.Fatal(err)
				}
				if tc.name == "group-readable directory" {
					if err := os.Chmod(target, 0o750); err != nil {
						t.Fatal(err)
					}
				}
				if tc.wantFail {
					listener = attachmentListen(t, target)
				}
			}
			ctx, cancel := context.WithTimeout(t.Context(), time.Second)
			defer cancel()
			handled, err := receiveBoundedRequest(ctx, root, 0, unexpectedAttachment(t))
			if handled || (err != nil) != tc.wantFail {
				t.Fatalf("receiver = %t, %v; want no request and metadata error=%t", handled, err, tc.wantFail)
			}
			if listener != nil {
				if err := listener.SetDeadline(time.Now().Add(20 * time.Millisecond)); err != nil {
					t.Fatal(err)
				}
				if conn, err := listener.AcceptUnix(); err == nil {
					conn.Close()
					t.Fatal("receiver connected before validating directory metadata")
				} else if !errors.Is(err, os.ErrDeadlineExceeded) {
					t.Fatal(err)
				}
			}
		})
	}
}

func TestAttachmentReceiverRejectsIncompleteRequestsBeforeCallback(t *testing.T) {
	for _, tc := range []struct {
		name, wire string
		finishEOF  bool
		deadline   bool
	}{
		{name: "truncated JSON", wire: `["codex",`, finishEOF: true},
		{name: "oversize tuple", wire: `["codex",{"canonical_path":"/` + strings.Repeat("x", 8192) + `","instance_id":"12345678901234567890123456789012","device":1,"inode":2}]`},
		{name: "peer stalls without EOF", wire: `["codex",`, deadline: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			root := attachmentTempRoot(t)
			dir := attachmentDirectory(root, attachmentProcess(t, os.Getpid()))
			if err := os.Mkdir(dir, 0o700); err != nil {
				t.Fatal(err)
			}
			listener := attachmentListen(t, dir)
			if err := listener.SetDeadline(time.Now().Add(2 * time.Second)); err != nil {
				t.Fatal(err)
			}
			done := make(chan error, 1)
			finished := make(chan struct{})
			go func() {
				conn, err := listener.AcceptUnix()
				if err != nil {
					done <- err
					return
				}
				_, err = io.WriteString(conn, tc.wire)
				if err == nil && tc.finishEOF {
					err = conn.CloseWrite()
				}
				select {
				case <-finished:
				case <-time.After(2 * time.Second):
					err = errors.Join(err, errors.New("receiver did not return within the test limit"))
				}
				done <- errors.Join(err, conn.Close())
			}()
			ctx, cancel := context.WithTimeout(t.Context(), 200*time.Millisecond)
			defer cancel()
			handled, err := receiveBoundedRequest(ctx, root, 0, unexpectedAttachment(t))
			close(finished)
			if peerErr := <-done; peerErr != nil {
				t.Fatal(peerErr)
			}
			if handled || err == nil {
				t.Fatalf("receiver = %t, %v; want rejection before the callback", handled, err)
			}
			if tc.deadline && ctx.Err() != context.DeadlineExceeded && !errors.Is(err, os.ErrDeadlineExceeded) {
				t.Fatalf("stalled receiver returned %v; want a deadline", err)
			}
		})
	}
}

func unexpectedAttachment(t *testing.T) func(string, storage.Identity) error {
	t.Helper()
	return func(agent string, database storage.Identity) error {
		t.Errorf("unexpected attachment for %q with database %+v", agent, database)
		return errors.New("test forbids attaching")
	}
}

func attachmentReplyToSender(ctx context.Context, path, reply string) (_ []byte, err error) {
	var dialer net.Dialer
	stream, err := dialer.DialContext(ctx, "unix", path)
	if err != nil {
		return nil, err
	}
	defer func() { err = errors.Join(err, stream.Close()) }()
	if deadline, ok := ctx.Deadline(); ok {
		if err := stream.SetDeadline(deadline); err != nil {
			return nil, err
		}
	}
	wire, err := io.ReadAll(stream)
	if err != nil {
		return nil, err
	}
	prefix := reply[:min(len(reply), attachmentReplyPrefixBytes)]
	n, err := io.WriteString(stream, prefix)
	if err != nil {
		return wire, err
	}
	if n != len(prefix) {
		return wire, io.ErrShortWrite
	}
	if len(reply) == len(prefix) {
		return wire, nil
	}
	n, err = io.WriteString(stream, reply[len(prefix):])
	if n == 0 && len(reply)-len(prefix) == 1 && errors.Is(err, unix.EPIPE) {
		return wire, nil
	}
	if err != nil {
		return wire, err
	}
	if n != len(reply)-len(prefix) {
		return wire, io.ErrShortWrite
	}
	return wire, nil
}

func attachmentProcess(t *testing.T, pid int) host.ProcessIdentity {
	t.Helper()
	info, err := host.InspectProcess(pid)
	if err != nil || info == nil || info.Zombie {
		t.Fatalf("inspect process %d = %+v, %v", pid, info, err)
	}
	return info.Identity
}

func attachmentTempRoot(t *testing.T) string {
	t.Helper()
	root, err := os.MkdirTemp("/tmp", "cfat-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(root); err != nil {
			t.Error(err)
		}
	})
	return root
}

func attachmentDirectory(root string, runner host.ProcessIdentity) string {
	return filepath.Join(root, fmt.Sprintf("cafleet-%d-%d-%s", os.Geteuid(), runner.PID, runner.StartIdentity))
}

func attachmentCheckPrivateDirectory(t *testing.T, dir string) {
	t.Helper()
	info, err := os.Lstat(dir)
	if err != nil || !info.IsDir() || info.Mode().Perm() != 0o700 {
		t.Fatalf("attachment directory = %v, %v; want a private directory", info, err)
	}
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok || int(stat.Uid) != os.Geteuid() {
		t.Fatalf("attachment directory must be owned by the effective UID %d", os.Geteuid())
	}
}

func attachmentCheckRemoved(t *testing.T, dir string) {
	t.Helper()
	if _, err := os.Lstat(dir); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("attachment directory %q stat = %v; want absent", dir, err)
	}
}

func attachmentListen(t *testing.T, dir string) *net.UnixListener {
	t.Helper()
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: filepath.Join(dir, "pty"), Net: "unix"})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := listener.Close(); err != nil {
			t.Error(err)
		}
	})
	return listener
}

func attachmentDatabase(t *testing.T) (*sqlite3.Conn, string) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "attachment.db")
	if _, err := storage.Prepare(path); err != nil {
		t.Fatal(err)
	}
	conn, err := storage.Invocation(path, time.Now().Add(5*time.Second))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := conn.Close(); err != nil {
			t.Error(err)
		}
	})
	return conn, path
}
