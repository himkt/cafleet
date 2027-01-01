//go:build darwin || linux

package terminal

import (
	"context"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/ncruces/go-sqlite3"
)

func TestRunPTYDrainsWhileSQLiteWriteIsContended(t *testing.T) {
	path := filepath.Join(t.TempDir(), "contention.db")
	locker, err := sqlite3.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	defer locker.Close()
	if err := locker.Exec("PRAGMA journal_mode=WAL; CREATE TABLE effects(value TEXT); BEGIN IMMEDIATE"); err != nil {
		t.Fatal(err)
	}

	ctx, cancel := context.WithTimeout(t.Context(), 3*ptyProbeTimeout)
	defer cancel()
	busy := make(chan struct{})
	unlocked := make(chan struct{})
	reportBusy := sync.OnceFunc(func() { close(busy) })
	display := &sqliteContendedPTYDisplay{writeEffect: sync.OnceValue(func() error {
		writer, err := sqlite3.Open(path)
		if err != nil {
			return err
		}
		defer writer.Close()
		writer.SetInterrupt(ctx)
		if err := writer.BusyHandler(func(ctx context.Context, _ int) bool {
			reportBusy()
			select {
			case <-unlocked:
				return ctx.Err() == nil
			case <-ctx.Done():
				return false
			}
		}); err != nil {
			return err
		}
		return writer.Exec("INSERT INTO effects VALUES('written')")
	})}

	waitForBurst, startBurst := ptyTestPipe(t)
	progress, report := ptyTestPipe(t)
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	cmd := exec.Command(exe, "-test.run=^TestPTYContentionChild$", "--", "sqlite-contention")
	cmd.ExtraFiles = []*os.File{waitForBurst, report}
	done := runPTYProbe(ctx, cmd, display)
	select {
	case <-busy:
	case result := <-done:
		t.Fatalf("RunPTY returned before SQLite reported contention: status = %d, error = %v", result.code, result.err)
	case <-ctx.Done():
		t.Fatal("SQLite did not report contention before the watchdog")
	}

	if _, err := startBurst.Write([]byte{1}); err != nil {
		t.Fatal(err)
	}
	if err := progress.SetReadDeadline(time.Now().Add(ptyProbeTimeout)); err != nil {
		t.Fatal(err)
	}
	var marker [1]byte
	if _, err := io.ReadFull(progress, marker[:]); err != nil || marker[0] != 1 {
		t.Fatalf("PTY child stalled while SQLite held the write lock: marker = %v, error = %v", marker, err)
	}
	if err := locker.Exec("COMMIT"); err != nil {
		t.Fatal(err)
	}
	close(unlocked)

	result := awaitPTYProbe(t, done)
	if result.err != nil || result.code != ptyChildExit {
		t.Fatalf("status = %d, error = %v; want status %d", result.code, result.err, ptyChildExit)
	}
	checkPTYReaped(t, cmd, ptyChildExit)
	got := display.output()
	want := "ready" + string(ptyBurst()) + ptyFinalOutput
	if got != want {
		t.Fatalf("ordered PTY output differs after the SQLite wait, got %d bytes; want %d", len(got), len(want))
	}
	stmt, _, err := locker.Prepare("SELECT value FROM effects")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	var values []string
	for stmt.Step() {
		values = append(values, stmt.ColumnText(0))
	}
	if err := stmt.Err(); err != nil || len(values) != 1 || values[0] != "written" {
		t.Fatalf("SQLite effects = %q, error = %v; want one committed write", values, err)
	}
}

type sqliteContendedPTYDisplay struct {
	ptyTestCapture
	writeEffect func() error
}

func (d *sqliteContendedPTYDisplay) Write(p []byte) (int, error) {
	if err := d.writeEffect(); err != nil {
		return 0, err
	}
	return d.ptyTestCapture.Write(p)
}

func TestPTYContentionChild(t *testing.T) {
	if os.Args[len(os.Args)-1] != "sqlite-contention" {
		return
	}
	watchdog := time.AfterFunc(3*ptyProbeTimeout, func() { os.Exit(93) })
	defer watchdog.Stop()
	writePTYProbeBytes(t, os.Stdout, []byte("ready"))
	gate := os.NewFile(3, "burst gate")
	var marker [1]byte
	if _, err := io.ReadFull(gate, marker[:]); err != nil || marker[0] != 1 {
		t.Fatalf("SQLite contention did not release the burst: marker = %v, error = %v", marker, err)
	}
	writePTYProbeBytes(t, os.Stdout, ptyBurst())
	writePTYProbeBytes(t, os.NewFile(4, "burst progress"), []byte{1})
	writePTYProbeBytes(t, os.Stdout, []byte("stdout: ready\n"))
	writePTYProbeBytes(t, os.Stderr, []byte("stderr: final!"))
	os.Exit(ptyChildExit)
}
