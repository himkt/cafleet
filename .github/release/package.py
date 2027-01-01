from __future__ import annotations

import argparse
import gzip
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tarfile

import manifest


WORKFLOW = Path(".github/workflows/release.yml")
VERSION = re.compile(rb"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}\n")


def registry(source: Path) -> list[dict[str, str]]:
    workflow = (source / WORKFLOW).read_text(encoding="utf-8")
    targets = manifest.release_targets(workflow)
    rows = re.findall(
        r"(?m)^([ ]*)- target:[ ]+([^\n ]+)[ ]*\n\1[ ]{2}bottle_tag:[ ]+([a-z0-9_]+)[ ]*$",
        workflow,
    )
    if [target for _, target, _ in rows] != list(targets):
        raise manifest.ManifestError("each release target requires a bottle_tag immediately below it")
    if len({tag for _, _, tag in rows}) != len(rows):
        raise manifest.ManifestError("release matrix repeats a bottle tag")
    return [
        {"target": target, "bottle_tag": tag, **targets[target]}
        for _, target, tag in rows
    ]


def write_package(path: Path, executable: Path, member: str, directories: tuple[str, ...] = ()) -> None:
    with path.open("xb") as output, gzip.GzipFile(fileobj=output, mode="wb", mtime=0, filename="") as compressed:
        with tarfile.open(mode="w|", fileobj=compressed, format=tarfile.USTAR_FORMAT) as archive:
            for name in directories:
                directory = tarfile.TarInfo(name)
                directory.type = tarfile.DIRTYPE
                directory.mode = 0o755
                archive.addfile(directory)
            with executable.open("rb") as source:
                entry = tarfile.TarInfo(member)
                entry.mode = 0o755
                entry.size = executable.stat().st_size
                archive.addfile(entry, source)


def check_binary(executable: Path, target: dict[str, str], version: str) -> None:
    metadata = subprocess.check_output(["go", "version", "-m", executable], text=True)
    expected = {
        "path\tgithub.com/himkt/cafleet/cmd/cafleet",
        f"build\tGOOS={target['goos']}",
        f"build\tGOARCH={target['goarch']}",
        "build\tCGO_ENABLED=0",
    }
    if not expected.issubset({line.strip() for line in metadata.splitlines()}):
        raise manifest.ManifestError(f"wrong Go build settings for {target['target']}: {metadata}")
    host_os, host_arch = subprocess.check_output(
        ["go", "env", "GOHOSTOS", "GOHOSTARCH"], text=True,
    ).splitlines()
    if (host_os, host_arch) == (target["goos"], target["goarch"]):
        actual = subprocess.check_output([executable, "--version"])
        if actual != f"cafleet {version}\n".encode():
            raise manifest.ManifestError(f"incorrect native version: {actual!r}")


def version_at(source: Path) -> str:
    raw = (source / "VERSION").read_bytes()
    if not VERSION.fullmatch(raw):
        raise manifest.ManifestError("VERSION must contain one canonical X.Y.Z line")
    return raw[:-1].decode("ascii")


def filenames(version: str, target: dict[str, str]) -> tuple[str, str, str]:
    return (
        "cafleet",
        f"cafleet-v{version}-{target['target']}.tar.gz",
        f"cafleet-{version}.{target['bottle_tag']}.bottle.tar.gz",
    )


def package(source: Path, label: str, output: Path, transfer: Path | None) -> None:
    target = next((row for row in registry(source) if row["target"] == label), None)
    if target is None:
        raise manifest.ManifestError(f"unknown release target {label!r}")
    version = version_at(source)
    binary_name, archive_name, bottle_name = filenames(version, target)
    output.mkdir()
    executable = output / binary_name
    build_cli(source, target, executable)
    check_binary(executable, target, version)
    write_package(output / archive_name, executable, "cafleet")
    keg = f"cafleet/{version}"
    write_package(
        output / bottle_name,
        executable, f"{keg}/bin/cafleet", ("cafleet", keg, f"{keg}/bin"),
    )
    if transfer is not None:
        with tarfile.open(transfer, "x", format=tarfile.USTAR_FORMAT) as archive:
            for name in (binary_name, archive_name, bottle_name):
                archive.add(output / name, arcname=name, recursive=False)


def assemble(source: Path, downloads: Path, output: Path) -> None:
    targets = registry(source)
    version = version_at(source)
    expected = {f"release-package-{row['target']}" for row in targets}
    if {entry.name for entry in downloads.iterdir()} != expected:
        raise manifest.ManifestError("artifact directories differ from the release matrix")
    output.mkdir()
    for target in targets:
        directory = f"release-package-{target['target']}"
        downloaded = downloads / directory
        if downloaded.is_symlink() or {entry.name for entry in downloaded.iterdir()} != {"package.tar"}:
            raise manifest.ManifestError(f"invalid transfer artifact directory {directory}")
        transfer = downloaded / "package.tar"
        if not stat.S_ISREG(transfer.lstat().st_mode):
            raise manifest.ManifestError(f"invalid transfer artifact {transfer}")
        names = set(filenames(version, target))
        destination = output / directory
        destination.mkdir()
        with tarfile.open(transfer, "r:") as archive:
            for entry in archive:
                if entry.name not in names or not entry.isreg() or entry.linkname:
                    raise manifest.ManifestError(f"invalid transfer member {entry.name!r}")
                if entry.name == "cafleet" and not entry.mode & 0o100:
                    raise manifest.ManifestError(f"transfer executable lacks owner execute permission: {directory}")
                path = destination / entry.name
                with archive.extractfile(entry) as data, path.open("xb") as file:
                    shutil.copyfileobj(data, file)
                path.chmod(0o755 if entry.name == "cafleet" else 0o644)
                names.remove(entry.name)
        if names:
            raise manifest.ManifestError(f"incomplete transfer artifact {directory}")


def build_cli(source: Path, target: dict[str, str], executable: Path) -> None:
    env = dict(os.environ, CGO_ENABLED="0", GOTOOLCHAIN="local")
    env.pop("GOOS", None)
    env.pop("GOARCH", None)
    subprocess.run(["go", "run", "./internal/cmd/genassets"], cwd=source, env=env, check=True)
    env.update(GOOS=target["goos"], GOARCH=target["goarch"])
    subprocess.run(["sh", ".github/release/build-cli.sh", executable], cwd=source, env=env, check=True)


def main() -> int:
    parser = argparse.ArgumentParser(description="Package guarded Go release executables.")
    parser.add_argument("--source", type=Path, default=Path.cwd())
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("registry", help="print the release target registry as JSON")
    commands.add_parser("version", help="print the canonical version")
    build = commands.add_parser("build", help="cross-build and package a target")
    build.add_argument("--target", required=True)
    build.add_argument("--output", type=Path, required=True)
    build.add_argument("--transfer", type=Path, help="create a job transfer tar that preserves executable mode")
    collect = commands.add_parser("assemble", help="materialize the matrix job artifacts for verification")
    collect.add_argument("--downloads", type=Path, required=True)
    collect.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    try:
        source = args.source.resolve()
        if args.command == "registry":
            print(json.dumps(registry(source), separators=(",", ":")))
        elif args.command == "version":
            print(version_at(source))
        elif args.command == "build":
            package(source, args.target, args.output.absolute(), args.transfer)
        else:
            assemble(source, args.downloads, args.output)
    except (manifest.ManifestError, OSError, subprocess.CalledProcessError, tarfile.TarError) as exc:
        print(f"package: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
