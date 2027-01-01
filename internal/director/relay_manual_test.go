//go:build darwin || linux

package director

import (
	"bytes"
	"context"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/creack/pty"
	"github.com/himkt/cafleet/internal/host"
	"github.com/himkt/cafleet/internal/storage"
	"github.com/himkt/cafleet/internal/terminal"
	"github.com/ncruces/go-sqlite3"
	"golang.org/x/sys/unix"
)

func TestDirectorRelayManualSubmitClearsOnlyAfterVerifiedEmptyRedraw(t *testing.T) {
	root := attachmentTempRoot(t)
	path := filepath.Join(root, "manual.db")
	conn := sessionTestOpen(t, path)
	if err := storage.Initialize(conn); err != nil {
		t.Fatal(err)
	}
	sessionTestInsertFleet(t, conn)
	sessionTestExec(t, conn, `INSERT INTO members (member_id,fleet_id,name,status,registered_at)
		VALUES (11,1,'sender','active','2026-12-19T12:00:00.000000+00:00')`)
	first := relayTestSend(t, conn, "first line\nsecond line")
	next := relayTestSend(t, conn, "following line\nsecond line")
	master, slave, err := pty.Open()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = master.Close(); _ = slave.Close() })
	if err := pty.Setsize(master, &pty.Winsize{Rows: 26, Cols: 180}); err != nil {
		t.Fatal(err)
	}
	paintRead, paintWrite, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = paintRead.Close(); _ = paintWrite.Close() })
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, sessionTestExecutable(t), "-test.run=^TestDirectorRelayManualRelayHelper$")
	cmd.Env = append(cmd.Environ(), "CAFLEET_LOOKUP=1", "CAFLEET_TEST_MANUAL_ROOT="+root, "CAFLEET_TEST_MANUAL_DB="+path,
		fmt.Sprintf("CAFLEET_TEST_MANUAL_FIRST=%d", first.MessageID), fmt.Sprintf("CAFLEET_TEST_MANUAL_NEXT=%d", next.MessageID))
	cmd.Stdin, cmd.Stdout, cmd.ExtraFiles = slave, slave, []*os.File{paintRead}
	var diagnostics bytes.Buffer
	cmd.Stderr = &diagnostics
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if cmd.ProcessState == nil {
			_ = cmd.Process.Kill()
			_ = cmd.Wait()
		}
		if t.Failed() && diagnostics.Len() != 0 {
			t.Logf("private relay diagnostics: %s", &diagnostics)
		}
	})
	var display bytes.Buffer
	readUntil := func(needle string) { relayHostTestReadUntil(t, ctx, master, &display, needle) }
	readUntil("manual-lookup-end\a")
	_, tail, found := strings.Cut(display.String(), "manual-lookup=")
	directory, _, terminated := strings.Cut(tail, ";manual-lookup-end\a")
	if !found || !terminated || !strings.HasPrefix(directory, "/tmp/cfl.") {
		t.Fatalf("missing private native lookup directory in %q", &display)
	}
	readUntil("manual-ready\a")
	runner := attachmentProcess(t, cmd.Process.Pid)
	if err := requestAttachment(ctx, root, runner, "codex", conn, func(target host.ProcessIdentity) error {
		if target != runner || target.PID != cmd.Process.Pid {
			return fmt.Errorf("unexpected registration signal target: %+v", target)
		}
		return cmd.Process.Signal(unix.SIGURG)
	}); err != nil {
		t.Fatal(err)
	}
	relayManualBind(t, conn, runner)
	assertHeld := func() {
		t.Helper()
		relayTestMessageState(t, conn, first.MessageID, "sent")
		relayTestMessageState(t, conn, next.MessageID, "queued")
		relayManualRequireLookupCount(t, directory, 0)
	}
	readUntil("manual-edited\a")
	assertHeld()
	relayManualWrite(t, paintWrite, "r")
	readUntil("manual-restored-quiet\a")
	assertHeld()
	relayManualWrite(t, paintWrite, "e")
	readUntil("manual-empty-before-submit-quiet\a")
	assertHeld()
	relayManualWrite(t, paintWrite, "d")
	readUntil("manual-draft-redrawn\a")
	select {
	case <-time.After(150 * time.Millisecond):
	case <-ctx.Done():
		t.Fatal(ctx.Err())
	}
	relayManualWrite(t, master, "\r")
	readUntil("manual-enter-forwarded\a")
	assertHeld()

	relayManualWrite(t, paintWrite, "c")
	stageCtx, stopStage := context.WithTimeout(ctx, 2*time.Second)
	defer stopStage()
	relayHostTestReadUntil(t, stageCtx, master, &display, "manual-successor-staged\a")
	relayTestMessageState(t, conn, first.MessageID, "sent")
	relayManualRequireLookupCount(t, directory, 0)
	relayManualWrite(t, paintWrite, "n")
	readUntil("manual-successor-enter\a")
	relayManualWaitForLookupCount(t, directory, 1)
	relayTestMessageState(t, conn, next.MessageID, "sent")
	relayManualWrite(t, master, "q")
	readUntil("manual-native-idle\a")
	relayManualRequireLookupCount(t, directory, 0)
	if err := cmd.Process.Signal(unix.SIGTERM); err != nil {
		t.Fatal(err)
	}
	if err := cmd.Wait(); err != nil {
		t.Fatalf("private relay failed: %v", err)
	}
	relayTestSessionCount(t, conn, "0")
}

func relayManualBind(t *testing.T, conn *sqlite3.Conn, runner host.ProcessIdentity) {
	t.Helper()
	session, fleet, err := ReadSession(conn, runner)
	if err != nil || session == nil || fleet != nil {
		t.Fatalf("private Director session = %+v, fleet %v, %v", session, fleet, err)
	}
	tx, err := conn.BeginImmediate()
	if err != nil {
		t.Fatal(err)
	}
	defer tx.Rollback()
	if err := (Registration{Session: session}).Bind(conn, 1); err != nil {
		t.Fatal(err)
	}
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
}

func TestDirectorRelayManualRelayHelper(t *testing.T) {
	root := os.Getenv("CAFLEET_TEST_MANUAL_ROOT")
	if root == "" {
		return
	}
	ctx, cancel := context.WithTimeout(t.Context(), 9*time.Second)
	defer cancel()
	paint := os.NewFile(3, "manual paint commands")
	defer paint.Close()
	native := exec.CommandContext(ctx, sessionTestExecutable(t), "-test.run=^TestDirectorRelayManualNativeHelper$")
	native.Env = append(native.Environ(), "CAFLEET_TEST_MANUAL_NATIVE=1")
	native.ExtraFiles = []*os.File{paint}
	status, err := RunRelayTransport(ctx, RelayTransportOptions{
		Input: os.Stdin, Output: os.Stdout, Diagnostics: os.Stderr, Native: native, AttachmentRoot: root,
		ResolveAttachment: func(ctx context.Context, child host.ProcessIdentity, _ []string, agent string, expected storage.Identity) (*RelayAttachment, error) {
			deadline, _ := ctx.Deadline()
			conn, err := storage.Invocation(os.Getenv("CAFLEET_TEST_MANUAL_DB"), deadline)
			if err != nil {
				return nil, err
			}
			return &RelayAttachment{Conn: conn, Close: conn.Close, Database: expected, Agent: agent, Version: "0.178.0", Native: child,
				Server: sessionTestServer(), Context: sessionTestContext()}, nil
		},
	})
	if err != nil || status != 1 {
		t.Fatalf("private native status = %d, %v", status, err)
	}
	os.Exit(0)
}

func TestDirectorRelayManualNativeHelper(t *testing.T) {
	if os.Getenv("CAFLEET_TEST_MANUAL_NATIVE") != "1" {
		return
	}
	attached, err := terminal.NewAttachedTerminal(os.Stdin)
	if err != nil {
		t.Fatal(err)
	}
	if err := attached.EnterRaw(); err != nil {
		t.Fatal(err)
	}
	defer attached.Close()
	timer := time.AfterFunc(8*time.Second, func() { os.Exit(124) })
	defer timer.Stop()
	paint := os.NewFile(3, "manual paint commands")
	defer paint.Close()
	first := relayManualFetchLiteral(t, "CAFLEET_TEST_MANUAL_FIRST")
	next := relayManualFetchLiteral(t, "CAFLEET_TEST_MANUAL_NEXT")
	marker := func(text string) { relayManualWrite(t, os.Stdout, "\x1b]0;"+text+"\a") }
	redraw := func(text string) {
		border := strings.Repeat("─", 180)
		width := len(text)
		if text == "" {
			text = "\x1b[2mAsk Codex\x1b[0m"
		}
		relayManualWrite(t, os.Stdout, fmt.Sprintf("\x1b[?1049h\x1b[?2004h\x1b[2J\x1b[23;1H%s\r\n\x1b[1m›\x1b[0m %s\r\n%s\r\n  GPT-6\x1b[24;%dH", border, text, border, 3+width))
	}
	marker("manual-lookup=" + os.Getenv("CAFLEET_LOOKUP_DIR") + ";manual-lookup-end")
	redraw("")
	marker("manual-ready")
	relayManualExpect(t, os.Stdin, "\x1b[200~"+first+"\x1b[201~")
	redraw("edited notification")
	relayManualExpectQuiet(t)
	marker("manual-edited")
	relayManualExpect(t, paint, "r")
	redraw(first)
	relayManualExpectQuiet(t)
	marker("manual-restored-quiet")
	relayManualExpect(t, paint, "e")
	redraw("")
	relayManualExpectQuiet(t)
	marker("manual-empty-before-submit-quiet")
	relayManualExpect(t, paint, "d")
	redraw("edited notification")
	marker("manual-draft-redrawn")
	relayManualExpect(t, os.Stdin, "\r")
	marker("manual-enter-forwarded")
	relayManualExpect(t, paint, "c")
	redraw("")
	relayManualExpect(t, os.Stdin, "\x1b[200~"+next+"\x1b[201~")
	marker("manual-successor-staged")
	relayManualExpect(t, paint, "n")
	redraw(next)
	relayManualExpect(t, os.Stdin, "\r")
	marker("manual-successor-enter")
	relayManualExpect(t, os.Stdin, "q")
	marker("manual-native-idle")
	if _, err := io.Copy(io.Discard, paint); err != nil {
		t.Fatal(err)
	}
}

func relayManualFetchLiteral(t *testing.T, key string) string {
	t.Helper()
	id := os.Getenv(key)
	if id == "" {
		t.Fatalf("missing private notification ID in %s", key)
	}
	return "[cafleet #" + id + " from #11] resume your work if something was running | fetch"
}

func relayManualWrite(t *testing.T, writer io.Writer, text string) {
	t.Helper()
	if _, err := io.WriteString(writer, text); err != nil {
		t.Fatal(err)
	}
}

func relayManualExpect(t *testing.T, reader io.Reader, want string) {
	t.Helper()
	got := make([]byte, len(want))
	if count, err := io.ReadFull(reader, got); err != nil || string(got) != want {
		t.Fatalf("private native input = %q, %v; want %q", got[:count], err, want)
	}
}

func relayManualExpectQuiet(t *testing.T) {
	t.Helper()
	fds := []unix.PollFd{{Fd: int32(os.Stdin.Fd()), Events: unix.POLLIN}}
	for {
		ready, err := unix.Poll(fds, 200)
		if err == unix.EINTR {
			continue
		}
		if err != nil || ready != 0 {
			t.Fatalf("private native received unsolicited input, events=%#x, %v", fds[0].Revents, err)
		}
		return
	}
}

func relayManualRequireLookupCount(t *testing.T, path string, want int) {
	t.Helper()
	if got := relayManualLookupCount(t, path); got != want {
		t.Fatalf("lookup sockets = %d, want %d", got, want)
	}
}

func relayManualWaitForLookupCount(t *testing.T, path string, want int) {
	t.Helper()
	deadline := time.Now().Add(time.Second)
	for time.Now().Before(deadline) {
		if relayManualLookupCount(t, path) == want {
			return
		}
		time.Sleep(5 * time.Millisecond)
	}
	relayManualRequireLookupCount(t, path, want)
}

func relayManualLookupCount(t *testing.T, path string) int {
	t.Helper()
	entries, err := os.ReadDir(path)
	if err != nil {
		t.Fatal(err)
	}
	for _, entry := range entries {
		if entry.Type()&os.ModeSocket == 0 {
			t.Fatalf("unexpected lookup directory entry %s (%v)", entry.Name(), entry.Type())
		}
	}
	return len(entries)
}
