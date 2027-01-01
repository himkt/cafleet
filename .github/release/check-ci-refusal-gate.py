#!/usr/bin/env python3
"""Exercise the CI refusal gate on private copies of verified cutover inputs."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import tempfile


VERSION = Path("VERSION")
MIRROR = Path("cmd/cafleet/version.go")
GENERATED = Path("cafleet_generated.go")
COMPONENTS = ("Major", "Minor", "Patch")
CANONICAL = rb"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)"
MIRROR_LINE = b"const versionMajor, versionMinor, versionPatch = "
MIRROR_NAMES = tuple("version" + part for part in COMPONENTS)
OTHER_NAMES = {
    "approved": tuple("approved" + part for part in COMPONENTS),
    "generated": tuple("cafleet.Version" + part for part in COMPONENTS),
}


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def version_tuple(raw):
    require(re.fullmatch(CANONICAL, raw) is not None, f"noncanonical version: {raw!r}")
    return tuple(int(part) for part in raw.split(b"."))


def read_mirror(source):
    declarations = re.findall(rb"^" + MIRROR_LINE + rb"([0-9]+), ([0-9]+), ([0-9]+)$", source, re.M)
    require(len(declarations) == 1, "expected one numeric version mirror declaration")
    return version_tuple(b".".join(declarations[0]))


def inspect_tree(root):
    result = {}
    for path in sorted(root.rglob("*")):
        kind = path.lstat().st_mode
        require(stat.S_ISDIR(kind) or stat.S_ISREG(kind), f"unexpected fixture file type: {path}")
        digest = hashlib.sha256(path.read_bytes()).hexdigest() if stat.S_ISREG(kind) else None
        result[path.relative_to(root)] = (kind, digest)
    return result


def run(root, env, *command):
    return subprocess.run(command, cwd=root, env=env, capture_output=True, timeout=180)


def succeed(process, stdout=b""):
    require(
        process.returncode == 0 and process.stdout == stdout and not process.stderr,
        f"expected success from {process.args!r}, got {process.returncode}, {process.stdout!r}, {process.stderr!r}",
    )


def checked_copy(source, destination):
    inventory = inspect_tree(source)
    shutil.copytree(source, destination)
    require(inspect_tree(destination) == inventory, f"copy changed fixture inventory: {source}")


def generated_version(source, version):
    raw = version.encode("ascii")
    expected = version_tuple(raw)
    emitted = re.findall(rb'^const Version = "([^"]+)"$', source, re.M)
    require(emitted == [raw], f"generated version = {emitted!r}, want {raw!r}")
    declarations = re.findall(rb"^const Version(?:Major|Minor|Patch)\b[^\n]*$", source, re.M)
    names = [b"Version" + part.encode("ascii") for part in COMPONENTS]
    values = [str(value).encode("ascii") for value in expected]
    tuple_declaration = b"const " + b", ".join(names) + b" = " + b", ".join(values)
    standalone = [b"const " + name + b" = " + value for name, value in zip(names, values)]
    require(declarations == [tuple_declaration] or declarations == standalone,
            f"generated numeric version declarations = {declarations!r}, want {tuple_declaration!r} or {standalone!r}")


def assertion_lines(root):
    comparisons = {}
    for path in (root / "cmd/cafleet").glob("*.go"):
        if path.name.endswith("_test.go"):
            continue
        for number, line in enumerate(path.read_text().splitlines(), 1):
            match = re.fullmatch(r"\s*var _ \[([\w.]+) - ([\w.]+)\]struct\{\}\s*", line)
            if match:
                operands = match.groups()
                require(operands not in comparisons, f"duplicate assertion for {operands}")
                comparisons[operands] = (path.relative_to(root).as_posix(), number)
    for names in OTHER_NAMES.values():
        for tracked, other in zip(MIRROR_NAMES, names):
            require((tracked, other) in comparisons, f"missing assertion {tracked} - {other}")
            require((other, tracked) in comparisons, f"missing assertion {other} - {tracked}")
    return comparisons


def expected_diagnostics(root, mirror, approved, generated):
    assertions = assertion_lines(root)
    expected = {}
    for kind, version in (("approved", approved), ("generated", generated)):
        for tracked, other, left, right in zip(MIRROR_NAMES, OTHER_NAMES[kind], mirror, version):
            if left != right:
                operands = (tracked, other) if left < right else (other, tracked)
                expected[assertions[operands]] = -abs(left - right)
    return expected


def assert_refusal(process, expected):
    require(process.returncode == 1 and not process.stdout, f"unexpected compiler exit: {process}")
    diagnostics = {}
    for line in process.stderr.decode("utf-8").splitlines():
        if line == "# github.com/himkt/cafleet/cmd/cafleet":
            continue
        match = re.fullmatch(
            r"(?:\./)?(cmd/cafleet/[^:]+\.go):(\d+):\d+: invalid array length .+ \(untyped int constant (-\d+)\)",
            line,
        )
        require(match is not None, f"unexpected compiler diagnostic: {line!r}")
        key = (match[1], int(match[2]))
        require(key not in diagnostics, f"repeated compiler diagnostic: {line!r}")
        diagnostics[key] = int(match[3])
    require(diagnostics == expected, f"assertion diagnostics = {diagnostics!r}, want {expected!r}")


def state_environment(root, shared):
    for name in ("home", "config", "data", "runtime", "state", "cache", "bin", "gopath", "tmp", "out"):
        (root / name).mkdir(mode=0o700, exist_ok=True)
    return {
        **shared,
        "HOME": str(root / "home"),
        "XDG_CONFIG_HOME": str(root / "config"),
        "XDG_DATA_HOME": str(root / "data"),
        "XDG_RUNTIME_DIR": str(root / "runtime"),
        "XDG_STATE_HOME": str(root / "state"),
        "XDG_CACHE_HOME": str(root / "cache"),
        "GOBIN": str(root / "bin"),
        "GOPATH": str(root / "gopath"),
        "TMPDIR": str(root / "tmp"),
    }


def probe_commands(go, tree, workspace, shared, seed, versions, expected):
    reference, approved = versions
    source_before = inspect_tree(tree)
    for name in ("build", "install-empty", "install-over-rust"):
        state = workspace / name
        checked_copy(seed, state)
        env = state_environment(state, shared)
        scratch_state = state.resolve()
        require(scratch_state.is_relative_to(workspace.resolve())
                and scratch_state.is_relative_to(Path("/tmp").resolve()),
                f"telemetry setup requires a private temporary case directory: {scratch_state}")
        for variable in ("HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_RUNTIME_DIR",
                         "XDG_STATE_HOME", "XDG_CACHE_HOME"):
            directory = Path(env[variable])
            require(directory.is_absolute() and directory.resolve().is_relative_to(scratch_state),
                    f"telemetry setup requires an isolated {variable}: {directory}")
        succeed(run(tree, env, go, "telemetry", "off"))
        installed = state / "bin/cafleet"
        build_output = state / "out/cafleet"
        if name == "install-over-rust":
            succeed(run(tree, env, installed, "--version"), f"cafleet {reference}\n".encode())
        else:
            installed.unlink()
        require(not build_output.exists(), "build output fixture must start empty")
        before = inspect_tree(state)
        if name == "build":
            command = (go, "build", "-o", build_output, "./cmd/cafleet")
            output = build_output
        else:
            command = (go, "install", "./cmd/cafleet")
            output = installed
        result = run(tree, env, *command)
        if expected:
            assert_refusal(result, expected)
            if name == "install-over-rust":
                succeed(run(tree, env, installed, "--version"), f"cafleet {reference}\n".encode())
            require(inspect_tree(state) == before, f"{name} changed private install state")
        else:
            succeed(result)
            succeed(run(tree, env, output, "--version"), f"cafleet {approved}\n".encode())
        require(inspect_tree(tree) == source_before, f"{name} modified source or generated inputs")
        print(json.dumps({"case": workspace.name, "command": name, "status": result.returncode,
                          "generated_sha256": source_before[GENERATED][1],
                          "diagnostics": [[*key, value] for key, value in sorted(expected.items())]}))


def probe_generator(go, tree, env, fixture, versions):
    reference, approved = versions
    base_version = (tree / VERSION).read_bytes()
    base_mirror = (tree / MIRROR).read_bytes()
    output = inspect_tree(tree)[GENERATED]
    produced = (tree / GENERATED).read_bytes()
    for case in fixture["production_mutations"]:
        if case["generator"] != "refuse":
            continue
        base = reference if case["from"] == "unbumped" else approved
        if base_version != base.encode() + b"\n":
            continue
        replacements = {"reference": reference, "approved": approved}
        changes = case.get("replace", {})
        changed_version = base_version
        changed_mirror = base_mirror
        offender = VERSION
        if "version" in changes:
            changed_version = replacements[changes["version"]].encode() + b"\n"
        if "mirror" in changes:
            old = MIRROR_LINE + b", ".join(base.encode().split(b"."))
            new = MIRROR_LINE + b", ".join(replacements[changes["mirror"]].encode().split(b"."))
            changed_mirror = base_mirror.replace(old, new, 1)
            require(changed_mirror != base_mirror, "mirror mutation didn't change input")
            offender = MIRROR
        if "version_bytes" in case:
            valid = approved.encode()
            if case["name"] == "version_leading_zero":
                major, minor, patch = valid.split(b".")
                valid = b".".join((major, b"0" + minor, patch))
            suffix = case["version_bytes"].encode()[len(fixture["synthetic_first_go"]):]
            if case["name"] == "version_leading_zero":
                suffix = b"\n"
            changed_version = valid + suffix
        (tree / VERSION).write_bytes(changed_version)
        (tree / MIRROR).write_bytes(changed_mirror)
        try:
            result = run(tree, env, go, "run", "./internal/cmd/genassets")
            diagnostic = result.stderr.decode("utf-8")
            require(result.returncode == 1 and not result.stdout and "genassets:" in diagnostic,
                    f"{case['name']} did not fail inside the generator: {result}")
            if "version_bytes" in case:
                require(str(offender) in diagnostic and "canonical" in diagnostic, diagnostic)
            else:
                require(str(MIRROR) in diagnostic, diagnostic)
            require((tree / GENERATED).read_bytes() == produced and inspect_tree(tree)[GENERATED] == output,
                    f"{case['name']} changed the existing generated file")
            print(json.dumps({"case": case["name"], "command": "generator", "status": result.returncode}))
        finally:
            (tree / VERSION).write_bytes(base_version)
            (tree / MIRROR).write_bytes(base_mirror)


def exercise(args, scratch):
    manifest = json.loads(args.manifest.read_bytes())
    versions = manifest["rust_version"], manifest["go_version"]
    reference, approved = (version_tuple(value.encode()) for value in versions)
    require(approved == (reference[0], reference[1] + 1, 0), "manifest versions must differ by one minor bump")
    fixture = json.loads(Path(__file__).with_name("build-guard-fixtures.json").read_bytes())
    cache = scratch / "go-cache"
    cache.mkdir()
    shared = {
        "PATH": os.defpath,
        "GOCACHE": str(cache),
        "GOMODCACHE": str(args.modules),
        "GOENV": "off",
        "GOWORK": "off",
        "GOTOOLCHAIN": "local",
        "CGO_ENABLED": "0",
        "GOFLAGS": "-mod=readonly",
        "GOPROXY": "off",
        "GOSUMDB": "off",
        "LC_ALL": "C",
    }
    command_state = scratch / "generator-state"
    command_state.mkdir()
    env = state_environment(command_state, shared)
    toolchain = run(scratch, env, args.go, "version")
    require(toolchain.returncode == 0 and not toolchain.stderr
            and toolchain.stdout.startswith(b"go version go1.27.5 "), f"unexpected Go toolchain: {toolchain}")
    for required in ("home", "config", "data", "runtime", "bin/cafleet"):
        require((args.rust_state / required).exists(), f"missing Rust install fixture: {required}")
    require(not args.database.is_absolute() and ".." not in args.database.parts,
            "database fixture path must be relative to the private install seed")
    for suffix in ("", "-wal", "-shm"):
        fixture_path = args.rust_state / (str(args.database) + suffix)
        require(fixture_path.is_file(), f"missing frozen database fixture file: {fixture_path}")
    for anchored, version, expected in ((args.unbumped, versions[0], reference), (args.bumped, versions[1], approved)):
        require((anchored / VERSION).read_bytes() == version.encode() + b"\n", "wrong cutover VERSION")
        require(read_mirror((anchored / MIRROR).read_bytes()) == expected, "wrong checked-in numeric mirror")
        assertion_lines(anchored)

    origins = []
    for name, input_tree, version in zip(("unbumped", "bumped"), (args.unbumped, args.bumped), versions):
        origin = scratch / name
        checked_copy(input_tree, origin)
        require(not (origin / GENERATED).exists(), "selector input must omit generated source")
        succeed(run(origin, env, args.go, "run", "./internal/cmd/genassets"))
        generated_version((origin / GENERATED).read_bytes(), version)
        origins.append(origin)
        probe_generator(args.go, origin, env, fixture, versions)

    for name, receiver, origin, mirror, generated in (
        ("approved-fresh", origins[1], origins[1], approved, approved),
        ("unbumped-fresh", origins[0], origins[0], reference, reference),
        ("unbumped-with-bumped-output", origins[0], origins[1], reference, approved),
        ("bumped-with-unbumped-output", origins[1], origins[0], approved, reference),
    ):
        workspace = scratch / name
        workspace.mkdir()
        tree = workspace / "source"
        checked_copy(receiver, tree)
        shutil.copyfile(origin / GENERATED, tree / GENERATED)
        expected = expected_diagnostics(tree, mirror, approved, generated)
        require(bool(expected) == (name != "approved-fresh"), f"wrong expected compiler outcome for {name}")
        probe_commands(args.go, tree, workspace, shared, args.rust_state, versions, expected)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--go", type=Path, required=True, help="absolute pinned Go executable")
    parser.add_argument("--modules", type=Path, required=True, help="private prepopulated module cache")
    parser.add_argument("--unbumped", type=Path, required=True, help="verified selector output at last Rust release")
    parser.add_argument("--bumped", type=Path, required=True, help="verified selector output after one minor bump")
    parser.add_argument("--manifest", type=Path, required=True, help="accepted release manifest")
    parser.add_argument("--rust-state", type=Path, required=True, help="private Rust install with bin, home and XDG roots")
    parser.add_argument("--database", type=Path, required=True, help="database path relative to the Rust install fixture")
    args = parser.parse_args()
    for name, value in vars(args).items():
        if name == "database":
            continue
        if not value.is_absolute() or not value.exists():
            parser.error(f"--{name.replace('_', '-')} must be an existing absolute path")
    with tempfile.TemporaryDirectory(prefix="cafleet-ci-guard-", dir="/tmp") as work:
        exercise(args, Path(work).resolve())


if __name__ == "__main__":
    main()
