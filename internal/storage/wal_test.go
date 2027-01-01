package storage

import (
	"bytes"
	"fmt"
	"os"
	"path/filepath"
	"testing"

	"github.com/himkt/cafleet"
)

func TestCheckReleaseUsesCommittedWALDespiteInFlightWrite(t *testing.T) {
	writer, path := initializedFile(t)
	checkValue(t, writer, "PRAGMA journal_mode=WAL", "wal")
	execSQL(t, writer, `PRAGMA wal_autocheckpoint=0; PRAGMA cache_size=4; PRAGMA cache_spill=ON;
CREATE TABLE payload(bytes BLOB); INSERT INTO payload VALUES(zeroblob(65536))`)
	checkValue(t, writer, "PRAGMA wal_checkpoint(TRUNCATE)", "0")
	execSQL(t, writer, "UPDATE cafleet_database SET cafleet_version='"+incompatibleVersion+"'")

	reader := openConn(t, path)
	checkValue(t, reader, releaseQuery, incompatibleVersion)
	committed := databaseFiles(t, path)
	if len(committed["-wal"]) == 0 || len(committed["-shm"]) == 0 || !bytes.Contains(committed[""], []byte(cafleet.Version)) {
		t.Fatal("fixture must keep the current release in main and commit the incompatible release to WAL")
	}

	execSQL(t, writer, "BEGIN IMMEDIATE; UPDATE cafleet_database SET cafleet_version='"+cafleet.Version+"'; UPDATE payload SET bytes=zeroblob(1048576)")
	if err := writer.CacheFlush(); err != nil {
		t.Fatal(err)
	}
	checkValue(t, writer, releaseQuery, cafleet.Version)
	checkValue(t, reader, releaseQuery, incompatibleVersion)
	before := databaseFiles(t, path)
	committedSize := len(committed["-wal"])
	if len(before["-wal"]) <= committedSize || !bytes.Contains(before["-wal"][committedSize:], []byte(cafleet.Version)) {
		t.Fatal("in-flight compatible release was not spilled to WAL")
	}
	if err := CheckRelease(path); err == nil {
		t.Fatal("preflight accepted the main-file or in-flight version")
	}
	checkDatabaseFiles(t, path, before)

	withoutSHM := filepath.Join(t.TempDir(), "WAL without SHM #?.db")
	for _, suffix := range []string{"", "-wal"} {
		if err := os.WriteFile(withoutSHM+suffix, before[suffix], 0o600); err != nil {
			t.Fatal(err)
		}
	}
	copyBefore := databaseFiles(t, withoutSHM)
	if err := CheckRelease(withoutSHM); err == nil {
		t.Fatal("missing SHM hid the incompatible committed release")
	}
	checkDatabaseFiles(t, withoutSHM, copyBefore)

	execSQL(t, writer, "COMMIT")
	if err := CheckRelease(path); err != nil {
		t.Fatalf("preflight refused the newly committed compatible release: %v", err)
	}
	current := databaseFiles(t, path)
	for _, suffix := range []string{"", "-wal"} {
		if err := os.WriteFile(withoutSHM+suffix, current[suffix], 0o600); err != nil {
			t.Fatal(err)
		}
	}
	copyBefore = databaseFiles(t, withoutSHM)
	if err := CheckRelease(withoutSHM); err != nil {
		t.Fatalf("preflight refused the compatible committed release without SHM: %v", err)
	}
	checkDatabaseFiles(t, withoutSHM, copyBefore)
}

func TestCheckReleaseDuringWALCheckpoints(t *testing.T) {
	writer, path := initializedFile(t)
	checkValue(t, writer, "PRAGMA journal_mode=WAL", "wal")
	execSQL(t, writer, `PRAGMA wal_autocheckpoint=0; PRAGMA synchronous=OFF;
CREATE TABLE progress(n); INSERT INTO progress VALUES(0)`)
	const iterations = 32
	start := make(chan struct{})
	done := make(chan error, 1)
	go func() {
		<-start
		for range iterations {
			if err := writer.Exec("UPDATE progress SET n=n+1; PRAGMA wal_checkpoint(TRUNCATE)"); err != nil {
				done <- fmt.Errorf("writer update/checkpoint: %w", err)
				return
			}
		}
		done <- nil
	}()
	close(start)
	for iteration := range iterations {
		if err := CheckRelease(path); err != nil {
			t.Errorf("preflight %d during resets: %v", iteration, err)
			break
		}
	}
	if err := <-done; err != nil {
		t.Fatal(err)
	}
	checkValue(t, writer, "SELECT n FROM progress", fmt.Sprint(iterations))
}

func TestCheckReleaseFollowsSamePathReplacement(t *testing.T) {
	retained, path := initializedFile(t)
	if err := CheckRelease(path); err != nil {
		t.Fatal(err)
	}
	oldIdentity := readValue(t, retained, instanceQuery)
	replacement, replacementPath := initializedFile(t)
	execSQL(t, replacement, "UPDATE cafleet_database SET cafleet_version='"+incompatibleVersion+"'")
	if oldIdentity == readValue(t, replacement, instanceQuery) {
		t.Fatal("replacement must have a distinct durable identity")
	}
	if err := os.Rename(replacementPath, path); err != nil {
		t.Fatal(err)
	}
	before := databaseFiles(t, path)
	if err := CheckRelease(path); err == nil {
		t.Fatal("preflight used the compatible release of the displaced file instance")
	}
	checkDatabaseFiles(t, path, before)
	checkValue(t, retained, releaseQuery, cafleet.Version)
}
