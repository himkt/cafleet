package storage

import (
	"bytes"
	"context"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
	"time"

	"github.com/ncruces/go-sqlite3"
)

func TestRustGoLockContention(t *testing.T) {
	reference, ok := os.LookupEnv("CAFLEET_RUST_REFERENCE")
	if !ok {
		t.Skip("set CAFLEET_RUST_REFERENCE to the matching Rust CLI")
	}
	if !filepath.IsAbs(reference) {
		t.Fatalf("CAFLEET_RUST_REFERENCE must be absolute: %q", reference)
	}
	home := t.TempDir()
	conn, path := initializedFile(t)
	execSQL(t, conn, `INSERT INTO fleets(fleet_id, name, created_at) VALUES(1, 'probe', 'fixture');
INSERT INTO members(member_id, fleet_id, name, status, registered_at) VALUES
    (1, 1, 'sender', 'active', 'fixture'), (2, 1, 'recipient', 'active', 'fixture');
UPDATE fleets SET director_member_id=1 WHERE fleet_id=1`)
	rustSend := func(message string) (*exec.Cmd, context.CancelFunc) {
		ctx, cancel := context.WithTimeout(context.Background(), 12*time.Second)
		cmd := exec.CommandContext(ctx, reference, "--database-url", "sqlite:///"+path,
			"message", "send", "--from-member-id", "1", "--to-member-id", "2", message)
		cmd.Dir = home
		cmd.Env = []string{"HOME=" + home, "XDG_CONFIG_HOME=" + home, "XDG_RUNTIME_DIR=" + home, "TMPDIR=" + home}
		return cmd, cancel
	}

	t.Run("Go writer blocks Rust", func(t *testing.T) {
		execSQL(t, conn, "BEGIN IMMEDIATE")
		defer execSQL(t, conn, "ROLLBACK")
		cmd, cancel := rustSend("blocked")
		defer cancel()
		out, err := cmd.CombinedOutput()
		var exited *exec.ExitError
		if !errors.As(err, &exited) || !bytes.Contains(out, []byte("database is locked")) {
			t.Fatalf("Rust send under Go lock: error %v, output %q", err, out)
		}
		checkValue(t, conn, "SELECT count(*) FROM messages", "0")
	})

	t.Run("Rust writer blocks Go until pending commit completes", func(t *testing.T) {
		observer := openConn(t, path)
		execSQL(t, observer, "PRAGMA busy_timeout=0")
		execSQL(t, conn, "BEGIN")
		defer func() {
			if !conn.GetAutocommit() {
				execSQL(t, conn, "ROLLBACK")
			}
		}()
		checkValue(t, conn, "SELECT count(*) FROM messages", "0")
		cmd, cancel := rustSend("committed by Rust")
		var output bytes.Buffer
		cmd.Stdout, cmd.Stderr = &output, &output
		if err := cmd.Start(); err != nil {
			cancel()
			t.Fatal(err)
		}
		done := make(chan error, 1)
		go func() { done <- cmd.Wait() }()
		defer func() {
			cancel()
			if done != nil {
				<-done
			}
		}()
		deadline := time.Now().Add(3 * time.Second)
		for {
			select {
			case err := <-done:
				done = nil
				t.Fatalf("Rust send exited before Go observed its write lock: %v, output %q", err, output.String())
			default:
			}
			err := observer.Exec("BEGIN IMMEDIATE")
			if errors.Is(err, sqlite3.BUSY) {
				break
			}
			if err != nil {
				t.Fatal(err)
			}
			execSQL(t, observer, "ROLLBACK")
			if time.Now().After(deadline) {
				t.Fatal("Rust never acquired a write lock")
			}
			time.Sleep(10 * time.Millisecond)
		}
		checkValue(t, conn, "SELECT count(*) FROM messages", "0")
		execSQL(t, conn, "ROLLBACK")
		err := <-done
		done = nil
		if err != nil {
			t.Fatalf("Rust send after Go reader released its lock: %v, output %q", err, output.String())
		}
		checkValue(t, observer, "SELECT text FROM messages", "committed by Rust")
	})
}
