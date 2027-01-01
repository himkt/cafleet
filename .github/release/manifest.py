from __future__ import annotations

import argparse
from collections.abc import Callable, Iterable
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys


class ManifestError(ValueError):
    pass


@dataclass(frozen=True)
class TreeEntry:
    path: str
    mode: str
    object_id: str


@dataclass(frozen=True)
class ReleasePolicy:
    targets: dict[str, dict[str, str]]
    build_options: dict[str, str]
    toolchain_pins: dict[str, str]
    required_gates: frozenset[str]
    required_artifacts: dict[str, dict[str, frozenset[str]]]


REGULAR_MODES = frozenset({"100644", "100755"})
TREE_TYPES = {**dict.fromkeys(REGULAR_MODES, "blob"), "120000": "blob", "160000": "commit"}
OBJECT_ID = re.compile(r"[0-9a-f]{40}(?:[0-9a-f]{24})?")
DIGEST = re.compile(r"[0-9a-f]{64}")
VERSION = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
MANIFEST_PATH = ".github/release/go-cutover-inputs.json"
ACCEPTANCE_PATH = ".github/release/go-cutover-acceptance.json"
VERSION_MIRROR = "cmd/cafleet/version.go"
FIRST_RELEASE = "cmd/cafleet/first_release.go"
RUST_REFERENCE_TEST_PATCH = ".github/checks/rust-reference-tests.patch"
CI_CHECKS = frozenset({RUST_REFERENCE_TEST_PATCH, ".github/checks/check-terminal-consumers.py"})
WORKFLOWS = frozenset(f".github/workflows/{name}.yml" for name in ("ci", "verify", "release", "bump"))
ROOT_INPUTS = frozenset({"go.mod", "go.sum", "VERSION", "mise.toml", ".bumpversion.toml"})
ASSET_ROOTS = frozenset({"skills", "presets", "extensions"})


def path_parts(path: str) -> list[str]:
    if not isinstance(path, str):
        raise ManifestError("path must be a UTF-8 string")
    try:
        path.encode("utf-8")
    except UnicodeError as exc:
        raise ManifestError(f"invalid UTF-8 path {path!r}") from exc
    parts = path.split("/")
    if (
        "\\" in path
        or re.match(r"^[A-Za-z]:", path)
        or any(ord(char) < 32 or 127 <= ord(char) < 160 for char in path)
        or any(part in ("", ".", "..") or part.casefold() == ".git" for part in parts)
    ):
        raise ManifestError(f"unsafe path {path!r}")
    return parts


def record_path(path: str, files: set[str], directories: set[str]) -> list[str]:
    parts = path_parts(path)
    if path in files:
        raise ManifestError(f"duplicate path {path!r}")
    if path in directories:
        raise ManifestError(f"file-directory collision at {path!r}")
    for end in range(1, len(parts)):
        parent = "/".join(parts[:end])
        if parent in files:
            raise ManifestError(f"file-directory collision at {parent!r} for {path!r}")
        directories.add(parent)
    files.add(path)
    return parts


def parse_tree_listing(raw: bytes) -> tuple[TreeEntry, ...]:
    if not raw:
        return ()
    if not raw.endswith(b"\0"):
        raise ManifestError("unterminated Git tree listing")
    entries = []
    files: set[str] = set()
    directories: set[str] = set()
    for record in raw[:-1].split(b"\0"):
        try:
            header, path_bytes = record.split(b"\t", 1)
            mode, kind, object_id = header.decode("ascii").split(" ")
            path = path_bytes.decode("utf-8")
        except (UnicodeError, ValueError) as exc:
            raise ManifestError(f"invalid Git tree record {record!r}") from exc
        record_path(path, files, directories)
        if TREE_TYPES.get(mode) != kind or not OBJECT_ID.fullmatch(object_id):
            raise ManifestError(f"invalid Git mode, type or object ID for {path!r}")
        entries.append(TreeEntry(path, mode, object_id))
    return tuple(entries)


def shipping_path(path: str, parts: list[str], mode: str) -> bool:
    if path in ROOT_INPUTS or path in WORKFLOWS or path in CI_CHECKS or path == "assets/schema.sql":
        return True
    if parts[0] == "assets":
        return (
            len(parts) > 1
            and parts[1] in ASSET_ROOTS
            and not any(part.startswith(".") for part in parts[2:])
        )
    if parts[:2] == [".github", "release"]:
        return path not in (MANIFEST_PATH, ACCEPTANCE_PATH) and not parts[-1].endswith("_test.py")
    if (len(parts) == 1 or parts[0] in {"cmd", "internal"}) and parts[-1].endswith(".go"):
        name = parts[-1]
        return (
            path != "cafleet_generated.go"
            and not name.startswith((".", "_"))
            and not name.endswith("_test.go")
        )
    return mode == "160000" and parts[0] in {"cmd", "internal"}


def select_inputs(entries: Iterable[TreeEntry]) -> tuple[TreeEntry, ...]:
    files: set[str] = set()
    directories: set[str] = set()
    selected = []
    for entry in entries:
        parts = record_path(entry.path, files, directories)
        if not isinstance(entry.object_id, str) or not OBJECT_ID.fullmatch(entry.object_id):
            raise ManifestError(f"invalid Git object ID for {entry.path!r}")
        if shipping_path(entry.path, parts, entry.mode):
            if entry.mode not in REGULAR_MODES:
                raise ManifestError(f"expected a regular Git blob at {entry.path!r}, mode {entry.mode!r}")
            selected.append(entry)
    return tuple(sorted(selected, key=lambda entry: entry.path.encode("utf-8")))


def read_entry(entry: TreeEntry, read_blob: Callable[[str], bytes]) -> bytes:
    try:
        data = read_blob(entry.object_id)
    except (LookupError, OSError, ManifestError) as exc:
        raise ManifestError(f"cannot read {entry.path!r}: {exc}") from exc
    if not isinstance(data, bytes):
        raise ManifestError(f"expected raw Git blob bytes for {entry.path!r}")
    return data


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def verify_versions(rust_version: str, go_version: str) -> None:
    for key, value in (("rust_version", rust_version), ("go_version", go_version)):
        if not isinstance(value, str) or not VERSION.fullmatch(value):
            raise ManifestError(f"{key} must be a canonical X.Y.Z version")
    major, minor, _ = rust_version.split(".")
    if go_version != f"{major}.{int(minor) + 1}.0":
        raise ManifestError("go_version must be the single minor bump of rust_version")


def inventory(
    entries: Iterable[TreeEntry], read_blob: Callable[[str], bytes], go_version: str,
) -> list[dict[str, str]]:
    records = []
    for entry in select_inputs(entries):
        data = read_entry(entry, read_blob)
        if entry.path == "VERSION" and data != (go_version + "\n").encode("ascii"):
            raise ManifestError("VERSION must contain go_version followed by one LF")
        records.append({"path": entry.path, "mode": entry.mode, "sha256": sha256(data)})
    if not any(record["path"] == "VERSION" for record in records):
        raise ManifestError("VERSION is absent from the selected Git tree")
    return records


def create_manifest(
    entries: Iterable[TreeEntry], read_blob: Callable[[str], bytes],
    *, rust_version: str, go_version: str, policy: ReleasePolicy,
) -> bytes:
    verify_versions(rust_version, go_version)
    document = {
        "format": 1,
        "rust_version": rust_version,
        "go_version": go_version,
        "targets": policy.targets,
        "build_options": policy.build_options,
        "toolchain_pins": policy.toolchain_pins,
        "files": inventory(entries, read_blob, go_version),
    }
    return (json.dumps(document, ensure_ascii=False, sort_keys=True, indent=2) + "\n").encode("utf-8")


def unique_json_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ManifestError(f"duplicate JSON key {key!r}")
        result[key] = value
    return result


def invalid_json_constant(value: str):
    raise ManifestError(f"invalid JSON constant {value!r}")


def require_object(value, field: str) -> dict:
    if not isinstance(value, dict):
        raise ManifestError(f"{field} must be a JSON object")
    return value


def decode_document(raw: bytes, label: str) -> dict:
    try:
        parsed = json.loads(
            raw.decode("utf-8"), object_pairs_hook=unique_json_object, parse_constant=invalid_json_constant,
        )
    except (UnicodeError, ValueError, RecursionError) as exc:
        raise ManifestError(f"invalid {label}: {exc}") from exc
    document = require_object(parsed, label)
    if type(document.get("format")) is not int or document["format"] != 1:
        raise ManifestError(f"{label}.format must be integer 1")
    return document


def require_digest(value, field: str) -> None:
    if not isinstance(value, str) or not DIGEST.fullmatch(value):
        raise ManifestError(f"{field} must be a lowercase SHA-256 digest")


def verify_inventory(records, actual: list[dict[str, str]]) -> None:
    if not isinstance(records, list):
        raise ManifestError("files must be a JSON array")
    by_path: dict[str, dict] = {}
    files: set[str] = set()
    directories: set[str] = set()
    for index, value in enumerate(records):
        record = require_object(value, f"files[{index}]")
        path = record.get("path")
        record_path(path, files, directories)
        mode = record.get("mode")
        if not isinstance(mode, str) or mode not in REGULAR_MODES:
            raise ManifestError(f"invalid mode for {path!r}")
        require_digest(record.get("sha256"), f"{path!r}.sha256")
        by_path[path] = record
    if list(by_path) != sorted(by_path, key=lambda path: path.encode("utf-8")):
        raise ManifestError("files must be sorted by UTF-8 path bytes")
    for current in actual:
        path = current["path"]
        recorded = by_path.pop(path, None)
        if recorded is None:
            raise ManifestError(f"selected path missing from manifest: {path!r}")
        if recorded != current:
            raise ManifestError(f"selected path differs from manifest: {path!r}")
    if by_path:
        raise ManifestError(f"manifest path absent from selected tree: {next(iter(by_path))!r}")


def verify_artifacts(value, policy: ReleasePolicy) -> None:
    artifacts = require_object(value, "artifacts")
    for mode, matrix in artifacts.items():
        targets = require_object(matrix, f"artifacts.{mode}")
        for target, values in targets.items():
            if target not in policy.targets:
                raise ManifestError(f"unknown artifact target {target!r} in {mode!r}")
            digests = require_object(values, f"artifacts.{mode}.{target}")
            for kind, digest in digests.items():
                require_digest(digest, f"artifacts.{mode}.{target}.{kind}")
    for mode, matrix in policy.required_artifacts.items():
        if mode not in artifacts:
            raise ManifestError(f"missing artifact build mode {mode!r}")
        for target, required in matrix.items():
            if target not in artifacts[mode]:
                raise ManifestError(f"missing artifact target {target!r} in {mode!r}")
            for kind in sorted(required):
                if kind not in artifacts[mode][target]:
                    raise ManifestError(f"missing artifact {kind!r} for {mode!r}/{target!r}")


def verify_records(manifest: bytes, acceptance: bytes, *, policy: ReleasePolicy) -> dict:
    document = decode_document(manifest, "manifest")
    evidence = decode_document(acceptance, "acceptance")
    rust_version = document.get("rust_version")
    go_version = document.get("go_version")
    verify_versions(rust_version, go_version)
    for field in ("targets", "build_options", "toolchain_pins"):
        if document.get(field) != getattr(policy, field):
            raise ManifestError(f"manifest.{field} differs from release policy")
    if evidence.get("manifest_sha256") != sha256(manifest):
        raise ManifestError("acceptance.manifest_sha256 differs from the manifest digest")
    for field in ("rust_version", "go_version"):
        if evidence.get(field) != document[field]:
            raise ManifestError(f"acceptance.{field} differs from the manifest")
    candidate = evidence.get("candidate_tree")
    if not isinstance(candidate, str) or not OBJECT_ID.fullmatch(candidate):
        raise ManifestError("acceptance.candidate_tree must be a Git object ID")
    gates = require_object(evidence.get("gates"), "acceptance.gates")
    for gate, status in gates.items():
        if not isinstance(status, str):
            raise ManifestError(f"gate {gate!r} must have a string result")
    for gate in sorted(policy.required_gates):
        if gates.get(gate) != "passed":
            raise ManifestError(f"required gate {gate!r} must explicitly pass")
    verify_artifacts(evidence.get("artifacts"), policy)
    return document


def verify_release(
    manifest: bytes, acceptance: bytes, entries: Iterable[TreeEntry],
    read_blob: Callable[[str], bytes], *, policy: ReleasePolicy,
) -> None:
    document = verify_records(manifest, acceptance, policy=policy)
    verify_inventory(document.get("files"), inventory(entries, read_blob, document["go_version"]))


def write_input(root_fd: int, entry: TreeEntry, data: bytes) -> None:
    directories = os.O_DIRECTORY | os.O_NOFOLLOW
    parts = entry.path.split("/")
    parent_fd = os.dup(root_fd)
    try:
        for part in parts[:-1]:
            try:
                os.mkdir(part, 0o755, dir_fd=parent_fd)
            except FileExistsError:
                pass
            child_fd = os.open(part, directories, dir_fd=parent_fd)
            os.close(parent_fd)
            parent_fd = child_fd
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
        fd = os.open(parts[-1], flags, 0o600, dir_fd=parent_fd)
        with os.fdopen(fd, "wb") as output:
            output.write(data)
            os.fchmod(output.fileno(), int(entry.mode, 8) & 0o777)
    except OSError as exc:
        raise ManifestError(f"cannot materialize {entry.path!r}: {exc}") from exc
    finally:
        os.close(parent_fd)


def materialize_inputs(
    entries: Iterable[TreeEntry], read_blob: Callable[[str], bytes], destination: Path,
) -> None:
    selected = select_inputs(entries)
    try:
        root_fd = os.open(destination, os.O_DIRECTORY | os.O_NOFOLLOW)
    except OSError as exc:
        raise ManifestError(f"destination must be an existing real directory: {destination}: {exc}") from exc
    try:
        if os.listdir(root_fd):
            raise ManifestError(f"destination must be empty: {destination}")
        inputs = [(entry, read_entry(entry, read_blob)) for entry in selected]
        for entry, data in inputs:
            write_input(root_fd, entry, data)
    finally:
        os.close(root_fd)


class GitTree:
    def __init__(self, repo: Path, revision: str):
        self.repo = repo
        tree = self.git("rev-parse", "--verify", "--end-of-options", f"{revision}^{{tree}}")
        tree_id = tree.decode("ascii").rstrip("\n")
        if not OBJECT_ID.fullmatch(tree_id):
            raise ManifestError(f"Git returned an invalid tree ID for {revision!r}")
        self.entries = parse_tree_listing(self.git("ls-tree", "--full-tree", "-r", "-z", tree_id))
        self.by_path = {entry.path: entry for entry in self.entries}

    def git(self, *args: str) -> bytes:
        result = subprocess.run(
            ["git", "--no-replace-objects", *args], cwd=self.repo,
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        if result.returncode:
            reason = result.stderr.decode("utf-8", errors="replace").strip()
            raise ManifestError(f"git {args[0]} failed: {reason}")
        return result.stdout

    def read_blob(self, object_id: str) -> bytes:
        return self.git("cat-file", "blob", object_id)

    def read_path(self, path: str) -> bytes:
        entry = self.by_path.get(path)
        if entry is None or entry.mode not in REGULAR_MODES:
            raise ManifestError(f"Git tree requires a regular blob at {path!r}")
        return read_entry(entry, self.read_blob)

    def read_text(self, path: str) -> str:
        try:
            return self.read_path(path).decode("utf-8")
        except UnicodeError as exc:
            raise ManifestError(f"{path!r} must be UTF-8") from exc


def tracked_version(tree: GitTree) -> str:
    raw = tree.read_text("VERSION")
    if not raw.endswith("\n") or not VERSION.fullmatch(raw[:-1]):
        raise ManifestError("VERSION must contain a canonical X.Y.Z version followed by one LF")
    return raw[:-1]


def verify_version_inputs(tree: GitTree, version: str) -> None:
    declaration = r"^const versionMajor, versionMinor, versionPatch = (.*)$"
    components = single_match(declaration, tree.read_text(VERSION_MIRROR), VERSION_MIRROR)
    if components != version.replace(".", ", "):
        raise ManifestError(f"{VERSION_MIRROR} does not match VERSION")
    bump = config_section(tree.read_text(".bumpversion.toml"), "tool.bumpversion")
    bump_version = single_match(r'^current_version *= *"([^"]+)" *$', bump, "tool.bumpversion.current_version")
    if bump_version != version:
        raise ManifestError(".bumpversion.toml current_version does not match VERSION")


def verify_approved_version(tree: GitTree, go_version: str) -> None:
    declaration = r"^const approvedMajor, approvedMinor, approvedPatch = (.*)$"
    components = single_match(declaration, tree.read_text(FIRST_RELEASE), FIRST_RELEASE)
    if components != go_version.replace(".", ", "):
        raise ManifestError(f"{FIRST_RELEASE} does not match the approved Go version")


def single_match(pattern: str, content: str, field: str) -> str:
    matches = re.findall(pattern, content, re.MULTILINE)
    if len(matches) != 1:
        raise ManifestError(f"expected one definition for {field}")
    return matches[0]


def config_section(content: str, name: str) -> str:
    pattern = rf"(?ms)^\[{re.escape(name)}\][ \t]*\n(.*?)(?=^\[|\Z)"
    return single_match(pattern, content, f"[{name}]")


def release_targets(workflow: str) -> dict[str, dict[str, str]]:
    targets = {}
    for definition in re.findall(r"^ *- target:([^\n]*)$", workflow, re.MULTILINE):
        label = definition.strip()
        match = re.fullmatch(r"(aarch64|x86_64)-(apple-darwin|unknown-linux-musl)", label)
        if match is None or label in targets:
            raise ManifestError(f"invalid or duplicate release workflow target {label!r}")
        arch, platform = match.groups()
        targets[label] = {
            "goos": "darwin" if platform == "apple-darwin" else "linux",
            "goarch": "arm64" if arch == "aarch64" else "amd64",
        }
    if not targets:
        raise ManifestError("release workflow has no package targets")
    return targets


def release_policy(tree: GitTree) -> ReleasePolicy:
    targets = release_targets(tree.read_text(".github/workflows/release.yml"))
    go_pin = single_match(r"^go ([0-9]+\.[0-9]+\.[0-9]+)$", tree.read_text("go.mod"), "go.mod Go pin")
    mise = tree.read_text("mise.toml")
    mise_pin = single_match(r'^"core:go" *= *"([^"]+)" *$', config_section(mise, "tools"), "mise Go pin")
    if go_pin != mise_pin:
        raise ManifestError("go.mod and mise.toml Go pins differ")
    bump = single_match(
        r"^ *pipx install bump-my-version==([0-9]+\.[0-9]+\.[0-9]+) *$",
        tree.read_text(".github/workflows/bump.yml"), "bump workflow toolchain pin",
    )
    build_options = {"CGO_ENABLED": "0", "GOTOOLCHAIN": "local"}
    build = config_section(mise, "tasks.go-build" if "[tasks.go-build]\n" in mise else "tasks.build")
    env = single_match(r"^env *= *\{([^\n]*)\} *$", build, "mise Go build environment")
    for option, value in build_options.items():
        observed = single_match(rf'(?:^|,) *{option} *= *"([^"]+)"', env, f"mise Go build {option}")
        if observed != value:
            raise ManifestError(f"mise.toml Go build must pin {option} to {value!r}")
    kinds = frozenset({"binary", "archive", "bottle"})
    return ReleasePolicy(
        targets=targets,
        build_options=build_options,
        toolchain_pins={"go": go_pin, "bump-my-version": bump},
        required_gates=frozenset({
            "go_matrix_darwin", "go_matrix_linux", "native_acceptance", "lookup_attachment",
            "paired_director_trace", "consumer_checks", "stripped_inputs", "cutover_rehearsal",
        }),
        required_artifacts={mode: dict.fromkeys(targets, kinds) for mode in ("full", "stripped")},
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Manage the Go cutover shipping inventory from a Git tree.")
    commands = parser.add_subparsers(dest="command", required=True)
    create = commands.add_parser("create", help="emit a shipping manifest")
    verify = commands.add_parser("verify", help="compare the reviewed records with shipping inputs")
    materialize = commands.add_parser("materialize", help="copy the selected blobs into an empty directory")
    for command in (create, verify, materialize):
        command.add_argument("--revision", required=True, metavar="REV")
        command.add_argument("--repo", type=Path, default=Path.cwd(), metavar="PATH")
    create.add_argument("--rust-version", required=True, metavar="X.Y.Z")
    create.add_argument("--output", type=Path, metavar="PATH", help="create this file instead of writing to stdout")
    verify.add_argument("--manifest", type=Path, metavar="PATH")
    verify.add_argument("--acceptance", type=Path, metavar="PATH")
    materialize.add_argument("destination", type=Path)
    args = parser.parse_args(argv)
    if args.command == "verify" and (args.manifest is None) != (args.acceptance is None):
        parser.error("verify requires --manifest and --acceptance together")
    try:
        tree = GitTree(args.repo, args.revision)
        if args.command == "materialize":
            materialize_inputs(tree.entries, tree.read_blob, args.destination)
            return 0
        version = tracked_version(tree)
        if args.command == "create":
            verify_versions(args.rust_version, version)
        verify_version_inputs(tree, version)
        verify_approved_version(tree, version)
        policy = release_policy(tree)
        if args.command == "create":
            result = create_manifest(
                tree.entries, tree.read_blob, rust_version=args.rust_version, go_version=version, policy=policy,
            )
            if args.output is None:
                sys.stdout.buffer.write(result)
            else:
                with args.output.open("xb") as output:
                    output.write(result)
        else:
            manifest = tree.read_path(MANIFEST_PATH) if args.manifest is None else args.manifest.read_bytes()
            acceptance = tree.read_path(ACCEPTANCE_PATH) if args.acceptance is None else args.acceptance.read_bytes()
            verify_release(manifest, acceptance, tree.entries, tree.read_blob, policy=policy)
    except (ManifestError, OSError) as exc:
        print(f"manifest: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
