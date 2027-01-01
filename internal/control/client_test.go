package control

import (
	"bytes"
	"errors"
	"io"
	"io/fs"
	"net"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"
)

const clientHealthBody = `{"protocol_version":3,"kind":"health","identity":{"database_identity_json":{"canonical_path":"/private/db","instance_id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","device":1,"inode":2},"fleet_id":2,"member_id":3,"director_member_id":1,"run_id":7,"owner_epoch":2,"launch_nonce":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"}}`
const clientPrivateError = "private control socket identity required"
const clientDeadlineError = "operation exceeded its deadline"

func TestControlClientChecksPrivateEndpoint(t *testing.T) {
	path := clientTestPath(t)
	deadline := time.Now().Add(time.Second)
	if client, err := Connect(path, deadline); client != nil || !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("missing ready endpoint returned client %v, error %v", client, err)
	}
	if err := os.WriteFile(path, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	assertClientRejected(t, Connect, path, clientPrivateError)
	assertClientRejected(t, ConnectStarting, path, clientPrivateError)
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	listener := openClientTestSocket(t, path, 0o644)
	assertClientRejected(t, Connect, path, clientPrivateError)
	if err := os.Chmod(path, 0o600); err != nil {
		t.Fatal(err)
	}
	alias := filepath.Join(filepath.Dir(path), "alias")
	if err := os.Symlink(path, alias); err != nil {
		t.Fatal(err)
	}
	assertClientRejected(t, Connect, alias, clientPrivateError)
	client, err := Connect(path, time.Now().Add(time.Second))
	if err != nil {
		t.Fatal(err)
	}
	defer client.Close()
	peer := acceptClientTestSocket(t, listener)
	defer peer.Close()

	t.Run("foreign owner", func(t *testing.T) {
		if os.Geteuid() != 0 {
			t.Skip("changing scratch socket ownership requires root")
		}
		if err := os.Chown(path, 1, -1); err != nil {
			t.Fatal(err)
		}
		assertClientRejected(t, Connect, path, clientPrivateError)
		assertClientRejected(t, ConnectStarting, path, clientPrivateError)
	})
}

func TestControlClientConnectedStreamSurvivesPathReplacement(t *testing.T) {
	path := clientTestPath(t)
	listener := openClientTestSocket(t, path, 0o600)
	client, err := Connect(path, time.Now().Add(time.Second))
	if err != nil {
		t.Fatal(err)
	}
	defer client.Close()
	peer := acceptClientTestSocket(t, listener)
	defer peer.Close()
	if err := os.Rename(path, path+".old"); err != nil {
		t.Fatal(err)
	}
	replacement := openClientTestSocket(t, path, 0o644)
	assertClientRejected(t, Connect, path, clientPrivateError)
	if err := os.Chmod(path, 0o600); err != nil {
		t.Fatal(err)
	}
	reconnected, err := Connect(path, time.Now().Add(time.Second))
	if err != nil {
		t.Fatal(err)
	}
	defer reconnected.Close()
	replacementPeer := acceptClientTestSocket(t, replacement)
	defer replacementPeer.Close()
	verifyClientTestExchange(t, client, peer, frameRustErrorBody)
	verifyClientTestExchange(t, reconnected, replacementPeer, frameRustReplyBody)
}

func TestControlClientStartingRetriesUntilEndpointIsReady(t *testing.T) {
	for _, state := range []string{"missing", "nonprivate", "refused"} {
		t.Run(state, func(t *testing.T) {
			path := clientTestPath(t)
			var listener *net.UnixListener
			var makeReady func() error
			switch state {
			case "missing":
				makeReady = func() error {
					var err error
					listener, err = bindClientTestSocket(path, 0o600)
					return err
				}
			case "nonprivate":
				listener = openClientTestSocket(t, path, 0o644)
				makeReady = func() error { return os.Chmod(path, 0o600) }
			case "refused":
				stale := openClientTestSocket(t, path, 0o600)
				stale.SetUnlinkOnClose(false)
				if err := stale.Close(); err != nil {
					t.Fatal(err)
				}
				if client, err := Connect(path, time.Now().Add(time.Second)); client != nil || !errors.Is(err, syscall.ECONNREFUSED) {
					t.Fatalf("ready connect to stale socket returned %v, %v", client, err)
				}
				makeReady = func() error {
					if err := os.Remove(path); err != nil {
						return err
					}
					var err error
					listener, err = bindClientTestSocket(path, 0o600)
					return err
				}
			}
			ready := make(chan error, 1)
			time.AfterFunc(30*time.Millisecond, func() { ready <- makeReady() })
			client, err := ConnectStarting(path, time.Now().Add(time.Second))
			if publishErr := <-ready; publishErr != nil {
				t.Fatal(publishErr)
			}
			defer listener.Close()
			if err != nil {
				t.Fatal(err)
			}
			defer client.Close()
			peer := acceptClientTestSocket(t, listener)
			defer peer.Close()
			verifyClientTestExchange(t, client, peer, frameRustErrorBody)
		})
	}

	path := clientTestPath(t)
	assertClientRejected(t, func(path string, _ time.Time) (*Client, error) {
		return Connect(path, time.Now().Add(-time.Millisecond))
	}, path, clientDeadlineError)
	deadline := time.Now().Add(60 * time.Millisecond)
	client, err := ConnectStarting(path, deadline)
	assertControlError(t, err, clientDeadlineError)
	if client != nil || time.Now().Before(deadline) {
		t.Fatal("starting connect returned before the missing endpoint exhausted its deadline")
	}
}

func TestControlClientExchangeDeadlineAppliesBeforeAndDuringIO(t *testing.T) {
	for _, phase := range []string{"expired", "write", "read"} {
		t.Run(phase, func(t *testing.T) {
			path := clientTestPath(t)
			listener := openClientTestSocket(t, path, 0o600)
			client, err := Connect(path, time.Now().Add(time.Second))
			if err != nil {
				t.Fatal(err)
			}
			defer client.Close()
			peer := acceptClientTestSocket(t, listener)
			defer peer.Close()

			body := clientHealthBody
			budget := 120 * time.Millisecond
			switch phase {
			case "expired":
				budget = -time.Millisecond
			case "write":
				if err := client.conn.SetWriteBuffer(1024); err != nil {
					t.Fatal(err)
				}
				const prefix = `{"protocol_version":3,"kind":"submit_exec","literal":"`
				const suffix = `"}`
				body = prefix + strings.Repeat("x", 65536-len(prefix)-len(suffix)) + suffix
			}
			frame, err := client.Exchange([]byte(body), time.Now().Add(budget))
			assertControlError(t, err, clientDeadlineError)
			if len(frame.Body) != 0 {
				t.Fatal("deadline-exceeded exchange returned a reply")
			}
			if err := client.Close(); err != nil {
				t.Fatal(err)
			}
			if err := peer.SetReadDeadline(time.Now().Add(time.Second)); err != nil {
				t.Fatal(err)
			}
			observed, err := io.ReadAll(peer)
			if err != nil {
				t.Fatal(err)
			}
			expected := controlFixtureWire(body)
			switch phase {
			case "expired":
				if len(observed) != 0 {
					t.Fatalf("expired exchange sent %d bytes", len(observed))
				}
			case "write":
				if len(observed) == 0 || len(observed) >= len(expected) || !bytes.HasPrefix(expected, observed) {
					t.Fatalf("blocked write sent %d bytes, want a proper prefix of %d bytes", len(observed), len(expected))
				}
			case "read":
				if !bytes.Equal(observed, expected) {
					t.Fatalf("read deadline: sent %d bytes, expected the full %d-byte frame", len(observed), len(expected))
				}
			}
		})
	}
}

func clientTestPath(t *testing.T) string {
	t.Helper()
	// sockaddr_un paths on macOS have a 104-byte limit.
	dir, err := os.MkdirTemp("/tmp", "cfctl-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(dir) })
	return filepath.Join(dir, "s")
}

func bindClientTestSocket(path string, mode fs.FileMode) (*net.UnixListener, error) {
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		return nil, err
	}
	if err := os.Chmod(path, mode); err != nil {
		listener.Close()
		return nil, err
	}
	return listener, nil
}

func openClientTestSocket(t *testing.T, path string, mode fs.FileMode) *net.UnixListener {
	t.Helper()
	listener, err := bindClientTestSocket(path, mode)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { listener.Close() })
	return listener
}

func acceptClientTestSocket(t *testing.T, listener *net.UnixListener) *net.UnixConn {
	t.Helper()
	if err := listener.SetDeadline(time.Now().Add(time.Second)); err != nil {
		t.Fatal(err)
	}
	peer, err := listener.AcceptUnix()
	if err != nil {
		t.Fatal(err)
	}
	return peer
}

func assertClientRejected(t *testing.T, connect func(string, time.Time) (*Client, error), path, want string) {
	t.Helper()
	client, err := connect(path, time.Now().Add(time.Second))
	if client != nil {
		client.Close()
		t.Fatal("rejected connection returned a client")
	}
	assertControlError(t, err, want)
}

func verifyClientTestExchange(t *testing.T, client *Client, peer *net.UnixConn, replyBody string) {
	t.Helper()
	deadline := time.Now().Add(time.Second)
	if err := peer.SetDeadline(deadline); err != nil {
		t.Fatal(err)
	}
	if _, err := peer.Write(controlFixtureWire(replyBody)); err != nil {
		t.Fatal(err)
	}
	frame, err := client.Exchange([]byte(clientHealthBody), deadline)
	if err != nil || string(frame.Body) != replyBody || frame.AdmittedAt.IsZero() {
		t.Fatalf("reply = %+v, error %v", frame, err)
	}
	want := controlFixtureWire(clientHealthBody)
	got := make([]byte, len(want))
	if _, err := io.ReadFull(peer, got); err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(got, want) {
		t.Fatalf("request = %q, want %q", got, want)
	}
}
