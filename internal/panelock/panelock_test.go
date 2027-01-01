package panelock

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"
)

func TestPanelockValidInput(t *testing.T) {
	for _, tc := range []struct {
		text string
		want bool
	}{
		{"", false}, {" \u0085\u3000", false}, {" x ", true}, {"雪 café", true},
		{"x\x00y", false}, {"x\ty", false}, {"x\ny", false}, {"x\ry", false},
		{"x\x1fy", false}, {"x\x7fy", false}, {"x\u0085y", true}, {"x\xffy", false},
	} {
		if got := ValidInput(tc.text); got != tc.want {
			t.Errorf("ValidInput(%q) = %t, want %t", tc.text, got, tc.want)
		}
	}
}

func TestPanelockDerivesPrivateDatabaseAdjacentPaths(t *testing.T) {
	database, databaseURL, target := panelockTestDatabase(t)
	alias := filepath.Join(filepath.Dir(database), "alias.db")
	if err := os.Symlink(database, alias); err != nil {
		t.Fatal(err)
	}
	aliasURL := panelockTestURL(alias)
	const paneDigest = "3268a64d5b1d06b2489b3bffcd220215486fc6495b490e90e4fa97932d8ccb1f"
	const layoutDigest = "7902699be42c8a8e46fbbb4501726517e86b22c56a189f7625a6da49081b2451"
	wantPane := filepath.Join(database+".pane-locks", paneDigest+".lock")
	wantLayout := filepath.Join(database+".layout-locks", layoutDigest+".lock")
	for _, selector := range []string{databaseURL, aliasURL} {
		panePath, err := LockPath(selector, target)
		if err != nil || panePath != wantPane {
			t.Fatalf("pane lock path = %q, %v; want %q", panePath, err, wantPane)
		}
		layoutPath, err := LayoutLockPath(selector, 7)
		if err != nil || layoutPath != wantLayout {
			t.Fatalf("layout lock path = %q, %v; want %q", layoutPath, err, wantLayout)
		}
	}
	for _, path := range []string{filepath.Dir(wantPane), filepath.Dir(wantLayout)} {
		if _, err := os.Lstat(path); !errors.Is(err, fs.ErrNotExist) {
			t.Fatalf("path lookup changed %q: %v", path, err)
		}
	}
	if _, err := LockPath(databaseURL, Target{}); err == nil || err.Error() != "pane input requires a concrete placement" {
		t.Fatalf("missing pane error = %v", err)
	}
	if _, err := LockPath(panelockTestURL(database+".missing"), target); err == nil || !strings.HasPrefix(err.Error(), "cannot resolve database input-lock identity: ") {
		t.Fatalf("missing database error = %v", err)
	}

	pane, err := TryAcquirePane(databaseURL, target)
	if err != nil || pane == nil {
		t.Fatalf("acquire pane = %v, %v", pane, err)
	}
	defer pane.Close()
	before := panelockFileInfo(t, wantPane)
	const marker = "preexisting lock bytes\n"
	if err := os.WriteFile(wantPane, []byte(marker), 0o600); err != nil {
		t.Fatal(err)
	}
	if other, err := TryAcquirePane(aliasURL, target); err != nil || other != nil {
		t.Fatalf("alias should be busy: %v, %v", other, err)
	}
	for _, other := range []Target{
		{Backend: "herdr", MuxSession: target.MuxSession, MuxPaneID: target.MuxPaneID},
		{Backend: target.Backend, MuxSession: "other", MuxPaneID: target.MuxPaneID},
	} {
		distinct, err := TryAcquirePane(databaseURL, other)
		if err != nil || distinct == nil {
			t.Fatalf("independent pane lock = %v, %v", distinct, err)
		}
		if err := distinct.Close(); err != nil {
			t.Fatal(err)
		}
	}
	if err := pane.Release(); err != nil {
		t.Fatal(err)
	}
	aliasPane, err := TryAcquirePane(aliasURL, target)
	if err != nil || aliasPane == nil {
		t.Fatalf("acquire released alias pane = %v, %v", aliasPane, err)
	}
	defer aliasPane.Close()
	if after := panelockFileInfo(t, wantPane); !os.SameFile(before, after) || after.Mode() != 0o600 {
		t.Fatalf("reused pane lock changed identity or permissions: %v", after.Mode())
	}
	contents, err := os.ReadFile(wantPane)
	if err != nil || string(contents) != marker {
		t.Fatalf("reused pane lock bytes = %q, %v", contents, err)
	}
	layout, err := TryAcquireLayout(databaseURL, 7)
	if err != nil || layout == nil {
		t.Fatalf("acquire layout = %v, %v", layout, err)
	}
	defer layout.Close()
	if got := panelockFileInfo(t, wantLayout).Mode(); got != 0o600 {
		t.Fatalf("layout lock permissions = %v, want 0600", got)
	}
	if other, err := TryAcquireLayout(aliasURL, 7); err != nil || other != nil {
		t.Fatalf("same fleet through alias should be busy: %v, %v", other, err)
	}
	otherFleet, err := TryAcquireLayout(aliasURL, 8)
	if err != nil || otherFleet == nil {
		t.Fatalf("other fleet should be free: %v, %v", otherFleet, err)
	}
	defer otherFleet.Close()
}

func TestPanelockValidateBindingRejectsAnotherPlacementOrNamedFile(t *testing.T) {
	database, selector, target := panelockTestDatabase(t)
	held, err := TryAcquirePane(selector, target)
	if err != nil || held == nil {
		t.Fatalf("acquire pane = %v, %v", held, err)
	}
	defer held.Close()
	if err := held.ValidateBinding(selector, target); err != nil {
		t.Fatal(err)
	}
	sibling := database + ".sibling"
	if err := os.WriteFile(sibling, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	otherPane := "%foreign"
	changed := target
	changed.MuxPaneID = &otherPane
	for _, binding := range []struct {
		selector string
		target   Target
	}{{selector, changed}, {panelockTestURL(sibling), target}} {
		if err := held.ValidateBinding(binding.selector, binding.target); err == nil || err.Error() != "held pane lock binding mismatch" {
			t.Fatalf("different binding returned %v", err)
		}
	}
	path, err := LockPath(selector, target)
	if err != nil {
		t.Fatal(err)
	}
	retained := path + ".retained"
	if err := os.Rename(path, retained); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(retained, path); err != nil {
		t.Fatal(err)
	}
	if err := held.ValidateBinding(selector, target); err == nil || err.Error() != "held pane lock pathname identity mismatch" {
		t.Fatalf("symlink to held inode returned %v", err)
	}
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte("replacement"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := held.ValidateBinding(selector, target); err == nil || err.Error() != "held pane lock pathname identity mismatch" {
		t.Fatalf("replacement lock returned %v", err)
	}
	contents, err := os.ReadFile(path)
	if err != nil || string(contents) != "replacement" {
		t.Fatalf("replacement bytes = %q, error %v", contents, err)
	}
}

func TestPanelockExpiredDeadlineRetainsEachLockTypeAttemptSemantics(t *testing.T) {
	database, selector, target := panelockTestDatabase(t)
	deadline := time.Now().Add(-time.Millisecond)
	if lock, err := AcquireLayout(selector, 7, deadline); err != nil || lock != nil {
		t.Fatalf("expired layout acquisition = %v, %v", lock, err)
	}
	if _, err := os.Stat(database + ".layout-locks"); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("expired layout acquisition created a directory: %v", err)
	}
	pane, err := AcquirePane(selector, target, deadline)
	if err != nil || pane == nil {
		t.Fatalf("expired pane acquisition of a free lock = %v, %v", pane, err)
	}
	defer pane.Close()
	if err := pane.Release(); err != nil {
		t.Fatal(err)
	}
	if ok, err := pane.ReacquireWithin(deadline); err != nil || !ok {
		t.Fatalf("expired pane reacquisition of a free lock = %t, %v", ok, err)
	}
}

func TestPanelockCrossProcessContentionExplicitReleaseAndProcessExit(t *testing.T) {
	_, selector, target := panelockTestDatabase(t)
	pane, err := TryAcquirePane(selector, target)
	if err != nil || pane == nil {
		t.Fatalf("open pane lock = %v, %v", pane, err)
	}
	defer pane.Close()
	if err := pane.Release(); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 8*time.Second)
	defer cancel()
	executable, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	child := exec.CommandContext(ctx, executable, "-test.run=^TestPanelockPeer$")
	child.Env = append(os.Environ(), "CAFLEET_PANELOCK_TEST_DATABASE="+selector)
	child.Stderr = os.Stderr
	stdin, err := child.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	stdout, err := child.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := child.Start(); err != nil {
		t.Fatal(err)
	}
	reaped := false
	t.Cleanup(func() {
		if !reaped {
			cancel()
			child.Wait()
		}
	})
	peer := bufio.NewScanner(stdout)
	assertPanelockPeerLine(t, peer, "held")

	if busy, err := TryAcquirePane(selector, target); err != nil || busy != nil {
		t.Fatalf("contended pane = %v, %v", busy, err)
	}
	if busy, err := TryAcquireLayout(selector, 7); err != nil || busy != nil {
		t.Fatalf("contended layout = %v, %v", busy, err)
	}
	const wait = 85 * time.Millisecond
	started := time.Now()
	if ok, err := pane.ReacquireWithin(started.Add(wait)); err != nil || ok {
		t.Fatalf("contended pane reacquire = %t, %v", ok, err)
	}
	assertPanelockBudget(t, started, wait)
	started = time.Now()
	if busy, err := AcquirePane(selector, target, started.Add(wait)); err != nil || busy != nil {
		t.Fatalf("contended pane acquire = %v, %v", busy, err)
	}
	assertPanelockBudget(t, started, wait)
	started = time.Now()
	if busy, err := AcquireLayout(selector, 7, started.Add(wait)); err != nil || busy != nil {
		t.Fatalf("contended layout acquire = %v, %v", busy, err)
	}
	assertPanelockBudget(t, started, wait)

	if _, err := io.WriteString(stdin, "r"); err != nil {
		t.Fatal(err)
	}
	assertPanelockPeerLine(t, peer, "released")
	if ok, err := pane.ReacquireWithin(time.Now().Add(time.Second)); err != nil || !ok {
		t.Fatalf("reacquire while peer keeps descriptor open = %t, %v", ok, err)
	}
	if busy, err := TryAcquireLayout(selector, 7); err != nil || busy != nil {
		t.Fatalf("peer's unrelated layout must remain busy: %v, %v", busy, err)
	}
	if err := child.Process.Kill(); err != nil {
		t.Fatal(err)
	}
	err = child.Wait()
	reaped = true
	var exit *exec.ExitError
	if !errors.As(err, &exit) || exit.Sys().(syscall.WaitStatus).Signal() != syscall.SIGKILL {
		t.Fatalf("holder exit = %v, want SIGKILL", err)
	}
	layout, err := AcquireLayout(selector, 7, time.Now().Add(time.Second))
	if err != nil || layout == nil {
		t.Fatalf("acquire layout after holder exit = %v, %v", layout, err)
	}
	defer layout.Close()
}

func TestPanelockPeer(t *testing.T) {
	selector := os.Getenv("CAFLEET_PANELOCK_TEST_DATABASE")
	if selector == "" {
		t.Skip("subprocess lock holder")
	}
	pane, err := TryAcquirePane(selector, panelockTestTarget())
	if err != nil || pane == nil {
		t.Fatalf("peer acquire pane = %v, %v", pane, err)
	}
	defer pane.Close()
	layout, err := TryAcquireLayout(selector, 7)
	if err != nil || layout == nil {
		t.Fatalf("peer acquire layout = %v, %v", layout, err)
	}
	defer layout.Close()
	fmt.Println("held")
	var request [1]byte
	if _, err := io.ReadFull(os.Stdin, request[:]); err != nil || request[0] != 'r' {
		t.Fatalf("peer release request = %q, %v", request, err)
	}
	if err := pane.Release(); err != nil {
		t.Fatal(err)
	}
	fmt.Println("released")
	if _, err := io.Copy(io.Discard, os.Stdin); err != nil {
		t.Fatal(err)
	}
}

func panelockTestDatabase(t *testing.T) (string, string, Target) {
	t.Helper()
	dir, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	database := filepath.Join(dir, "db with spaces.sqlite")
	if err := os.WriteFile(database, nil, 0o600); err != nil {
		t.Fatal(err)
	}
	return database, panelockTestURL(database), panelockTestTarget()
}

func panelockTestURL(path string) string {
	return "sqlite:///" + path
}

func panelockTestTarget() Target {
	pane := "%2"
	return Target{Backend: "tmux", MuxSession: "srv", MuxPaneID: &pane}
}

func panelockFileInfo(t *testing.T, path string) fs.FileInfo {
	t.Helper()
	info, err := os.Lstat(path)
	if err != nil {
		t.Fatal(err)
	}
	return info
}

func assertPanelockPeerLine(t *testing.T, peer *bufio.Scanner, want string) {
	t.Helper()
	if !peer.Scan() || peer.Text() != want {
		t.Fatalf("peer line = %q, error %v, want %q", peer.Text(), peer.Err(), want)
	}
}

func assertPanelockBudget(t *testing.T, started time.Time, wait time.Duration) {
	t.Helper()
	if elapsed := time.Since(started); elapsed < wait || elapsed > time.Second {
		t.Fatalf("busy wait took %v, want at least %v and at most one second", elapsed, wait)
	}
}
