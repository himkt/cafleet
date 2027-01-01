from __future__ import annotations

from contextlib import closing
import os
from pathlib import Path
import platform
import shutil
import sqlite3
import subprocess
import sys
import tarfile
import tempfile

import manifest


SCRIPT_DIR = Path(__file__).resolve().parent
BUMP_FILES = {".bumpversion.toml", "VERSION", manifest.VERSION_MIRROR}
PREVIOUS_RELEASE = "0.47.1"
PREVIOUS_ARCHIVES = {
    ("Darwin", "arm64"): ("aarch64-apple-darwin", "130c2713a6b30fc1f7df84705b150e891763d346517cd8528a42161d5929518a"),
    ("Linux", "x86_64"): ("x86_64-unknown-linux-musl", "e171c32240a93371db07a48b95076d2f1ce7ee0e66fbe8281412f7f64050295c"),
    ("Linux", "aarch64"): ("aarch64-unknown-linux-musl", "73075ff2d8e6fb5524646a0da6c426f8304dcc0d4386fc0beaced2a4b748fa81"),
}


def run(repo: Path, *args, env=None, capture=False) -> bytes:
    result = subprocess.run(args, cwd=repo, env=env, check=True, stdout=subprocess.PIPE if capture else None)
    return result.stdout


def git(repo: Path, *args: str) -> bytes:
    return run(repo, "git", "--no-replace-objects", *args, capture=True)


def revision_id(value: str, field: str) -> str:
    if not manifest.OBJECT_ID.fullmatch(value):
        raise manifest.ManifestError(f"{field} must be an exact Git commit ID")
    return value


def checkout_private(source: Path, revision: str, destination: Path) -> None:
    destination.mkdir(mode=0o700)
    git(destination, "init", "--quiet")
    git(destination, "fetch", "--quiet", "--depth=1", "--no-tags", str(source), revision)
    git(destination, "checkout", "--quiet", "--detach", revision)
    verify_checkout(destination, revision)
    run(destination, "mise", "trust", str(destination / "mise.toml"))


def verify_checkout(repo: Path, revision: str) -> None:
    if git(repo, "rev-parse", "--verify", "HEAD").strip() != revision.encode("ascii"):
        raise manifest.ManifestError("checkout is not the requested commit")
    git(repo, "diff", "--exit-code", "HEAD", "--")


def require_bump_diff(repo: Path, before: str, after: str) -> None:
    changed = {
        name.decode("utf-8")
        for name in git(repo, "diff", "--no-renames", "--name-only", "-z", before, after, "--").split(b"\0")
        if name
    }
    if changed != BUMP_FILES:
        raise manifest.ManifestError(f"minor bump changed {sorted(changed)!r}; expected {sorted(BUMP_FILES)!r}")


def check_first_bump(repo: Path, revision: str, rust_version: str, go_version: str, *, required: bool) -> None:
    parent = git(repo, "rev-parse", "--verify", f"{revision}^1").decode("ascii").strip()
    parent_tree = manifest.GitTree(repo, parent)
    previous = manifest.tracked_version(parent_tree)
    if previous == rust_version:
        if os.environ.get("GITHUB_EVENT_NAME") == "pull_request" and not required:
            raise manifest.ManifestError("only a same-repository bump PR can advance the first Go version")
        manifest.verify_version_inputs(parent_tree, rust_version)
        manifest.verify_approved_version(parent_tree, go_version)
        require_bump_diff(repo, parent, revision)
    elif required:
        raise manifest.ManifestError("a release requires the first minor bump from the Rust version")
    elif previous != go_version:
        raise manifest.ManifestError(f"first parent VERSION {previous!r} is outside the accepted version pair")


def prime_bumped_copy(repo: Path, revision: str, scratch: Path, policy: manifest.ReleasePolicy) -> tuple[Path, str]:
    copy = scratch / "next"
    checkout_private(repo, revision, copy)
    tools = scratch / "tools"
    run(copy, sys.executable, "-m", "venv", tools)
    pin = policy.toolchain_pins["bump-my-version"]
    run(copy, tools / "bin/python", "-m", "pip", "install", "--disable-pip-version-check", f"bump-my-version=={pin}")
    git(copy, "config", "--local", "user.name", "CAFleet cutover CI")
    git(copy, "config", "--local", "user.email", "cafleet-cutover@localhost")
    run(copy, tools / "bin/bump-my-version", "bump", "minor")
    bumped = git(copy, "rev-parse", "--verify", "HEAD").decode("ascii").strip()
    if git(copy, "rev-parse", "--verify", "HEAD^1").decode("ascii").strip() != revision:
        raise manifest.ManifestError("rehearsal must create one local minor bump commit")
    require_bump_diff(copy, revision, bumped)
    verify_checkout(copy, bumped)
    return copy, bumped


def go_environment(modules: Path) -> dict[str, str]:
    return {
        **os.environ,
        "CGO_ENABLED": "0",
        "GOENV": "off",
        "GOFLAGS": "-mod=readonly",
        "GOMODCACHE": str(modules),
        "GOTOOLCHAIN": "local",
        "GOWORK": "off",
    }


def run_go(repo: Path, *args: str, env: dict[str, str], capture=False) -> bytes:
    return run(repo, "mise", "exec", "--", "go", *args, env=env, capture=capture)


def full_go_checks(repo: Path, env: dict[str, str]) -> None:
    for task in ("build", "test", "lint", "typecheck"):
        run(repo, "mise", f"//:{task}", env=env)
    run(repo, "mise", "//:go-race", env={**env, "CGO_ENABLED": "1"})


def install_previous_release(destination: Path) -> None:
    host = platform.system(), platform.machine()
    if host not in PREVIOUS_ARCHIVES:
        raise manifest.ManifestError(f"no verified installation fixture for {host}")
    target, digest = PREVIOUS_ARCHIVES[host]
    archive = destination.parent / "previous.tar.gz"
    url = f"https://github.com/himkt/cafleet/releases/download/{PREVIOUS_RELEASE}/cafleet-v{PREVIOUS_RELEASE}-{target}.tar.gz"
    run(destination.parent, "curl", "--fail", "--silent", "--show-error", "--location", "--proto", "=https",
        "--retry", "3", "--max-time", "90", "--output", archive, url)
    if manifest.sha256(archive.read_bytes()) != digest:
        raise manifest.ManifestError("previous release archive digest mismatch")
    with tarfile.open(archive, "r:gz") as package:
        members = package.getmembers()
        if len(members) != 1 or members[0].name != "cafleet" or not members[0].isfile():
            raise manifest.ManifestError("expected one regular cafleet executable")
        with package.extractfile(members[0]) as binary, destination.open("xb") as output:
            shutil.copyfileobj(binary, output)
    destination.chmod(0o700)
    archive.unlink()


def rust_seed(scratch: Path) -> tuple[Path, Path]:
    seed = scratch / "rust-install"
    destinations = {"HOME": "home", "XDG_CONFIG_HOME": "config", "XDG_DATA_HOME": "data",
                    "XDG_RUNTIME_DIR": "runtime", "CLAUDE_CONFIG_DIR": "claude", "CODEX_HOME": "codex",
                    "OPENCODE_CONFIG_DIR": "opencode", "TMPDIR": "tmp"}
    env = {"PATH": os.defpath, "LC_ALL": "C"}
    for variable, dirname in destinations.items():
        directory = seed / dirname
        directory.mkdir(mode=0o700, parents=True)
        env[variable] = str(directory)
    installed = seed / "bin/cafleet"
    installed.parent.mkdir(mode=0o700)
    install_previous_release(installed)
    database = Path("data/cafleet.db")
    run(seed, installed, "--database-url", f"sqlite:///{seed / database}", "setup", "--coding-agent", "codex", env=env)
    return seed, database


def refusal_gate(
    repo: Path, beginning: manifest.GitTree, bumped: manifest.GitTree, manifest_bytes: bytes,
    scratch: Path, env: dict[str, str],
) -> None:
    copies = []
    for name, tree in (("selected-rust", beginning), ("selected-go", bumped)):
        destination = scratch / name
        destination.mkdir(mode=0o700)
        manifest.materialize_inputs(tree.entries, tree.read_blob, destination)
        copies.append(destination)
    reviewed = scratch / "accepted-manifest.json"
    reviewed.write_bytes(manifest_bytes)
    tool = run(
        repo, "mise", "which", "go", env=env, capture=True,
    ).decode("utf-8").strip()
    seed, database = rust_seed(scratch)
    with closing(sqlite3.connect(seed / database)) as database_conn:
        if database_conn.execute("PRAGMA journal_mode=WAL").fetchone() != ("wal",):
            raise manifest.ManifestError("Rust install seed requires SQLite WAL mode")
        database_conn.execute("PRAGMA wal_autocheckpoint=0")
        user_version = database_conn.execute("PRAGMA user_version").fetchone()[0]
        database_conn.execute(f"PRAGMA user_version={user_version}")
        run(
            repo, sys.executable, SCRIPT_DIR / "check-ci-refusal-gate.py",
            "--go", tool, "--modules", env["GOMODCACHE"], "--unbumped", copies[0],
            "--bumped", copies[1], "--manifest", reviewed, "--rust-state", seed, "--database", database,
        )


def verify(repo: Path, revision: str, require_bumped: bool, scratch: Path, *, draft: bool) -> None:
    verify_checkout(repo, revision)
    tree = manifest.GitTree(repo, revision)
    policy = manifest.release_policy(tree)
    current = manifest.tracked_version(tree)
    manifest.verify_version_inputs(tree, current)
    env = go_environment(scratch / "modules")
    records = {manifest.MANIFEST_PATH, manifest.ACCEPTANCE_PATH}
    rehearsal = draft and not require_bumped and records.isdisjoint(tree.by_path)
    if rehearsal:
        rust_version = PREVIOUS_RELEASE
    else:
        manifest_bytes = tree.read_path(manifest.MANIFEST_PATH)
        acceptance = tree.read_path(manifest.ACCEPTANCE_PATH)
        document = manifest.verify_records(manifest_bytes, acceptance, policy=policy)
        rust_version, go_version = document["rust_version"], document["go_version"]
        manifest.verify_approved_version(tree, go_version)
        if current == go_version:
            manifest.verify_release(manifest_bytes, acceptance, tree.entries, tree.read_blob, policy=policy)
            check_first_bump(repo, revision, rust_version, go_version, required=require_bumped)
            full_go_checks(repo, env)
            return
    if current != rust_version or rust_version != PREVIOUS_RELEASE or require_bumped:
        raise manifest.ManifestError(f"checkout VERSION {current!r} is ineligible for this CI route")
    copy, bumped_revision = prime_bumped_copy(repo, revision, scratch, policy)
    bumped = manifest.GitTree(copy, bumped_revision)
    if rehearsal:
        go_version = manifest.tracked_version(bumped)
        manifest.verify_approved_version(tree, go_version)
        manifest_bytes = manifest.create_manifest(
            bumped.entries, bumped.read_blob, rust_version=rust_version, go_version=go_version, policy=policy,
        )
        print(f"Draft rehearsal only. Unreviewed inventory SHA-256 {manifest.sha256(manifest_bytes)}", flush=True)
    else:
        manifest.verify_release(manifest_bytes, acceptance, bumped.entries, bumped.read_blob, policy=policy)
    manifest.verify_version_inputs(bumped, go_version)
    run_go(copy, "mod", "download", env=env)
    verify_checkout(copy, bumped_revision)
    refusal_gate(repo, tree, bumped, manifest_bytes, scratch, env)
    full_go_checks(copy, env)


def main() -> int:
    try:
        revision = revision_id(os.environ.get("CAFLEET_CI_REVISION", ""), "revision")
        require_bumped = os.environ.get("CAFLEET_CI_REQUIRE_BUMPED", "false")
        if require_bumped not in ("true", "false"):
            raise manifest.ManifestError("require_bumped must be true or false")
        with tempfile.TemporaryDirectory(prefix="cafleet-cutover-ci-", dir="/tmp") as temp:
            verify(Path.cwd(), revision, require_bumped == "true", Path(temp).resolve(),
                   draft=os.environ.get("CAFLEET_CI_DRAFT") == "true")
    except (OSError, ValueError, subprocess.CalledProcessError, sqlite3.Error, tarfile.TarError) as exc:
        print(f"verify-ci: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
