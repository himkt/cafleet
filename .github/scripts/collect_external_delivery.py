#!/usr/bin/env python3
"""Collect prior-release and contended default-path evidence on native macOS."""

import argparse
import base64
import contextlib
import ctypes
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import socket
import sqlite3
import struct
import subprocess
import sys
import tarfile
import tempfile
from concurrent.futures import ThreadPoolExecutor


STAMP = "2026-02-03T01:02:00+00:00"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def canonical(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), sort_keys=True).encode()


def digest(data):
    return hashlib.sha256(data).hexdigest()


def stable_version(value):
    require(re.fullmatch(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", value),
            f"expected a stable release version: {value!r}")
    return tuple(map(int, value.split(".")))


def run(binary, home, argv):
    result = subprocess.run(
        [binary, *argv], cwd=home, env={"HOME": str(home), "PATH": str(home / "bin"), "LC_ALL": "C"},
        stdin=subprocess.DEVNULL, capture_output=True, timeout=20, check=False,
    )
    return {"status": result.returncode, "stdout_hex": result.stdout.hex(), "stderr_hex": result.stderr.hex()}


def decoded(reply, stream):
    return bytes.fromhex(reply[f"{stream}_hex"]).decode("utf-8")


def check_version(binary, home, expected):
    reply = run(binary, home, ["--version"])
    require(reply["status"] == 0 and decoded(reply, "stdout") == f"cafleet {expected['version']}\n"
            and decoded(reply, "stderr") == "", f"unexpected version response from {binary}: {reply}")
    require(digest(binary.read_bytes()) == expected["sha256"], f"binary digest changed: {binary}")


def prior_executable(archive, archive_sha256):
    require(digest(archive.read_bytes()) == archive_sha256, "prior archive digest differs")
    with tarfile.open(archive, "r:gz") as package:
        members = package.getmembers()
        require(len(members) == 1 and members[0].isfile() and members[0].name == "cafleet",
                "expected one regular cafleet member in the prior archive")
        with package.extractfile(members[0]) as binary:
            return binary.read()


def install_prior(archive, destination, expected):
    data = prior_executable(archive, expected["archive_sha256"])
    require(digest(data) == expected["sha256"], "prior executable digest differs")
    destination.write_bytes(data)
    destination.chmod(0o700)


def sql(path):
    return contextlib.closing(sqlite3.connect(path, timeout=0, isolation_level=None))


def snapshot(path):
    with sql(path) as db:
        schema = db.execute("SELECT type,name,tbl_name,sql FROM sqlite_schema ORDER BY type,name").fetchall()
        rows = {}
        for kind, name, _, _ in schema:
            if kind == "table":
                identifier = '"' + name.replace('"', '""') + '"'
                cells = db.execute(f"SELECT * FROM {identifier}").fetchall()
                normalized = [[{"blob_hex": cell.hex()} if isinstance(cell, bytes) else cell
                               for cell in row] for row in cells]
                rows[name] = sorted(normalized, key=canonical)
        return {
            "application_id": db.execute("PRAGMA application_id").fetchone()[0],
            "version": db.execute("SELECT cafleet_version FROM cafleet_database WHERE singleton_id=1").fetchone()[0],
            "schema_sha256": digest(canonical(schema)),
            "rows_sha256": digest(canonical(rows)),
        }


def explicit(path, *argv):
    return ["--database-url", f"sqlite:///{path}", *argv]


def setup(binary, home, argv):
    reply = run(binary, home, [*argv, "setup", "--coding-agent", "codex"])
    require(reply["status"] == 0, f"setup failed: {decoded(reply, 'stderr')}")


def seed_members(path):
    with sql(path) as db:
        db.execute("PRAGMA foreign_keys=ON")
        db.execute("BEGIN IMMEDIATE")
        db.execute("INSERT INTO fleets(fleet_id,name,created_at) VALUES(1,'evidence',?)", (STAMP,))
        for member, name in [(1, "Director"), (2, "Worker")]:
            db.execute("INSERT INTO members(member_id,fleet_id,name,description,status,registered_at) "
                       "VALUES(?,1,?,'release evidence','active',?)", (member, name, STAMP))
        db.execute("UPDATE fleets SET director_member_id=1 WHERE fleet_id=1")
        db.execute("COMMIT")


def seed_message(binary, home, path, selection):
    seed_members(path)
    reply = run(binary, home, [*selection, "message", "send", "--from-member-id", "1",
                              "--to-member-id", "1", "release fixture", "--json"])
    require(reply["status"] == 0, f"published command could not populate fixture: {decoded(reply, 'stderr')}")
    with sql(path) as db:
        row = db.execute("SELECT message_id, text FROM messages").fetchall()
        require(row == [(1, "release fixture")], f"unexpected seeded message: {row}")


def process_identity():
    pid = os.getpid()
    libc = ctypes.CDLL(None, use_errno=True)
    mib = (ctypes.c_int * 4)(1, 14, 1, pid)
    payload = ctypes.create_string_buffer(648)
    length = ctypes.c_size_t(len(payload))
    if libc.sysctl(mib, 4, payload, ctypes.byref(length), None, 0) != 0:
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code))
    require(length.value == len(payload) and struct.unpack_from("=i", payload, 40)[0] == pid,
            "unexpected native Darwin process information")
    seconds, micros = struct.unpack_from("=qq", payload)
    return pid, f"{seconds}:{micros}"


def seed_director(path):
    pid, birth = process_identity()
    metadata = path.stat()
    with sql(path) as db:
        instance, = db.execute("SELECT instance_id FROM runtime_database_identity WHERE singleton_id=1").fetchone()
        identity = {"canonical_path": str(path.resolve()), "device": metadata.st_dev,
                    "inode": metadata.st_ino, "instance_id": instance}
        db.execute("PRAGMA foreign_keys=ON")
        db.execute("INSERT INTO member_placements VALUES(1,'evidence','@1','evidence',0,'left','%0',"
                   "'tmux','/tmp/cafleet-evidence-tmux','codex',?)", (STAMP,))
        db.execute("INSERT INTO director_sessions(session_id,runner_pid,runner_started_at,executable_identity,"
                   "native_pid,native_started_at,database_identity,coding_agent,mux_backend,mux_server,"
                   "mux_session,mux_window_id,mux_pane_id,fleet_id) "
                   "VALUES('proof',?,?,'{}',?,?,?,'codex','tmux','/tmp/cafleet-evidence-tmux',"
                   "'evidence','@1','%0',1)", (pid, birth, pid, birth, canonical(identity).decode()))
    return {"database_identity": identity, "session_id": "proof", "runner_pid": pid,
            "runner_start_identity": birth, "native_pid": pid, "native_start_identity": birth,
            "fleet_id": 1, "director_id": 1}


def read_exact(stream, size):
    result = bytearray()
    while len(result) < size:
        received = stream.recv(size - len(result))
        require(received, "truncated Director status frame")
        result.extend(received)
    return bytes(result)


def serve_probe(listener, identity, state, reason):
    peer, _ = listener.accept()
    with peer:
        peer.settimeout(5)
        prefix = read_exact(peer, 4)
        size, = struct.unpack(">I", prefix)
        require(0 < size <= 8192, "invalid Director status frame size")
        body = read_exact(peer, size)
        expected = {"op": "message_delivery_status", "identity": identity}
        require(json.loads(body) == expected, "unexpected Director status request")
        response = canonical({**expected, "delivery_state": state, "reason": reason, "message_id": 1})
        wire = struct.pack(">I", len(response)) + response
        peer.sendall(wire)
        peer.shutdown(socket.SHUT_WR)
        require(peer.recv(1) == b"", "candidate sent more than one Director status request")
    return {"request_hex": (prefix + body).hex(), "reply_hex": wire.hex()}


def doctor_probe(candidate, home, argv, identity, state, reason):
    database = identity["database_identity"]
    namespace = base64.b32encode(hashlib.sha256(canonical(database)).digest()).decode().lower()[:26]
    root = Path(database["canonical_path"]).parent / ".cafleet-runs"
    directory = root / namespace
    root.mkdir(mode=0o700, exist_ok=True)
    directory.mkdir(mode=0o700, exist_ok=True)
    manifest = directory / "identity.json"
    manifest.write_bytes(canonical(database))
    manifest.chmod(0o600)
    endpoint = directory / "d-1.sock"
    with socket.socket(socket.AF_UNIX) as listener, ThreadPoolExecutor(max_workers=1) as pool:
        listener.bind(str(endpoint))
        endpoint.chmod(0o600)
        listener.listen(1)
        listener.settimeout(8)
        pending = pool.submit(serve_probe, listener, identity, state, reason)
        try:
            reply = run(candidate, home, argv)
            probe = pending.result()
            listener.setblocking(False)
            try:
                extra, _ = listener.accept()
            except BlockingIOError:
                pass
            else:
                extra.close()
                raise RuntimeError("candidate opened an extra Director status connection")
        finally:
            endpoint.unlink()
    report = doctor_rows(reply)
    delivery = report["fleet.1.director.delivery"]
    require(delivery["status"] == "warn" and f"reason={reason}" in delivery["detail"]
            and "source=live" in delivery["detail"], f"unexpected live Director report: {delivery}")
    return reply, probe


def doctor_rows(reply):
    report = json.loads(decoded(reply, "stdout"))
    rows = {row["name"]: row for row in report}
    require(len(rows) == len(report), "duplicate doctor checks")
    return rows


def observation(id_, path, argv, reply, before, after, *, prior=None, probe=None, phases=()):
    return {"id": id_, "prior": prior, "db_path": str(path), "argv": argv, "reply": reply,
            "before": before, "after": after, "probe": probe, "phases": list(phases)}


def prior_observations(candidate, prior, root, home, identity):
    path = root / "prior.db"
    selection = explicit(path)
    setup(prior, home, selection)
    seed_message(prior, home, path, selection)
    before = snapshot(path)
    require(before["version"] == identity["version"], "prior fixture version row differs")
    diagnostic = f"database format is incompatible at '{path}'; choose an empty database path and run 'cafleet setup'."
    cases = [
        ("priorReleaseGuard", ["fleet", "list", "--json"]),
        ("priorReleaseDoctor", ["doctor", "--json"]),
        ("priorReleaseSetup", ["setup", "--coding-agent", "codex"]),
    ]
    for id_, command in cases:
        argv = [*selection, *command]
        reply = run(candidate, home, argv)
        after = snapshot(path)
        require(before == after and reply["status"] == 1, f"{id_}: changed prior database or exit status")
        if id_ == "priorReleaseDoctor":
            require(doctor_rows(reply)["database"] == {"name": "database", "status": "error", "detail": diagnostic}
                    and decoded(reply, "stderr") == "Error: doctor found errors\n", "prior doctor verdict differs")
        else:
            require(reply["stdout_hex"] == "" and decoded(reply, "stderr") == f"Error: {diagnostic}\n",
                    f"{id_}: incompatible database diagnostic differs")
        yield observation(id_, path, argv, reply, before, after, prior=identity)


def native_observation(candidate, home, version):
    setup(candidate, home, [])
    path = home / ".local" / "share" / "cafleet" / f"cafleet_{version}.db"
    require(path.is_file(), "candidate did not initialize the native default database")
    seed_message(candidate, home, path, [])
    identity = seed_director(path)
    before = snapshot(path)
    phases = []

    def record(kind, conn, code=0, rows=0):
        phases.append({"kind": kind, "ordinal": len(phases), "autocommit": not conn.in_transaction,
                       "sqlite_code": code, "rows": rows})

    with sql(path) as reader, sql(path) as writer:
        require(writer.execute("PRAGMA journal_mode=DELETE").fetchone() == ("delete",),
                "native probe requires a rollback journal")
        reader.execute("BEGIN")
        require(reader.execute("SELECT text FROM messages WHERE message_id=1").fetchone() == ("release fixture",),
                "reader did not acquire the fixture read snapshot")
        record("reader_locked", reader)
        writer.execute("BEGIN IMMEDIATE")
        record("writer_begin", writer)
        update = "UPDATE messages SET text='contended fixture committed' WHERE message_id=1"
        record("writer_update", writer, rows=writer.execute(update).rowcount)
        argv = ["doctor", "--json"]
        require(reader.in_transaction and writer.in_transaction, "probe requires both SQLite transactions")
        reply, probe = doctor_probe(candidate, home, argv, identity, "held", "accounting_pending")
        database = doctor_rows(reply)["database"]
        require(database["status"] == "ok" and database["detail"] == f"cafleet {version} at {path}",
                "doctor resolved a different default database")
        try:
            writer.execute("COMMIT")
        except sqlite3.OperationalError as error:
            require(error.sqlite_errorcode == sqlite3.SQLITE_BUSY, f"unexpected commit failure: {error}")
            record("commit_busy", writer, code=error.sqlite_errorcode)
        else:
            raise RuntimeError("reader did not block the writer's commit")
        writer.execute("ROLLBACK")
        record("rollback", writer)
        reader.execute("COMMIT")
        record("reader_unlocked", reader)
        writer.execute("BEGIN IMMEDIATE")
        record("retry_begin", writer)
        record("retry_update", writer, rows=writer.execute(update).rowcount)
        writer.execute("COMMIT")
        record("committed", writer)
    with sql(path) as independent:
        require(independent.execute("SELECT text FROM messages WHERE message_id=1").fetchone()
                == ("contended fixture committed",), "retry did not persist the updated row")
    return observation("defaultMacOSContendedDatabase", path, argv, reply, before, snapshot(path),
                       probe=probe, phases=phases)


def new_observations(candidate, root, home):
    path = root / "current.db"
    selection = explicit(path)
    setup(candidate, home, selection)
    seed_message(candidate, home, path, selection)
    identity = seed_director(path)
    for id_, state, reason in [("newReleaseAcceptsAccountingPending", "held", "accounting_pending"),
                              ("newReleaseAcceptsFenced", "unavailable", "fenced")]:
        with sql(path) as db:
            count = db.execute("UPDATE director_sessions SET observed_at=?, delivery_state=?, reason=?, message_id=1 "
                               "WHERE fleet_id=1", (STAMP, state, reason)).rowcount
            require(count == 1, "expected one persisted Director delivery sample")
        before = snapshot(path)
        argv = [*selection, "doctor", "--json"]
        reply, probe = doctor_probe(candidate, home, argv, identity, state, reason)
        after = snapshot(path)
        require(doctor_rows(reply)["database"]["status"] == "ok" and before == after,
                f"{id_}: candidate did not recognize its own database or changed its rows")
        yield observation(id_, path, argv, reply, before, after, probe=probe)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for option in ["candidate", "prior-archive", "output", "expected-output"]:
        parser.add_argument(f"--{option}", type=Path, required=True)
    for option in ["candidate-version", "candidate-sha256", "prior-tag", "prior-target",
                   "prior-archive-sha256", "prior-sha256"]:
        parser.add_argument(f"--{option}", required=True)
    args = parser.parse_args()
    require(platform.system() == "Darwin" and platform.machine() == "arm64", "requires native arm64 macOS")
    require(args.prior_target == "aarch64-apple-darwin", "prior release target differs")
    prior_version = args.prior_tag.removeprefix("v")
    require(stable_version(prior_version) < stable_version(args.candidate_version),
            "prior release must precede the candidate")
    require(sys.version_info >= (3, 11) and sqlite3.sqlite_version_info >= (3, 35, 0),
            "requires Python 3.11 and SQLite 3.35 or newer")
    candidate_identity = {"version": args.candidate_version, "sha256": args.candidate_sha256}
    prior_identity = {"version": prior_version, "tag": args.prior_tag, "target": args.prior_target,
                      "archive_sha256": args.prior_archive_sha256, "sha256": args.prior_sha256}
    producer = {"os": "darwin", "arch": "arm64"}
    candidate = args.candidate.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="cfe-", dir="/tmp") as scratch:
        root = Path(scratch).resolve()
        prior = root / "prior"
        prior_home = root / "p"
        candidate_home = root / "c"
        for home in [prior_home, candidate_home]:
            home.mkdir(mode=0o700)
        require(digest(candidate.read_bytes()) == args.candidate_sha256, "candidate digest differs")
        install_prior(args.prior_archive, prior, prior_identity)
        check_version(candidate, candidate_home, candidate_identity)
        check_version(prior, prior_home, prior_identity)
        records = [*prior_observations(candidate, prior, root, prior_home, prior_identity),
                   native_observation(candidate, candidate_home, args.candidate_version),
                   *new_observations(candidate, root, candidate_home)]
    args.output.write_bytes(b"".join(canonical({**row, "platform": producer, "candidate": candidate_identity})
                                    + b"\n" for row in records))
    args.expected_output.write_bytes(canonical({"platform": producer, "candidate": candidate_identity,
                                                "prior": prior_identity}) + b"\n")
    print(f"Collected {len(records)} native and prior-release observations")


if __name__ == "__main__":
    main()
