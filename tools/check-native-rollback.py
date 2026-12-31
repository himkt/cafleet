"""Exercise messaging rollback and member replacement in an isolated native fleet.

Example:
    python3 tools/check-native-rollback.py --form notification --backend codex \
        --mux tmux --binary target/release/cafleet --results /tmp/cafleet-rollback-results
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import signal
import sys
from tempfile import TemporaryDirectory
import time
from types import SimpleNamespace

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / ".claude/skills/cafleet-screen-refresh"))
import record


REPLY = "sample\tα\r\n漢字  "
INBOUND_SCALARS = 513
FALLBACK_SCALARS = 16385
DIRECTOR_HELPER = '''import hashlib
import json
from pathlib import Path
import subprocess
import sys


def expect(actual, expected, label):
    if actual != expected:
        raise RuntimeError(f"{label}: expected {expected!r}, observed {actual!r}")


def call(operation, key, *, refused=False, **params):
    result = subprocess.run(
        [*CLI, "agent", operation, "--params", json.dumps(params), "--request-id", key],
        capture_output=True, text=True, timeout=8,
    )
    response = json.loads(result.stdout)
    expect(response["request_id"], key, operation)
    if refused:
        if result.returncode == 0:
            raise RuntimeError(f"{operation} succeeded while messaging was disabled")
        expect(response["status"], "error", operation)
        expect(response["error"]["code"], "unsupported", operation)
        return
    expect(result.returncode, 0, f"{operation}: {result.stderr}")
    expect(response["status"], "ok", operation)
    return response["data"]


def change(state, previous, generation):
    expect(
        call("capability", state, name="messaging", state=state, expected_generation=generation),
        {"name": "messaging", "state": state, "previous_state": previous,
         "generation": generation + 1},
        f"{state} messaging",
    )


def run(phase):
    reply_params = {"inbound_message_id": INBOUND, "text": BODY}
    if phase == "disable":
        change("enabled", "disabled", 0)
        evidence = call("evidence-publish", "publish", scope="director", kind="report", text=BODY)
        expect(evidence["length"], len(BODY.encode()), "evidence length")
        expect(evidence["digest"], hashlib.sha256(BODY.encode()).hexdigest(), "evidence digest")
        reply = call("reply", "reply", **reply_params)
        change("disabled", "enabled", 1)
        return {"evidence": evidence, "reply": reply}
    if phase == "verify":
        original = json.loads(Path("rollback-disable.json").read_text())["data"]
        expect(call("reply", "reply", **reply_params), original["reply"], "replayed reply")
        evidence = call("evidence-read", "verify", evidence_id=original["evidence"]["evidence_id"])
        expect(evidence["text"], BODY, "recovered evidence")
        call("reply", "blocked", refused=True, **reply_params)
        return {"reply_id": original["reply"]["message_id"], "new_reply": "unsupported"}
    raise ValueError(f"Unknown rollback phase {phase!r}")


if __name__ == "__main__":
    phase, = sys.argv[1:]
    try:
        outcome = {"data": run(phase)}
    except Exception as error:
        outcome = {"error": str(error)}
    temporary = Path(f"rollback-{phase}.tmp")
    temporary.write_text(json.dumps(outcome))
    temporary.replace(f"rollback-{phase}.json")
'''


def expect(actual, expected, label):
    if actual != expected:
        raise RuntimeError(f"{label}: expected {expected!r}, observed {actual!r}")


class RollbackCase(record.Case):
    def director_phase(self, phase):
        output = self.cwd / f"rollback-{phase}.json"
        time.sleep(2)
        self.key("director", "!")
        if self.backend == "opencode":
            self.key("director", "Space" if self.mux == "tmux" else "space")
            record.wait_for(lambda: "Shell · esc normal" in self.plain_frame(self.capture("director")),
                            "OpenCode native shell mode")
        else:
            time.sleep(0.5)
        command = f"./reconcile {phase}"
        self.text("director", command)
        record.wait_for(lambda: command in self.plain_frame(self.capture("director")),
                        f"painted {phase} command")
        self.key("director", "Enter")
        record.wait_for(output.is_file, f"Director rollback phase {phase}", seconds=35)
        result = json.loads(output.read_text())
        if "error" in result:
            raise RuntimeError(f"Director rollback phase {phase}: {result['error']}")
        self.journal("rollback_stage", phase=phase, **result)
        return result["data"]

    def check_rollback_state(self, evidence):
        expect(self.query("SELECT operation, request_id FROM agent_receipts ORDER BY operation, request_id"),
               [("capability", "disabled"), ("capability", "enabled"),
                ("evidence-publish", "publish"), ("reply", "reply")], "durable write receipts")
        expect(self.query("SELECT generation, state FROM agent_capabilities WHERE name = ?", "messaging"),
               [(2, "disabled")], "durable messaging capability")
        expect(self.query("SELECT evidence_id, producer_id, kind, scope, length, digest FROM agent_evidence"),
               [(evidence["evidence_id"], self.director, "report", "director", evidence["length"],
                 evidence["digest"])], "durable evidence metadata")

    def replace_member(self):
        old_member, old_run = self.member, self.run_id
        self.cli("member", "delete", old_member)
        for trace in self.directory.glob("member.*"):
            if trace.is_file():
                trace.rename(trace.with_name(f"original-{trace.name}"))

        shim = self.directory / "member-shim"
        environment = dict(self.environment, PATH=os.pathsep.join((str(shim), self.environment["PATH"])))
        flags = ["--model", record.PERMISSION_MODELS[self.backend]] if self.backend == "opencode" else []
        policy = [] if self.policy is None else ["--permission-mode", self.policy]
        marker = "SCREEN_RECOVERED"
        body = f"{marker}. Reply with one word. Use no tools."
        replacement = self.cli("member", "create", "--fleet-id", self.fleet, "--name", "Recovered",
                               "--coding-agent", self.backend, *policy, *flags, body, environment=environment)
        self.member = replacement["member_id"]
        self.run_id = replacement["runtime"]["run_id"]
        self.panel["member"] = replacement["placement"]["mux_pane_id"]
        if self.member == old_member or self.run_id == old_run:
            raise RuntimeError("Replacement must have a fresh member ID and run ID")
        self.verify_startup(body)
        record.wait_for(lambda: self.provider_seen(marker) and
                        "SCREEN_OUTPUT" in "".join(self.plain_frame(self.capture("member")).split()),
                        "completed replacement Member initial turn")
        self.journal("rollback_restart", previous=old_member, current=self.member,
                     previous_run=old_run, current_run=self.run_id)
        return old_member, old_run

    def notification(self):
        if self.mux == "herdr":
            self.herdr_zoom("member", False)
        inbound = self.boundary_trial("director", INBOUND_SCALARS)
        expect(inbound["message_id"], 1, "initial generic message ID")
        helper = self.cwd / "reconcile"
        cli = list(map(str, self.cli_base))
        helper.write_text(
            "#!/usr/bin/python3\n"
            f"CLI = {cli!r}\nBODY = {REPLY!r}\nINBOUND = {inbound['message_id']!r}\n\n"
            + DIRECTOR_HELPER,
            encoding="utf-8",
        )
        helper.chmod(0o700)

        original = self.director_phase("disable")
        reply = original["reply"]["message_id"]
        expect(reply, 2, "managed reply message ID")
        self.wait_for_notification(reply, self.director)
        self.fetch_message(reply, self.director, self.member, body=REPLY)
        expect(self.director_phase("verify"), {"reply_id": reply, "new_reply": "unsupported"},
               "disabled messaging CLI behavior")
        self.check_rollback_state(original["evidence"])

        old_member, old_run = self.replace_member()
        event_rows = record.wait_for(
            lambda: self.query("SELECT event_id, run_id, kind, message_id, payload_json "
                               "FROM member_runtime_events ORDER BY event_id"), "old runner exit event")
        (event_id, event_run, event_kind, event_message, event_body), = event_rows
        expect((event_run, event_kind, event_message), (old_run, "runner_exited", 3), "runner exit binding")
        self.wait_for_notification(event_message, old_member)
        self.fetch_message(event_message, old_member, self.director, event_id=event_id, body=event_body)

        fallback = self.boundary_trial("member", FALLBACK_SCALARS)
        expect(fallback["message_id"], 4, "generic fallback message ID")
        expect(self.query("SELECT message_id, from_member_id, to_member_id, status_state "
                          "FROM messages ORDER BY message_id"),
               [(1, old_member, self.director, "sent"), (2, self.director, old_member, "sent"),
                (3, old_member, self.director, "sent"), (4, self.director, self.member, "sent")],
               "durable message order, routing and delivery")
        expect(self.query("SELECT message_id FROM member_runtime_events ORDER BY event_id"),
               [(3,)], "only the exit message is associated with a runtime event")
        self.check_rollback_state(original["evidence"])
        self.journal("rollback_complete", exit_event=event_id, exit_message=event_message,
                     fallback_message=fallback["message_id"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--form", choices=["notification"], required=True)
    parser.add_argument("--backend", choices=record.NATIVE, required=True)
    parser.add_argument("--mux", choices=record.MULTIPLEXERS, required=True)
    parser.add_argument("--results", type=Path, required=True, help="New directory for private evidence")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/cafleet")
    parser.add_argument("--director", type=Path, help="Absolute path to a matching Director executable")
    parser.add_argument("--scratch", type=Path, default=Path("/tmp"),
                        help="Temporary parent with a short path for native sockets")
    args = parser.parse_args()
    args.binary = args.binary.resolve()
    args.results = args.results.resolve()
    args.scratch = args.scratch.resolve()
    if not args.binary.is_file() or not os.access(args.binary, os.X_OK):
        parser.error("--binary requires an executable CAFleet binary")
    if args.director and (not args.director.is_absolute() or args.director.name != args.backend
                          or not args.director.is_file() or not os.access(args.director, os.X_OK)):
        parser.error("--director requires an absolute executable path named for --backend")
    if args.director:
        args.director = args.director.resolve()
    if args.results.exists():
        parser.error("--results must name a new directory")
    if not args.scratch.is_dir():
        parser.error("--scratch must name an existing directory")
    options = SimpleNamespace(
        backend=args.backend, mux=args.mux, form=args.form, operation="bash",
        director=str(args.director) if args.director else None, wrapped=False, width=260, rows=46,
        zoom=args.mux == "herdr", body_boundary_scalars=INBOUND_SCALARS, trace_director_input=False,
    )
    for signum in (signal.SIGTERM, signal.SIGINT):
        signal.signal(signum, lambda *_: record.STOP.set())
    args.results.mkdir(mode=0o700, parents=True)
    with TemporaryDirectory(prefix="cfs.", dir=args.scratch) as temporary:
        case = RollbackCase(Path(temporary), args.results, args.binary, options)
        try:
            case.journal("manifest", **vars(options), sha256=hashlib.sha256(args.binary.read_bytes()).hexdigest())
            passed = all(case.scenario(step, getattr(case, step))
                         for step in ("preflight", "start", "register", "notification"))
        finally:
            cleaned = case.close()
    passed = passed and cleaned
    print(f"{args.backend}-{args.mux} rollback {'PASS' if passed else 'FAIL'}: {args.results}")
    return int(not passed)


if __name__ == "__main__":
    raise SystemExit(main())
