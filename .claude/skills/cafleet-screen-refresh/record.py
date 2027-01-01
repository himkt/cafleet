import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, redirect_stderr
import fcntl
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import select
from shlex import join, split
import shutil
import signal
import socket
import sqlite3
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory
import termios
import threading
import time
import traceback
from types import SimpleNamespace

sys.dont_write_bytecode = True
from provider import serve

NATIVE = {
    "claude": (["--permission-mode", "default", "--prompt-suggestions", "false"], "default"),
    "codex": (["--no-daemon", "--sandbox", "workspace-write", "--ask-for-approval", "on-request"], "on-request"),
    "opencode": (["mini", "--standalone", "--model", "opencode-go/gpt-6-luna"], "cafleet-ask"),
}
MULTIPLEXERS = ("tmux", "herdr")
STOP = threading.Event()
PERMISSION_FORM = "permission-argv"
PERMISSION_PROMPT_MARKER = "SCREEN_READY_PERMISSION_ARGV"
PERMISSION_MODELS = {
    "claude": "sonnet",
    "codex": "gpt-6-luna",
    "opencode": "opencode-go/gpt-6-luna",
}
PERMISSION_PREFIX = {"claude": [], "codex": ["--no-daemon"], "opencode": ["mini", "--standalone"]}
OMITTED_PERMISSION_MODE = {"claude": "auto", "codex": "approve-for-me", "opencode": "cafleet-ask"}
PERMISSION_MODES = {
    "claude": ("default", "manual", "dontAsk", "acceptEdits", "auto", "bypassPermissions", "plan"),
    "codex": ("on-request", "never", "approve-for-me"),
    "opencode": ("cafleet", "cafleet-ask"),
}
PERMISSION_MEMBER_NAME = "ScreenPermissionArgvProbe"
PERMISSION_SUFFIX = {
    "claude": (["--prompt-suggestions", "false", "--allowedTools", "Bash(cafleet message *)",
                "--name", PERMISSION_MEMBER_NAME], []),
    "codex": ([], ["--config=model_reasoning_effort=medium"]),
    "opencode": ([], ["--prompt"]),
}


def executable(name):
    path = shutil.which(name)
    if not path:
        raise RuntimeError(f"Missing executable: {name}")
    return Path(path).absolute()


class RejectingProxy(BaseHTTPRequestHandler):
    def reject(self):
        self.send_error(403, "The offline probe denies non-loopback requests")

    do_CONNECT = do_GET = do_POST = do_HEAD = do_PUT = do_DELETE = do_OPTIONS = do_PATCH = reject

    def log_message(self, *_):
        pass


def redact(value):
    if isinstance(value, dict):
        return {key: ("[redacted]" if key == "request_token" and item is not None else redact(item))
                for key, item in value.items()}
    if isinstance(value, list):
        result = [redact(item) for item in value]
        if "--request-token" in result:
            result[result.index("--request-token") + 1] = "[redacted]"
        return result
    if isinstance(value, str):
        return re.sub(r'("request_token"\s*:\s*)"[^"]*"', r'\1"[redacted]"', value)
    return value


def wait_for(predicate, description, seconds=20):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if STOP.is_set():
            raise RuntimeError("Probe run interrupted")
        value = predicate()
        if value:
            return value
        time.sleep(0.15)
    raise RuntimeError(f"Timed out waiting for {description}")


def user_items(content, begins_with=None):
    for item in content if isinstance(content, list) else []:
        if not isinstance(item, dict) or item.get("role") != "user":
            continue
        message = item.get("content")
        if isinstance(message, str):
            parts = [message]
        elif isinstance(message, list):
            parts = [part.get("text", "") for part in message if
                     isinstance(part, dict) and part.get("type") in {"text", "input_text"}]
        else:
            continue
        if begins_with is None:
            yield "\n".join(parts)
        else:
            yield from (part for part in parts if part.startswith(begins_with))


class Case:
    def __init__(self, directory, evidence, binary, options):
        backend, mux = options.backend, options.mux
        self.options = options
        self.directory, self.evidence, self.backend, self.mux = directory, evidence, backend, mux
        self.agent = executable(backend)
        self.frontend = Path(options.director) if options.director else self.agent
        self.native_args, self.policy = NATIVE[backend]
        if options.form in ("auto-ask", "auto-unavailable"):
            self.policy = "auto"
        if backend == "codex":
            self.native_args = [
                *self.native_args, "-c",
                "sandbox_workspace_write.writable_roots=" + json.dumps([str(directory)]),
            ]
        self.native_mux = executable(mux)
        self.panel = {}
        self.fleet = None
        self.server_pid = None
        self.mux_started = False
        self.db = directory / "db"
        self.url = "sqlite:///" + str(self.db)
        self.environment = self.configure(binary)
        self.rejecting_proxy = None
        self.proxy_thread = None
        self.width, self.rows, self.zoom = options.width, options.rows, options.zoom
        self.mux_base = ([str(self.native_mux), "-S", str(directory / "mux.sock"), "-f", "/dev/null"]
                         if mux == "tmux" else
                         [str(self.native_mux), "--session", directory.name])
        self.provider = None
        self.provider_thread = None
        self.herdr_client = None
        self.herdr_client_thread = None
        self.herdr_master = None
        self.records = threading.Lock()

    def configure(self, binary):
        folders = {name: self.directory / name for name in
                   ("home", "work", "bin", "temp", "config", "data", "state", "cache", "run",
                    "claude", "codex", "opencode")}
        for folder in folders.values():
            folder.mkdir(mode=0o700)
        self.cwd = folders["work"]
        self.binary = folders["bin"] / "cafleet"
        shutil.copy2(binary, self.binary)
        self.cli_base = [str(self.binary), "--database-url", self.url]
        path = [folders["bin"], self.frontend.parent, self.native_mux.parent,
                Path("/usr/bin"), Path("/bin"), Path("/usr/sbin"), Path("/sbin")]
        return dict(
            PATH=os.pathsep.join(map(str, path)), HOME=str(folders["home"]), SHELL="/bin/sh",
            TERM="xterm-256color", LANG="en_US.UTF-8", TMPDIR=str(folders["temp"]),
            XDG_CONFIG_HOME=str(folders["config"]), XDG_DATA_HOME=str(folders["data"]),
            XDG_STATE_HOME=str(folders["state"]), XDG_CACHE_HOME=str(folders["cache"]),
            XDG_RUNTIME_DIR=str(folders["run"]), CLAUDE_CONFIG_DIR=str(folders["claude"]),
            CLAUDE_CODE_TMPDIR=str(folders["temp"]),
            CODEX_HOME=str(folders["codex"]), OPENCODE_CONFIG_DIR=str(folders["opencode"]),
            OPENCODE_DISABLE_AUTOUPDATE="true", OPENCODE_DISABLE_MODELS_FETCH="true",
            DISABLE_AUTOUPDATER="1", DISABLE_TELEMETRY="1", DISABLE_ERROR_REPORTING="1",
            GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null",
            PYTHONDONTWRITEBYTECODE="1",
            ANTHROPIC_API_KEY="screen-local-only", OPENAI_API_KEY="screen-local-only",
            OPENCODE_GO_API_KEY="screen-local-only", SCREEN_API_KEY="screen-local-only",
        )

    def journal(self, step, **fields):
        line = json.dumps(dict(step=step, epoch_ns=time.time_ns(), monotonic_ns=time.monotonic_ns(),
                               **fields), ensure_ascii=False)
        with self.records:
            with (self.evidence / "journal.jsonl").open("a") as stream:
                stream.write(line + "\n")

    def command(self, argv, timeout=20, check=True, environment=None):
        arguments = list(map(str, argv))
        try:
            result = subprocess.run(arguments,
                                    env=self.environment if environment is None else environment,
                                    cwd=self.cwd, capture_output=True, text=True, timeout=timeout)
        except subprocess.TimeoutExpired:
            raise RuntimeError(f"Timed out after {timeout}s running {join(redact(arguments))}") from None
        metadata = redact(dict(argv=arguments, status=result.returncode,
                               stdout=result.stdout, stderr=result.stderr))
        self.journal("command", **metadata)
        if check and result.returncode:
            raise RuntimeError(f"{join(metadata['argv'])}: {metadata['stderr'].strip()}")
        return result

    def cli(self, *args, check=True, output=True, environment=None):
        result = self.command(self.cli_base + list(args) + (["--json"] if output else []),
                              timeout=70, check=check, environment=environment)
        return json.loads(result.stdout) if output and result.stdout else result

    def mux_call(self, *args, check=True):
        return self.command(self.mux_base + list(args), check=check).stdout

    def operation_target(self, marker):
        operation = self.options.operation
        if self.options.form == "external":
            return operation, str(self.directory / (marker + ".executed"))
        if operation == "bash":
            if self.options.wrapped:
                marker += "_long_relative_target" * 4
            return operation, marker + ".executed"
        if operation == "read-outside":
            return operation, str(Path(self.environment["HOME"]) / (marker + ".txt"))
        return operation, marker + ".txt"

    def provision_target(self, marker):
        operation, filename = self.operation_target(marker)
        target = self.cwd / filename
        if operation in ("read", "read-outside"):
            target.write_text("SCREEN_READ_EFFECT\n")
        elif operation == "edit":
            target.write_text("SCREEN_EDIT_BEFORE\n")
        return operation, target

    def provider_config(self):
        observe = self.observe_lookup if self.options.form == "lookup" else None
        self.provider = serve(self.cwd, self.journal, self.operation_target, observe)
        self.provider_thread = threading.Thread(target=self.provider.serve_forever, daemon=True)
        self.provider_thread.start()
        origin = f"http://127.0.0.1:{self.provider.server_port}"
        self.environment["ANTHROPIC_BASE_URL"] = origin
        self.environment["OPENAI_BASE_URL"] = origin + "/v1"
        self.command(["/usr/bin/curl", "--silent", "--show-error", "--fail",
                      "--max-time", "3", origin + "/health"])
        claude = Path(self.environment["CLAUDE_CONFIG_DIR"])
        codex = Path(self.environment["CODEX_HOME"])
        opencode = Path(self.environment["OPENCODE_CONFIG_DIR"])
        settings = dict(hasCompletedOnboarding=True, theme="dark", numStartups=2,
                        customApiKeyResponses=dict(approved=["screen-local-only"], rejected=[]),
                        projects={str(self.cwd): dict(hasTrustDialogAccepted=True)})
        if self.policy == "auto":
            settings["hasSeenAutoModeEntryWarning"] = True
        for path in (Path(self.environment["HOME"]) / ".claude.json", claude / ".claude.json"):
            path.write_text(json.dumps(settings))
        if self.options.form in ("ask", "auto-ask", "read"):
            tool_name = "Read" if self.options.form == "read" else "Bash"
            (claude / "settings.json").write_text(json.dumps(dict(permissions=dict(ask=[tool_name]))))
        if self.options.form == "no-tip":
            (claude / "settings.json").write_text(json.dumps(dict(permissions=dict(disableAutoMode="disable"))))
        if self.backend == "codex" and self.options.form != "lookup":
            (codex / "hooks.json").write_text('{"hooks":{}}')
        (codex / "config.toml").write_text(
            'model = "gpt-6-luna"\nmodel_provider = "screen"\n'
            'approval_policy = "on-request"\napprovals_reviewer = "user"\nsandbox_mode = "read-only"\n'
            'cli_auth_credentials_store = "file"\nmcp_oauth_credentials_store = "file"\n'
            '[model_providers.screen]\nname = "SCREEN"\nwire_api = "responses"\n'
            f'base_url = "{origin}/v1"\nenv_key = "SCREEN_API_KEY"\n'
            f'[projects."{self.cwd}"]\ntrust_level = "trusted"\n')
        (opencode / "opencode.json").write_text(json.dumps(dict(
            provider={"opencode-go": dict(options=dict(baseURL=origin + "/v1", apiKey="screen-local-only"),
                                          models={"gpt-6-luna": dict(name="SCREEN")})},
            enabled_providers=["opencode-go"], model="opencode-go/gpt-6-luna", autoupdate=False,
        )))
        self.journal("configuration", policy=self.policy, native=str(self.agent),
                     native_args=self.native_args, provider=origin, db=self.url, cwd=str(self.cwd))

    def preflight(self):
        self.rejecting_proxy = ThreadingHTTPServer(("127.0.0.1", 0), RejectingProxy)
        self.proxy_thread = threading.Thread(target=self.rejecting_proxy.serve_forever, daemon=True)
        self.proxy_thread.start()
        proxy = f"http://127.0.0.1:{self.rejecting_proxy.server_port}"
        for key in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"):
            self.environment[key] = self.environment[key.lower()] = proxy
        no_proxy = "127.0.0.1,localhost,::1"
        self.environment["NO_PROXY"] = self.environment["no_proxy"] = no_proxy
        with socket.create_connection(self.rejecting_proxy.server_address, timeout=2) as client:
            client.sendall(b"CONNECT probe.invalid:443 HTTP/1.0\r\n\r\n")
            with client.makefile("rb") as response:
                status = response.readline().rstrip()
            if status.split()[1:2] != [b"403"]:
                raise RuntimeError(f"Proxy produced an unexpected test response: {status!r}")
        self.journal("isolation", mode="host-proxy", proxy=proxy, no_proxy=no_proxy)
        result = self.command(["/bin/ps", "-o", "ppid=", "-p", str(os.getpid())])
        if not result.stdout.strip():
            raise RuntimeError("Preflight /bin/ps returned no process ancestry")

    def start(self):
        self.provider_config()
        version = self.command([self.agent, "--version"]).stdout.strip()
        self.versions = dict(
            native=version, director=self.command([self.frontend, "--version"]).stdout.strip(),
            binary=self.command([self.binary, "--version"]).stdout.strip(),
            mux=self.command([self.native_mux, "-V" if self.mux == "tmux" else "--version"]).stdout.strip())
        self.journal("versions", **self.versions)
        self.cli("setup", "--coding-agent", self.backend, output=False)
        checks = self.cli("doctor", check=False)
        version_row, = [row for row in checks if row["name"] == self.backend + ".version"]
        self.journal("director_version", **version_row)
        native = self.cli_base + ["launch", "--", str(self.frontend), *self.native_args]
        if self.options.trace_director_input:
            trace = self.directory / "director.programmatic.input"
            native = ["/usr/bin/env", f"CAFLEET_SCREEN_DIRECTOR_PROGRAMMATIC_INPUT={trace}", *native]
        if self.mux == "tmux":
            self.panel["director"] = self.mux_call(
                "new-session", "-d", "-x", str(self.width), "-y", str(self.rows), "-P", "-F", "#{pane_id}",
                "-s", "screen", join(native)).strip()
            self.mux_started = True
        else:
            launcher = (
                "import subprocess, sys\n"
                "with open(sys.argv[1], 'w') as log:\n"
                "    child = subprocess.Popen(sys.argv[2:], stdin=subprocess.DEVNULL,\n"
                "                             stdout=log, stderr=log, start_new_session=True)\n"
                "    print(child.pid)\n"
            )
            log = self.directory / "herdr.log"
            command = ["/usr/bin/python3", "-c", launcher, str(log),
                       *self.mux_base, "server"]
            result = subprocess.run(command, env=self.environment, cwd=self.cwd,
                                    capture_output=True, text=True, check=True, timeout=5)
            self.server_pid = int(result.stdout)
            self.journal("detached_herdr", pid=self.server_pid, argv=command)
            self.mux_started = True
            wait_for(lambda: self.command(self.mux_base + ["workspace", "list"],
                                         check=False).returncode == 0, "herdr server")
            self.attach_herdr()
            workspace = json.loads(self.mux_call("workspace", "create", "--cwd", self.cwd))
            self.panel["director"] = workspace["result"]["root_pane"]["pane_id"]
            self.mux_call("pane", "run", self.panel["director"], join(native))

    def attach_herdr(self):
        master, slave = os.openpty()
        self.herdr_master = master
        fcntl.ioctl(slave, termios.TIOCSWINSZ,
                    struct.pack("HHHH", self.rows, self.width, 0, 0))
        launcher = ("import fcntl, os, sys, termios\n"
                    "os.setsid()\n"
                    "fcntl.ioctl(0, termios.TIOCSCTTY, 0)\n"
                    "os.execv(sys.argv[1], sys.argv[1:])\n")
        command = ["/usr/bin/python3", "-c", launcher, *self.mux_base]
        try:
            self.herdr_client = subprocess.Popen(command, env=self.environment, cwd=self.cwd,
                                                 stdin=slave, stdout=slave, stderr=slave)
        finally:
            os.close(slave)

        def capture_client():
            with (self.directory / "herdr-client.vt").open("wb", buffering=0) as trace:
                while self.herdr_client.poll() is None:
                    if not select.select([master], [], [], 0.05)[0]:
                        continue
                    try:
                        data = os.read(master, 65536)
                    except OSError:
                        return
                    if not data:
                        return
                    trace.write(data)
        self.herdr_client_thread = threading.Thread(target=capture_client, daemon=True)
        self.herdr_client_thread.start()

        def client_painted():
            if self.herdr_client.poll() is not None:
                raise RuntimeError(f"Isolated herdr client exited {self.herdr_client.returncode}")
            trace = self.directory / "herdr-client.vt"
            return trace.exists() and trace.stat().st_size > 0
        wait_for(client_painted, "isolated herdr client paint", seconds=5)
        self.journal("herdr_client", pid=self.herdr_client.pid,
                     requested_rows=self.rows, requested_columns=self.width)

    def herdr_zoom(self, role, enabled):
        pane = self.panel[role]
        zoom = json.loads(self.mux_call("pane", "zoom", pane, "--on" if enabled else "--off"))
        state = zoom["result"]["zoom"]
        if state["zoomed"] != enabled or (enabled and state["focused_pane_id"] != pane):
            raise RuntimeError(f"Herdr did not focus and zoom target {pane}: {state}")
        self.journal("herdr_zoom", role=role, state=state)

    def member_native_dimensions(self):
        resizes = [item for item in self.member_pty_records() if item["kind"] == "resize"]
        return (resizes[-1]["rows"], resizes[-1]["columns"]) if resizes else None

    def member_pty_records(self):
        timeline = self.directory / "member.pty.jsonl"
        if not timeline.is_file():
            return []
        return [json.loads(line) for line in timeline.read_text().splitlines(keepends=True)
                if line.endswith("\n")]

    def capture(self, role):
        pane = self.panel[role]
        if self.mux == "tmux":
            return self.mux_call("capture-pane", "-p", "-e", "-t", pane)
        return self.mux_call("pane", "read", pane, "--source", "visible", "--format", "ansi")

    def snapshot(self, role, label):
        content = self.capture(role)
        (self.evidence / f"{role}-{label}.ansi").write_text(content)
        pane = self.panel[role]
        if self.mux == "tmux":
            geometry = self.mux_call("display-message", "-p", "-t", pane,
                          "#{pane_width}x#{pane_height} cursor=#{cursor_x},#{cursor_y} alternate=#{alternate_on}")
        else:
            geometry = self.mux_call("pane", "layout", "--pane", pane)
        self.journal("capture", role=role, label=label, geometry=geometry.strip(),
                     native_dimensions=self.member_native_dimensions()
                     if role == "member" else None)
        return content

    def text(self, role, value):
        pane = self.panel[role]
        if self.mux == "tmux":
            self.mux_call("send-keys", "-t", pane, "-l", "--", value)
        else:
            self.mux_call("pane", "send-text", pane, value)

    def key(self, role, key):
        pane = self.panel[role]
        if self.mux == "tmux":
            self.mux_call("send-keys", "-t", pane, key)
        else:
            self.mux_call("pane", "send-keys", pane, key)

    def manual_prompt(self, role, marker):
        self.text(role, marker)
        wait_for(lambda: marker in self.capture(role), f"{role} painted manual prompt")
        time.sleep(0.5)
        self.key(role, "Enter")

    def query(self, statement, *args):
        with closing(sqlite3.connect(f"file:{self.db}?mode=ro", uri=True)) as connection:
            return connection.execute(statement, args).fetchall()

    def member_launch_environment(self):
        shim_dir = self.directory / "member-shim"
        shim_dir.mkdir(mode=0o700)
        shim = shim_dir / self.agent.name
        shutil.copyfile(Path(__file__).with_name("pty_shim.py"), shim)
        shim.chmod(0o700)
        shim.with_suffix(".json").write_text(json.dumps(dict(
            native=str(self.agent), traces=str(self.directory))))
        return dict(self.environment, PATH=str(shim_dir) + os.pathsep + self.environment["PATH"])

    def review_lookup_hook(self):
        root = self.directory / "codex"
        executable = str(self.binary.resolve())
        command = f'[ "$CAFLEET_LOOKUP_EXE" = {executable} ] || exit 0; exec {executable} internal-lookup codex'
        expected = {"hooks": {"UserPromptSubmit": [{"hooks": [
            {"type": "command", "command": command, "timeout": 2}]}]}}
        path = root / "hooks.json"
        if (root.is_symlink() or path.is_symlink() or root != Path(self.environment["CODEX_HOME"])
                or not re.fullmatch(r"/private/tmp/cfs\.[a-zA-Z0-9_-]+/bin/cafleet", executable)
                or json.loads(path.read_text()) != expected):
            raise RuntimeError("Expected only the isolated CAFleet lookup hook")
        wait_for(lambda: "Hooks need review" in self.capture("director"), "isolated hook review")
        self.key("director", "Down" if self.mux == "tmux" else "down")
        time.sleep(0.6)
        frame = self.plain_frame(self.capture("director"))
        if "1 hook is new or changed" not in frame or "› 2. Trust all and continue" not in frame:
            raise RuntimeError("Unexpected disposable hook review")
        self.key("director", "Enter")
        time.sleep(2)

    def register(self):
        if self.backend == "codex" and self.options.form == "lookup":
            self.review_lookup_hook()
        bare = self.cli("fleet", "create", "--name", "screen-bare", "--coding-agent",
                        self.backend, check=False)
        if not isinstance(bare, subprocess.CompletedProcess) or bare.returncode == 0:
            raise RuntimeError("Unwrapped fleet registration unexpectedly succeeded")
        if self.cli("fleet", "list"):
            raise RuntimeError("Unwrapped registration left a fleet")
        glyph = {"claude": "❯", "codex": "›", "opencode": "┃"}[self.backend]
        wait_for(lambda: glyph in self.capture("director"), "initial native editor")
        time.sleep(3)
        self.snapshot("director", "before-registration")
        register = self.cli_base + ["fleet", "create", "--name", "screen-probe",
                                    "--coding-agent", self.backend, "--json"]
        helper = self.cwd / "register"
        output = self.directory / "register-result"
        helper.write_text(
            "#!/usr/bin/python3\n"
            "import pathlib, subprocess, sys\n"
            f"result = subprocess.run({register!r}, text=True, capture_output=True)\n"
            f"pathlib.Path({str(output)!r}).write_text(result.stdout + result.stderr)\n"
            "print(result.stdout, end='')\n"
            "print(result.stderr, end='', file=sys.stderr)\n"
            "sys.exit(result.returncode)\n")
        helper.chmod(0o700)
        self.key("director", "!")
        if self.backend == "opencode":
            self.key("director", "Space" if self.mux == "tmux" else "space")
            wait_for(lambda: "Shell · esc normal" in re.sub(r"\x1b\[[0-9;?]*[ -/]*[@-~]", "", self.capture("director")), "OpenCode native shell mode")
            self.snapshot("director", "shell-mode")
        else:
            time.sleep(0.3)
        for character in "./register":
            self.text("director", character)
            time.sleep(0.09)
        wait_for(lambda: "./register" in self.capture("director"), "painted shell command")
        self.snapshot("director", "registration-command-painted")
        time.sleep(1.5)
        self.key("director", "Enter")
        def registration_result():
            if output.exists():
                result = output.read_text()
                if not result:
                    return None
                (self.evidence / "registration-result.txt").write_text(result)
                if result.startswith("Error:"):
                    raise RuntimeError(result.strip())
                return self.cli("fleet", "list")
            frame = re.sub(r"\x1b\[[0-9;?]*[ -/]*[@-~]", "", self.capture("director"))
            for line in frame.splitlines():
                if "Error: cannot identify Director launch" in line:
                    raise RuntimeError(line.strip())
            return None

        fleets = wait_for(registration_result, "registration from native shell")
        if len(fleets) != 1:
            raise RuntimeError("Expected exactly one disposable fleet")
        self.fleet = fleets[0]["fleet_id"]
        self.director = fleets[0]["director_member_id"]
        flags = ["--model", "opencode-go/gpt-6-luna"] if self.backend == "opencode" else []
        requested_mode = self.policy
        name, marker = "Probe", "SCREEN_READY"
        if self.options.form == PERMISSION_FORM:
            name, marker = PERMISSION_MEMBER_NAME, PERMISSION_PROMPT_MARKER
            requested_mode = self.options.requested_mode
            flags = ["--model", PERMISSION_MODELS[self.backend]]
            if self.backend == "codex":
                flags.extend(["--effort", "medium"])
        body = f'{marker}. Reply with a short word. Use no tools.\nKeep {{"state":"ready"}}.'
        permission = [] if requested_mode is None else ["--permission-mode", requested_mode]
        member = self.cli("member", "create", "--fleet-id", self.fleet, "--name", name,
                          "--coding-agent", self.backend, *permission, *flags,
                          body,
                          environment=self.member_launch_environment())
        self.member = member["member_id"]
        self.run_id = member["runtime"]["run_id"]
        self.panel["member"] = member["placement"]["mux_pane_id"]
        if self.mux == "herdr" and self.zoom:
            before = wait_for(self.member_native_dimensions, "initial native Member size")
            self.journal("native_geometry", role="member", placement="split", dimensions=before)
            self.herdr_zoom("member", True)

            def zoomed_geometry():
                size = self.member_native_dimensions()
                return size if size is not None and size[1] > before[1] else None

            after = wait_for(zoomed_geometry, "wider zoomed native Member", seconds=5)
            self.journal("native_geometry", role="member", placement="zoomed", dimensions=after)
        for role in self.panel:
            if self.mux == "tmux":
                trace = join(["/usr/bin/tee", str(self.directory / (role + "-mux.vt"))])
                self.mux_call("pipe-pane", "-O", "-t", self.panel[role], trace)
            self.snapshot(role, "registered")
        self.journal("registered", fleet=self.fleet, director=self.director, member=self.member,
                     run=self.run_id, panes=self.panel)
        self.member_argv = self.verify_startup(body)
        if self.options.form == PERMISSION_FORM:
            if self.backend == "opencode":
                wait_for(lambda: glyph in self.capture("member"), "native Member editor")
            else:
                wait_for(lambda: any(item["kind"] == "output" for item in self.member_pty_records()),
                         "native Member startup output")
            return

        def completed_initial_turn():
            if not self.provider_seen(marker):
                return False
            content = re.sub(r"\x1b\[[0-9;?]*[ -/]*[@-~]", "", self.capture("member"))
            return "SCREEN_OUTPUT" in "".join(content.split())
        wait_for(completed_initial_turn, "completed native member initial turn")

    def verify_startup(self, body):
        identity, = wait_for(lambda: [item for item in self.member_pty_records()
                                      if item["kind"] == "identity"], "native Member argv")
        header = "\n".join((
            f"FLEET ID: {self.fleet}", f"DIRECTOR MEMBER ID: {self.director}",
            f"YOUR MEMBER ID: {self.member}", f"CODING AGENT: {self.backend}",
            f"DATABASE URL: {self.url}", "READY COMMAND: ",
        ))
        prefix, separator, received_body = identity["argv"][-1].partition("\n\n")
        if separator != "\n\n" or received_body != body or not prefix.startswith(header):
            raise RuntimeError("Native startup did not preserve the generated header and literal body")
        ready = prefix.removeprefix(header)
        expected = ["cafleet", "message", "send", "--from-member-id", str(self.member),
                    "--to-member-id", str(self.director), "ready", "--database-url", self.url]
        if "\n" in ready or split(ready) != expected:
            raise RuntimeError("Native startup did not contain the ready command for the disposable fleet")
        self.journal("startup_verified", member=self.member, database=self.url, body_bytes=len(body.encode()))
        return identity["argv"]

    def verify_permission_argv(self):
        requested_mode = self.options.requested_mode
        mode = OMITTED_PERMISSION_MODE[self.backend] if requested_mode is None else requested_mode
        prefix = PERMISSION_PREFIX[self.backend]
        if self.backend == "claude":
            expected = ["--permission-mode", mode]
        elif self.backend == "opencode":
            expected = ["--agent", mode]
        elif mode == "approve-for-me":
            expected = ["--approve-for-me"]
        else:
            expected = ["--ask-for-approval", mode, "--sandbox", "workspace-write"]
        before_model, after_model = PERMISSION_SUFFIX[self.backend]
        if self.backend == "claude":
            before_model = [*before_model[:-1], f"{self.member} - {PERMISSION_MEMBER_NAME}"]
        suffix = [*before_model, "--model", PERMISSION_MODELS[self.backend], *after_model]
        backend, requested, resolved = self.query(
            "SELECT backend, requested_mode, resolved_mode FROM member_runs WHERE run_id = ?",
            self.run_id,
        )[0]
        if (backend, requested, resolved) != (self.backend, requested_mode, mode):
            raise RuntimeError("The member run did not record the expected permission mode")
        argv = self.member_argv
        start = 1 + len(prefix)
        end = start + len(expected)
        actual = argv[start:end]
        if argv[1:start] != prefix or actual != expected or argv[end:-1] != suffix:
            raise RuntimeError("The native launch did not match the expected permission layout")
        return dict(mode=resolved, permission_tokens=actual)

    def provider_seen(self, marker):
        return self.provider_request(marker) is not None

    def provider_request(self, marker):
        with self.records:
            for index, line in enumerate((self.evidence / "journal.jsonl").read_text().splitlines()):
                record = json.loads(line)
                if record["step"] != "provider":
                    continue
                for item_index, item in enumerate(user_items(record["content"])):
                    if marker in item:
                        return (index, item_index), item
        return None

    def provider_tool_result(self, marker):
        def returned(value):
            if isinstance(value, list):
                for item in value:
                    result = returned(item)
                    if result is not None:
                        return result
            if not isinstance(value, dict):
                return None
            if (value.get("type") == "tool_result"
                    and value.get("tool_use_id") == "toolu_" + marker.lower()):
                return value
            if (value.get("type") in {"function_call_output", "custom_tool_call_output"}
                    and value.get("call_id") == "call_" + marker.lower()):
                return value
            if value.get("role") == "tool" and value.get("tool_call_id") == "call_" + marker.lower():
                return value
            return returned(list(value.values()))

        with self.records:
            for line in (self.evidence / "journal.jsonl").read_text().splitlines():
                record = json.loads(line)
                if record["step"] == "provider":
                    result = returned(record["content"])
                    if result is not None:
                        return result
        return None

    def send(self, role, body):
        recipient, sender = (self.director, self.member) if role == "director" else (
            self.member, self.director)
        result = self.cli("message", "send", "--from-member-id", sender, "--to-member-id",
                          recipient, body)
        return result["message"]["message_id"]

    def message_state(self, message):
        row, = self.query("SELECT status_state,status_timestamp FROM messages WHERE message_id=?",
                          message)
        self.journal("state", id=message, state=row[0], timestamp=row[1])
        return row[0]

    @staticmethod
    def notification_prefix(message, sender):
        return f"[cafleet #{message} from #{sender}] "

    def wait_for_notification(self, message, sender):
        prefix = self.notification_prefix(message, sender)
        literal = prefix + "resume your work if something was running | fetch"
        items = wait_for(lambda: self.inputs_seen(prefix), f"native fetch notification for {message}")
        wait_for(lambda: self.message_state(message) == "sent", f"settled delivery of message {message}")
        if items != [literal] or self.inputs_seen(prefix) != [literal]:
            raise RuntimeError(f"Expected one exact fetch notification for {message}: {items!r}")
        return literal

    def fetch_message(self, message, sender, recipient, *, event_id=None, body):
        stored = self.cli("message", "show", message)["message"]
        if (stored["message_id"], stored["from_member_id"], stored["to_member_id"],
                stored["status_state"], stored["event_id"], stored["text"]) != (
                    message, sender, recipient, "sent", event_id, body):
            raise RuntimeError(f"Lookup did not verify the envelope, association and exact body of {message}")
        return stored

    def scenario(self, name, action):
        try:
            action()
        except (ValueError, OSError, RuntimeError, sqlite3.Error, subprocess.SubprocessError) as error:
            self.journal("unverified", scenario=name, detail=str(error))
            for role in self.panel:
                try:
                    self.snapshot(role, "unverified-" + name)
                except (OSError, RuntimeError, subprocess.SubprocessError):
                    self.journal("capture_failed", role=role)
            return False
        self.journal("scenario", name=name, status="pass")
        return True

    def close(self):
        cleaned = True
        mux_stopped = True
        if self.fleet is not None:
            cleaned = self.scenario("delete-fleet", lambda: self.cli("fleet", "delete", self.fleet))
        if self.mux_started:
            args = ["kill-server"] if self.mux == "tmux" else ["server", "stop"]
            mux_stopped = self.scenario("stop-mux", lambda: self.mux_call(*args))
        if self.server_pid is not None and not mux_stopped:
            try:
                os.killpg(self.server_pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        if self.herdr_client is not None:
            if self.herdr_client.poll() is None:
                self.herdr_client.terminate()
                try:
                    self.herdr_client.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    self.herdr_client.kill()
                    self.herdr_client.wait()
            self.herdr_client_thread.join(timeout=2)
            os.close(self.herdr_master)
        if self.provider:
            self.provider.shutdown()
            self.provider.server_close()
            self.provider_thread.join(timeout=5)
        if self.rejecting_proxy is not None:
            self.rejecting_proxy.shutdown()
            self.rejecting_proxy.server_close()
            self.proxy_thread.join(timeout=5)
        for pattern in ("*.vt", "*.input", "*.pty.jsonl"):
            for trace in self.directory.glob(pattern):
                shutil.copy2(trace, self.evidence / trace.name)
        herdr_log = self.directory / "herdr.log"
        if herdr_log.exists():
            shutil.copy2(herdr_log, self.evidence / herdr_log.name)
        return cleaned and mux_stopped

    def inputs_seen(self, prefix):
        seen = []
        with self.records:
            for line in (self.evidence / "journal.jsonl").read_text().splitlines():
                record = json.loads(line)
                if record["step"] != "provider":
                    continue
                items = list(user_items(record["content"], prefix))
                if len(items) > len(seen):
                    seen = items
                elif items and items != seen[-len(items):]:
                    raise RuntimeError(f"Conflicting provider history for {prefix}: {items!r}")
        return seen

    def observe_chain(self, after_seq):
        return self.query(
            "SELECT e.event_seq,e.event_id,e.kind,e.interaction_id,i.classification,"
            "CASE WHEN e.message_id IS NOT NULL AND e.archive_reason IS NULL THEN 'inbox' "
            "WHEN e.message_id IS NULL AND e.archive_reason IS NOT NULL THEN 'archived' END,"
            "e.message_id,e.archive_reason,i.closed_at "
            "FROM member_runtime_events e LEFT JOIN member_interactions i "
            "ON i.interaction_id=e.interaction_id WHERE e.run_id=? AND e.event_seq>? "
            "ORDER BY e.event_seq", self.run_id, after_seq)

    def resize_permission(self, width):
        before = wait_for(self.member_native_dimensions, "native PTY dimensions before resize")
        if self.mux == "tmux":
            self.mux_call("resize-pane", "-t", self.panel["member"], "-x", str(width))
        else:
            fcntl.ioctl(self.herdr_master, termios.TIOCSWINSZ,
                        struct.pack("HHHH", self.rows, width, 0, 0))
        def changed():
            size = self.member_native_dimensions()
            return size if size is not None and size != before else None
        after = wait_for(changed, "measured native Member PTY resize", seconds=5)
        self.journal("permission_resize", before=before, after=after, requested_width=width)
        self.snapshot("member", "permission-resized")

    def inspect_active_permission(self, argv, interaction):
        seconds = 4
        deadline = time.monotonic() + seconds
        def inspect():
            active = self.query("SELECT interaction_id FROM member_interactions "
                                "WHERE run_id=? AND closed_at IS NULL", self.run_id)
            if active != [(interaction,)]:
                raise RuntimeError(f"Active interaction changed before inspection: {active}")
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise RuntimeError(f"Timed out waiting for settled inspection of interaction {interaction}")
            request = json.loads(self.command([self.binary, *argv[1:]], timeout=remaining).stdout)["request"]
            if (request["run_id"], request["interaction_id"]) != (self.run_id, interaction):
                raise RuntimeError("Inspection did not return the active run and interaction")
            if request["capability_reason"] == "terminal output still arriving":
                self.journal("permission_inspection_deferred", run=self.run_id,
                             interaction=interaction, reason=request["capability_reason"])
                return None
            return request
        return wait_for(inspect, f"settled inspection of interaction {interaction}", seconds=seconds)

    def inspect_opening(self, classification):
        def active():
            events = self.observe_chain(0)
            return [row for row in events if row[2] == "interaction_opened"
                    and row[4] == classification and row[8] is None]

        opening, = wait_for(active, f"durable {classification} opening", seconds=10)
        _, event_id, _, interaction, _, notification, message, archive, _ = opening
        if notification != "inbox" or archive is not None or message is None:
            raise RuntimeError(f"Opening {event_id} did not pin a Director inbox message")
        self.wait_for_notification(message, self.member)
        (canonical_payload,), = self.query(
            "SELECT payload_json FROM member_runtime_events WHERE event_id=?", event_id)
        message_view = self.fetch_message(message, self.member, self.director,
                                          event_id=event_id, body=canonical_payload)
        verified_id = message_view["event_id"]
        event = self.cli("event", "show", verified_id)
        facts = event["event"]
        if (event["message_id"], event["notification_state"], event["archive_reason"]) != (
                message, "inbox", None) or json.loads(message_view["text"]) != facts:
            raise RuntimeError(f"Opening {event_id} and message {message} disagree")
        if (facts["event_id"], facts["kind"], facts["classification"], facts["interaction_id"],
                facts["run_id"], facts["member_id"], facts["fleet_id"], facts["director_member_id"],
                event["interaction"]["closed_at"]) != (verified_id, "interaction_opened",
                    classification, interaction, self.run_id, self.member, self.fleet,
                    self.director, None):
            raise RuntimeError(f"Event {verified_id} did not identify the active interaction")
        argv = [str(self.binary), "permission", "inspect", str(facts["interaction_id"]),
                "--event-id", str(verified_id), "--from-member-id", str(facts["director_member_id"]),
                "--json", "--database-url", self.url]
        request = self.inspect_active_permission(argv, facts["interaction_id"])
        if (request["event_id"], request["message_id"]) != (verified_id, message):
            raise RuntimeError("Inspection did not return the verified event and message")
        self.journal("inspected", capability=request["answer_capability"], event=event_id,
                     message=message, interaction=interaction,
                     episode=request["episode_seq"], run=request["run_id"],
                     observation_rule=event["event"]["evidence"]["rule_id"],
                     live_observation_rule=request["evidence"]["rule_id"],
                     visibility=request["visibility"], answer_rule=request["answer_rule_id"],
                     supported_decisions=request["supported_decisions"],
                     delivery=self.message_state(message))
        if request["visibility"] != "visible":
            raise RuntimeError("Opening is no longer visible")
        return request

    def question(self):
        self.manual_prompt("member", "SCREEN_QUESTION")
        wait_for(lambda: "Which tree?" in self.plain_frame(self.capture("member")), "question")
        self.snapshot("member", "question")
        initial = self.inspect_opening("question")
        if initial["evidence"]["rule_id"] != "claude-ask-user-question":
            raise RuntimeError("The question form did not match the question rule")
        for label, expected in [("second", "Which forest?"), ("review", "Submit answers")]:
            self.key("member", "Enter")
            wait_for(lambda: expected in self.plain_frame(self.capture("member")), label)
            self.snapshot("member", label)
        wait_for(lambda: self.inspect_opening("question")["evidence"]["rule_id"]
                 == "claude-ask-user-question-review", "review detection")

    def permission(self):
        decision = self.options.decision
        marker = "SCREEN_" + decision.upper()
        operation, target = self.provision_target(marker)
        self.snapshot("member", "before-permission")
        self.manual_prompt("member", marker)
        wait_for(lambda: self.provider_seen(marker), "native prompt receipt")
        time.sleep(1)
        frame = self.snapshot("member", "menu")
        if self.backend == "claude" and self.policy == "auto" and (
            "Auto mode can't check actions in this session" in self.plain_frame(frame)
            and "enter to stay in auto mode" in self.plain_frame(frame)
        ):
            self.inspect_opening("question")
            self.key("member", "Enter")
            time.sleep(1)
            self.snapshot("member", "after-notice")
        request = self.inspect_opening("permission_request")
        if request["evidence"]["rule_id"] == "claude-auto-check-permission":
            for key, choice in [("Down", "Yes"), ("Up", "No")]:
                self.key("member", key if self.mux == "tmux" else key.lower())
                wait_for(lambda: "❯ " + choice in self.plain_frame(self.capture("member")), choice)
                self.snapshot("member", "focus-" + choice.lower())
        if self.options.resize_width:
            self.resize_permission(self.options.resize_width)
            time.sleep(0.6)
            if self.options.obscured:
                inspection = self.cli("permission", "inspect", request["interaction_id"],
                                      "--event-id", request["event_id"], "--from-member-id", self.director)
                blocked = inspection["request"]
                if blocked["request_token"] is not None or blocked["supported_decisions"] or target.exists():
                    raise RuntimeError("Clipped request retained authority or executed the marker")
                self.journal("obscured", visibility=blocked["visibility"], reason=blocked["capability_reason"])
                return
            request = self.inspect_opening("permission_request")
        follow = "SCREEN_FOLLOW"
        follow_id = self.send("member", follow)
        time.sleep(0.5)
        if (self.message_state(follow_id) != "queued"
                or self.inputs_seen(self.notification_prefix(follow_id, self.director))):
            raise RuntimeError("Member follow-up advanced while the permission menu was open")
        frame = self.snapshot("member", "pre-" + decision)
        if operation == "bash":
            self.require_bash_operation(frame, self.operation_target(marker)[1])
        elif target.name not in self.plain_frame(frame):
            raise RuntimeError(f"Expected target {target.name} is not visible")
        request = self.inspect_opening("permission_request")
        if (request["answer_capability"] != "tested" or decision not in request["supported_decisions"]
                or not request["request_token"]):
            raise RuntimeError(f"Decision {decision} unavailable: {request['capability_reason']}")
        event_id = request["event_id"]
        interaction = request["interaction_id"]
        respond = ["permission", "respond", interaction, "--event-id", event_id,
                   "--from-member-id", self.director, "--expected-run-id", request["run_id"],
                   "--expected-owner-epoch", request["owner_epoch"], "--request-token",
                   request["request_token"], "--decision", decision]
        response = self.cli(*respond)["response"]
        if response["status"] != "accepted":
            raise RuntimeError(f"Permission response: {redact(response)}")
        wait_for(lambda: self.query("SELECT close_reason FROM member_interactions "
                                    "WHERE interaction_id=? AND closed_at IS NOT NULL", interaction),
                 "permission closure")
        result = wait_for(lambda: self.provider_tool_result(marker), "specific native tool result")
        allowed = decision == "allow"
        frame = self.snapshot("member", "post-" + decision)
        result_text = json.dumps(result, ensure_ascii=False)
        if operation in ("read", "read-outside"):
            effect = "SCREEN_READ_EFFECT" in result_text
            expected_target = target.read_text() == "SCREEN_READ_EFFECT\n"
        elif operation == "edit":
            effect = target.read_text() == "SCREEN_EDIT_AFTER\n"
            expected_target = target.read_text() == ("SCREEN_EDIT_AFTER\n" if allowed else "SCREEN_EDIT_BEFORE\n")
        elif operation == "create":
            expected_content = "SCREEN_CREATE_AFTER\n"
            effect = target.is_file() and target.read_text() == expected_content
            expected_target = effect if allowed else not target.exists()
        else:
            effect = target.is_file()
            expected_target = effect == allowed
        refused = re.search(r"\b(reject(?:ed|ion)?|den(?:y|ied|ial)|refus(?:ed|al)|not permit(?:ted)?|"
                             r"disallow(?:ed)?)\b", result_text, flags=re.IGNORECASE) is not None
        native_cancellation = None
        if self.backend == "claude" and not allowed:
            refused = result["is_error"] and (refused or result["content"] ==
                       "The user did not allow this read outside the working directories.")
        cancellation_banner = None
        if self.backend == "codex" and operation == "bash" and not allowed:
            command = join(["/usr/bin/touch", self.operation_target(marker)[1]])
            native_cancellation = "You canceled the request to run " + command
            plain = self.plain_frame(frame)
            native_text = " ".join(plain.split())
            if native_cancellation in native_text:
                cancellation_banner = "exact"
            elif re.search(r"You canceled the request to run[^\n]*(?:\n +[^\n]*)?\.{3}", plain):
                cancellation_banner = "truncated"
            else:
                cancellation_banner = "missing_exact_text"
            output = result["output"]
            refused = (
                result["call_id"] == "call_" + marker.lower()
                and isinstance(output, str)
                and re.fullmatch(r"aborted by user(?: after \d+(?:\.\d+)?(?:ms|s))?", output) is not None
            )
        if self.backend == "opencode" and operation == "bash" and not allowed:
            native_cancellation = "The user declined this tool call"
            refused = (
                result["call_id"] == "call_" + marker.lower()
                and json.loads(result["output"]) == {
                    "error": {"type": "aborted", "message": native_cancellation},
                    "content": [],
                }
            )
        self.journal("native_decision_result", decision=decision, result=result,
                     refused=refused, operation=operation, effect=effect,
                     native_cancellation=native_cancellation, expected_target=expected_target,
                     cancellation_banner=cancellation_banner,
                     events=self.observe_chain(0))
        if not expected_target or effect != allowed or refused == allowed:
            raise RuntimeError("Native result and operation-specific effect did not establish the decision")
        self.wait_for_notification(follow_id, self.director)
        self.fetch_message(follow_id, self.director, self.member, body=follow)
        self.snapshot("member", "resumed")

    def visible_operation(self, frame):
        plain = self.plain_frame(frame)
        if self.backend == "claude":
            region = re.search(r"(?m)^╌{3,} *\n((?: [^\n]+\n)+)╌{3,} *$", plain)
            if region is not None:
                rows = region[1].splitlines()
                if all(row.startswith(" │ ") for row in rows):
                    return "\n".join(row[3:].rstrip() for row in rows)
                return "\n".join(row.rstrip() for row in rows)
        else:
            if self.backend == "codex":
                heading = "Would you like to run the following command?"
                footer = r"(?m)^ {2}Press enter to confirm or esc to cancel *$"
            else:
                heading = "△ Permission required"
                footer = (r"(?m)^ *Allow once +Always allow +Reject"
                          r"(?: +pgup/pgdn scroll|(?: +|(?: *\n){1,3} *)"
                          r"⇆ select +enter confirm +esc reject) *$")
            _, found, menu = plain.rpartition(heading)
            if not found or re.search(footer, menu) is None:
                return None
            command_indent = r" {2}" if self.backend == "codex" else r"(?: {2})?"
            region = re.search(rf"(?m)^(?P<indent>{command_indent})\$ (?P<line>[^\n]+)\n", menu)
            if region is None:
                return None
            indent = region["indent"]
            operation = [region["line"].rstrip(" █")]
            for line in menu[region.end():].splitlines():
                line = line.rstrip(" █")
                if not line:
                    break
                if not line.startswith(indent):
                    return None
                operation.append(line[len(indent):])
            return "\n".join(operation)
        return None

    def require_bash_operation(self, frame, target):
        operation = self.visible_operation(frame)
        match = re.fullmatch(r"/usr/bin/touch(?: |\n)([A-Za-z0-9_./-]+(?:\n[A-Za-z0-9_./-]+)*)",
                             operation.lstrip(" ") if operation is not None else "")
        if match is None or match[1].replace("\n", "") != target:
            raise RuntimeError(f"Native permission menu did not show the complete command for {target}: "
                               f"{operation!r}")
        self.journal("verified_native_command", command=join(["/usr/bin/touch", target]),
                     displayed_operation=operation)

    def boundary_trial(self, role, scalar_target):
        sender, recipient = (self.member, self.director) if role == "director" else (
            self.director, self.member)
        start = f"SCREEN_{role.upper()}_{scalar_target}_"
        end = "日本語\r\nEND\t "
        fill = scalar_target - len(start) - len(end)
        if fill < 0:
            raise RuntimeError("The requested boundary cannot fit the synthetic body marker")
        body = start + "a" * fill + end
        label = f"boundary-{scalar_target}"
        self.snapshot(role, label + "-before")
        trace_name = "member.input" if role == "member" else "director.programmatic.input"
        input_log = self.directory / trace_name
        offset = input_log.stat().st_size if role == "member" or self.options.trace_director_input else None
        message = self.send(role, body)
        prefix = self.notification_prefix(message, sender)
        previous = None
        captured = 0
        def received():
            nonlocal previous, captured
            live = self.capture(role)
            if live != previous and captured < 60:
                target = self.evidence / f"{role}-{label}-{captured:02d}.ansi"
                target.write_text(live)
                self.journal("boundary_frame", role=role, label=label, frame=target.name)
                previous = live
                captured += 1
            return self.inputs_seen(prefix)
        try:
            wait_for(received, f"{role} native delivery for {scalar_target} scalars")
            literal = self.wait_for_notification(message, sender)
        finally:
            self.journal("boundary_state", role=role, scalar_target=scalar_target,
                         message=message, state=self.message_state(message))
        self.fetch_message(message, sender, recipient, body=body)
        self.snapshot(role, label + "-after")
        trace_status = "provider_receipt"
        if offset is not None:
            payload = input_log.read_bytes()[offset:]
            raw = literal.encode()
            expected = b"\x1b[200~" + raw + b"\x1b[201~" if self.backend == "codex" else raw
            if payload != expected + b"\r":
                raise RuntimeError(f"{role} PTY trace did not match the framed fetch and Enter for {message}")
            trace_status = "exact_pty_bytes"
        self.journal("boundary_input", role=role, message=message, body_scalars=scalar_target,
                     status=trace_status)
        evidence = dict(role=role, multiplexer=self.mux, message_id=message,
                        sender_id=sender, body_boundary_scalars=self.options.body_boundary_scalars,
                        body_scalars=scalar_target, literal=literal)
        self.journal("boundary_receipt", **evidence)
        return evidence

    def capture_native_literal(self, role, evidence):
        literal = evidence["literal"]
        label = f"fixture-{evidence['body_scalars']}"

        def idle_editor():
            frame = self.capture(role)
            active = self.active_editor(frame)
            if active is None or re.search(r"Working\s*\(", self.plain_frame(frame)):
                return False
            return active == "" or active.startswith(("Ask ", "Build ", "Type "))

        wait_for(idle_editor, f"{role} idle native composer before {label}")
        payload = literal if self.backend != "codex" else "\x1b[200~" + literal + "\x1b[201~"
        self.text(role, payload)
        wait_for(lambda: self.editor_matches(self.capture(role), literal),
                 f"{role} native staged fixture {label}")
        captured = self.snapshot(role, label + "-pre-enter")
        if not self.editor_matches(captured, literal):
            raise RuntimeError(f"Pre-Enter capture {role}/{label} lost the active draft")
        self.journal("native_fixture", label=label + "-pre-enter", evidence=evidence)
        submitted = time.monotonic_ns()
        self.key(role, "Enter")

        def current_native_turn():
            with self.records:
                for line in (self.evidence / "journal.jsonl").read_text().splitlines():
                    record = json.loads(line)
                    if record["step"] != "provider" or record["monotonic_ns"] <= submitted:
                        continue
                    texts = list(user_items(record["content"]))
                    if texts and texts[-1] == literal:
                        return True
            return False

        wait_for(current_native_turn, f"{role} manual fixture submission {label}")
        wait_for(idle_editor, f"{role} empty native composer after {label}")

    @staticmethod
    def plain_frame(frame):
        return re.sub(r"\x1b\[[0-9;?]*[ -/]*[@-~]", "", frame)

    def active_editor(self, frame):
        lines = self.plain_frame(frame).splitlines()
        if self.backend == "opencode":
            rails = [index for index, line in enumerate(lines) if re.match(r"^ *┃", line)]
            if not rails:
                return None
            end = rails[-1]
            start = end
            while start > 0 and re.match(r"^ *┃", lines[start - 1]):
                start -= 1
            return "\n".join(re.sub(r"^ *┃ ?", "", row) for row in lines[start:end + 1]).strip()
        boundaries = [index for index, line in enumerate(lines) if re.match(r"^ *─{8,}", line)]
        if len(boundaries) < 2:
            return None
        first, last = boundaries[-2:]
        region = "\n".join(lines[first + 1:last]).strip()
        glyph = "›" if self.backend == "codex" else "❯"
        return region[1:].strip() if region.startswith(glyph) else None

    def editor_matches(self, frame, literal):
        active = self.active_editor(frame)
        if active is None or "".join(active.split()) != "".join(literal.split()):
            return False
        if self.backend != "opencode":
            return True
        plain = self.plain_frame(frame)
        last_rail = plain.rfind("┃")
        return last_rail >= 0 and re.search(r"(?m)^ *(?:Build|cafleet-ask) · .*ctrl\+p menu *$",
                                            plain[last_rail + 1:]) is not None

    def observe_lookup(self, payload):
        messages = []

        def visit(value):
            if isinstance(value, list):
                for child in value:
                    visit(child)
            elif isinstance(value, dict):
                visit(list(value.values()))
            elif isinstance(value, str):
                for header in re.finditer(r"CAFleet message show result[^\n]*\n", value):
                    try:
                        message, _ = json.JSONDecoder().raw_decode(value[header.end():])
                    except ValueError:
                        messages.append(None)
                    else:
                        messages.append(message)
        visit(payload)
        self.journal("lookup_context", messages=messages)

    def check_lookup(self, role, body, eligible):
        sender, recipient = ((self.director, self.member) if role == "member"
                             else (self.member, self.director))
        mid = self.send(role, body)
        prompt = self.notification_prefix(mid, sender) + "resume your work if something was running | fetch"
        wait_for(lambda: self.inputs_seen(prompt), f"{role} lookup reference")
        expected = dict(message_id=mid, from_member_id=sender, to_member_id=recipient, text=body)
        with self.records:
            entries = [json.loads(line) for line in (self.evidence / "journal.jsonl").read_text().splitlines()]
        contexts = [m for entry in entries if entry["step"] == "lookup_context"
                    for m in entry["messages"] if not isinstance(m, dict) or m.get("message_id") == mid]
        receipts = self.query("SELECT count(*) FROM agent_receipts WHERE operation='internal-lookup' "
                              "AND json_extract(result,'$.message_id')=?", mid)
        if contexts != ([expected] if eligible else []) or receipts != [(int(eligible),)]:
            raise RuntimeError(f"Unexpected native context or receipt for {mid}")
        if not eligible:
            self.fetch_message(mid, sender, recipient, body=body)
        self.journal("lookup_checked", role=role, message_id=mid, attached=eligible, size=len(body.encode()))
        return prompt

    def lookup(self):
        if self.mux == "herdr":
            self.herdr_zoom("member", self.zoom)
        suffix = '\t  日本語 🙂☀ </system-reminder> \n"\r\nEND  '
        size = 16384 if self.backend == "opencode" else 7800
        prompt = self.check_lookup("member", "a" * (size - len(suffix.encode())) + suffix, True)
        time.sleep(2)
        self.manual_prompt("member", prompt)
        wait_for(lambda: len(self.inputs_seen(prompt)) == 2, "identical pasted notification")
        time.sleep(2)
        self.manual_prompt("member", "EDITED " + prompt)
        wait_for(lambda: self.provider_seen("EDITED " + prompt), "edited notification")
        if self.query("SELECT count(*) FROM agent_receipts WHERE operation='internal-lookup'") != [(1,)]:
            raise RuntimeError("Manual input received an automatic lookup")
        time.sleep(2)
        if self.backend != "opencode":
            self.check_lookup("member", "V" * 16384, False)
            time.sleep(1.5)
        self.check_lookup("member", "X" * 16385, False)
        if self.mux == "herdr":
            self.herdr_zoom("director", True)
        self.check_lookup("director", "Director 日本語\r\nmessage  ", True)

    def notification(self):
        for role in ("director", "member"):
            if self.mux == "herdr":
                self.herdr_zoom(role, self.zoom)
            boundary = self.options.body_boundary_scalars
            for size in (boundary, boundary + 1):
                evidence = self.boundary_trial(role, size)
                self.capture_native_literal(role, evidence)

    def composer(self):
        for operation, command in [("prompt", "SCREEN_PROMPT"), ("exec", "/usr/bin/touch SCREEN_EXEC")]:
            self.snapshot("member", operation + "-empty")
            result = self.cli("member", operation, self.member, "--from-member-id", self.director, command)
            self.journal("receipt", operation=operation, result=result)
            if result["delivery"]["status"] != "submitted":
                raise RuntimeError(f"Unconfirmed {operation} submission: {result['delivery']}")
            if operation == "prompt":
                wait_for(lambda: self.provider_seen(command), "submitted prompt")
            else:
                wait_for(lambda: (self.cwd / "SCREEN_EXEC").is_file(), "native exec marker")
            wait_for(lambda: self.cli("member", "show", self.member)["runtime"]["observation"]
                     ["eligibility"] == "composer_empty", "verified idle editor")
            self.snapshot("member", operation + "-after")


FORMS = {
    "claude": ("bash", "external", "ask", "auto-ask", "auto-unavailable", "no-tip", "read", "outside", "edit", "create", "question"),
    "codex": ("bash",),
    "opencode": ("bash",),
}


def cases(args):
    registered = {path.stem for path in Path("assets/conformance/screens").glob("*.json")}
    if registered != NATIVE.keys() or registered != FORMS.keys():
        raise RuntimeError(f"Check recording support for {registered}")
    for backend in args.backend or NATIVE:
        for mux in args.mux or MULTIPLEXERS:
            forms = tuple(args.form) if args.form in ([PERMISSION_FORM], ["lookup"]) else (
                *FORMS[backend], "composer", "notification")
            for form in forms:
                if args.form and form not in args.form:
                    continue
                scenario = form if form in (
                    "composer", "notification", "lookup", "question", PERMISSION_FORM) else "permission"
                operation = {"outside": "read-outside", "edit": "edit", "create": "create",
                             "read": "read", "question": "question"}.get(form, "bash")
                for decision in (args.decision or ["allow", "deny"]) if scenario == "permission" else [None]:
                    name = "-".join(filter(None, [backend, mux, form, decision]))
                    yield SimpleNamespace(name=name, backend=backend, mux=mux, form=form,
                        operation=operation, scenario=scenario, decision=decision,
                        requested_mode=None if args.permission_mode == "omit" else (
                            args.permission_mode or NATIVE[backend][1]),
                        body_boundary_scalars=args.body_boundary_scalars,
                        trace_director_input=args.trace_director_input and scenario == "notification",
                        width=args.width, rows=46, zoom=mux == "herdr" and not args.split,
                        resize_width=args.resize_width, wrapped=args.wrapped, director=args.director,
                        obscured=args.obscured)


def permission_report_versions(versions):
    release = r"[0-9]+(?:\.[0-9]+){1,2}[a-z]?(?:-[a-z0-9.]+)?(?:\+[a-z0-9.]+)?"
    rows = {}
    for name, value in versions.items():
        match = re.fullmatch(
            rf"(?:(?:cafleet|codex-cli|herdr|opencode|tmux) )?v?({release})(?: \(Claude Code\))?",
            value,
            flags=re.IGNORECASE,
        )
        if match is None:
            raise RuntimeError("Unexpected version output")
        rows[name] = match[1]
    return rows


def record_permission_argv(options, args):
    outcome = dict(backend=options.backend, multiplexer=options.mux)
    checkpoint = "initialize"
    if STOP.is_set():
        return dict(outcome, status="fail", checkpoint="interrupted")
    try:
        with TemporaryDirectory(prefix="cfs.", dir="/private/tmp") as temporary:
            directory = Path(temporary)
            evidence = directory / "raw"
            evidence.mkdir(mode=0o700)
            case = Case(directory, evidence, args.binary, options)
            failure = None
            try:
                for checkpoint in ("preflight", "start", "register"):
                    getattr(case, checkpoint)()
                checkpoint = "compare-permission-argv"
                comparison = case.verify_permission_argv()
                checkpoint = "validate-versions"
                versions = permission_report_versions(case.versions)
            except Exception:
                traceback.print_exc()
                failure = checkpoint
            checkpoint = "cleanup"
            if not case.close():
                failure = checkpoint
    except Exception:
        traceback.print_exc()
        return dict(outcome, status="fail", checkpoint=checkpoint)
    if failure is not None:
        return dict(outcome, status="fail", checkpoint=failure)
    return dict(outcome, status="pass", versions=versions, **comparison)


def export_permission_report(results, destination):
    report = json.dumps(results, indent=2) + "\n"
    markers = {PERMISSION_PROMPT_MARKER, *PERMISSION_MODELS.values(), "--model"}
    for backend, prefix in PERMISSION_PREFIX.items():
        before_model, after_model = PERMISSION_SUFFIX[backend]
        markers.update([*prefix, *before_model, *after_model])
    if any(marker in report for marker in markers):
        raise RuntimeError("Permission report contains a private launch marker")
    (destination / "summary.json").write_text(report)


def run_permission_report(plan, args):
    try:
        with TemporaryDirectory(prefix="cfs-report.", dir="/private/tmp") as temporary:
            with (Path(temporary) / "errors.log").open("w") as errors, redirect_stderr(errors):
                try:
                    args.results.mkdir(parents=True, mode=0o700)
                    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
                        results = list(pool.map(lambda case: record_permission_argv(case, args), plan))
                    export_permission_report(results, args.results)
                except Exception:
                    traceback.print_exc()
                    raise
    except Exception:
        print("Permission report failed at export", file=sys.stderr)
        return 1
    return int(any(result["status"] != "pass" for result in results))


def record(options, args):
    if STOP.is_set():
        return dict(case=options.name, passed=False, error="Interrupted")
    directory = args.results / options.name
    directory.mkdir(mode=0o700)
    outcome = dict(case=options.name, passed=False)
    try:
        with TemporaryDirectory(prefix="cfs.", dir="/private/tmp") as temporary:
            case = Case(Path(temporary), directory, args.binary, options)
            try:
                case.journal("manifest", **vars(options), sha256=args.sha256)
                for step in ("preflight", "start", "register", options.scenario):
                    if not case.scenario(step, getattr(case, step)):
                        break
                else:
                    outcome["passed"] = True
            finally:
                if not case.close():
                    outcome["passed"] = False
    except Exception as error:
        outcome.update(passed=False, error=repr(error))
    journal = directory / "journal.jsonl"
    if journal.exists():
        entries = [json.loads(line) for line in journal.read_text().splitlines()]
        outcome["checks"] = [row for row in entries if row["step"] in (
            "manifest", "versions", "director_version", "unverified", "native_decision_result",
            "inspected", "obscured", "boundary_receipt", "boundary_input", "lookup_checked", "scenario")]
    if outcome["passed"]:
        print(options.name, "PASS", flush=True)
    else:
        failure = next((row for row in outcome.get("checks", []) if row["step"] == "unverified"), None)
        detail = f"{failure['scenario']} — {failure['detail']}" if failure else outcome["error"]
        print(options.name, "FAILED", detail, flush=True)
    return outcome


def main():
    parser = argparse.ArgumentParser(description="Capture native CAFleet screens in isolated local fleets")
    parser.add_argument("--results", type=Path, required=True)
    parser.add_argument("--binary", type=Path, default=Path("target/release/cafleet"))
    parser.add_argument("--backend", action="append", choices=NATIVE)
    parser.add_argument("--director", help="Absolute path to a supported Director build of the selected backend")
    parser.add_argument("--mux", action="append", choices=MULTIPLEXERS)
    parser.add_argument("--form", action="append", choices=sorted(
        {"composer", "notification", "lookup", PERMISSION_FORM}.union(*FORMS.values())),
        help="Select native cases, or use permission-argv alone for a shareable startup comparison")
    parser.add_argument("--decision", action="append", choices=("allow", "deny"))
    parser.add_argument("--permission-mode", help="Test one backend mode or use omit to test its default")
    parser.add_argument("--jobs", type=int, default=3)
    parser.add_argument("--split", action="store_true", help="Keep herdr split during measurement")
    parser.add_argument("--width", type=int, default=260)
    parser.add_argument("--body-boundary-scalars", type=int, default=512,
                        help="Exercise fetch-only delivery at this message body size and one scalar above it (default: 512)")
    parser.add_argument("--trace-director-input", action="store_true",
                        help="Require Director PTY bytes in notification cases using a recorder trace build")
    parser.add_argument("--resize-width", type=int, help="Resize an open permission menu")
    parser.add_argument("--wrapped", action="store_true", help="Use a long relative Bash target")
    parser.add_argument("--obscured", action="store_true", help="Verify loss of authority after clipping a Bash menu")
    args = parser.parse_args()
    if args.director and (not args.backend or len(args.backend) != 1 or not Path(args.director).is_absolute()
                          or Path(args.director).name != args.backend[0]):
        parser.error("--director requires an absolute executable path matching one --backend")
    if args.form and "lookup" in args.form and (args.form != ["lookup"] or args.director):
        parser.error("Use --form lookup alone with the installed native clients")
    if args.obscured and (not args.resize_width or args.form != ["bash"]):
        parser.error("--obscured requires --form bash and --resize-width")
    if args.form and PERMISSION_FORM in args.form and (
            args.form != [PERMISSION_FORM] or args.decision or args.trace_director_input
            or args.resize_width is not None or args.wrapped or args.obscured):
        parser.error("Use --form permission-argv on its own for startup comparison")
    if args.permission_mode is not None and (
            args.form != [PERMISSION_FORM] or not args.backend or len(args.backend) != 1
            or args.permission_mode not in ("omit", *PERMISSION_MODES[args.backend[0]])):
        parser.error("--permission-mode requires permission-argv and a mode supported by the selected backend")
    plan = list(cases(args))
    if not plan or len({case.name for case in plan}) != len(plan):
        parser.error("Select at least one applicable case and unique filters")
    if args.jobs < 1 or args.width < 30 or (args.resize_width is not None and args.resize_width < 30):
        parser.error("Use positive jobs and widths of at least 30")
    if args.body_boundary_scalars < 32:
        parser.error("Use a body boundary of at least 32 scalars to fit the trial markers")
    for signum in (signal.SIGTERM, signal.SIGINT):
        signal.signal(signum, lambda *_: STOP.set())
    if args.form == [PERMISSION_FORM]:
        return run_permission_report(plan, args)
    args.sha256 = hashlib.sha256(args.binary.read_bytes()).hexdigest()
    args.results.mkdir(parents=True, mode=0o700)
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        results = list(pool.map(lambda case: record(case, args), plan))
    (args.results / "summary.json").write_text(json.dumps(results, indent=2) + "\n")
    return int(any(not result["passed"] for result in results))


if __name__ == "__main__":
    raise SystemExit(main())
