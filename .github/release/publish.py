from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

import manifest


def gh(*args: str) -> bytes:
    return subprocess.check_output(["gh", *args])


def digest(path: Path) -> str:
    checksum = hashlib.sha256()
    with path.open("rb") as file:
        for chunk in iter(lambda: file.read(1 << 20), b""):
            checksum.update(chunk)
    return checksum.hexdigest()


def collect_packages(root: Path, evidence: list[dict[str, str]]) -> dict[str, tuple[Path, str]]:
    packages = {}
    for row in evidence:
        directory = root / f"release-package-{row['Target']}"
        for name, checksum in (
            (row["ArchiveName"], row["ArchiveSHA256"]), (row["BottleName"], row["BottleSHA256"]),
        ):
            if Path(name).name != name or not name.endswith(".tar.gz"):
                raise manifest.ManifestError(f"invalid release package name {name!r}")
            path = directory / name
            if name in packages or digest(path) != checksum:
                raise manifest.ManifestError(f"duplicate or changed release package {name!r}")
            packages[name] = path, checksum
    if not packages:
        raise manifest.ManifestError("release evidence contains no packages")
    return packages


def checked_release(release: dict, version: str, revision: str) -> dict:
    if release["tag_name"] != version or release["target_commitish"] != revision or release["prerelease"]:
        raise manifest.ManifestError("release tag or target revision differs from verified inputs")
    return release


def matching_releases(endpoint: str, version: str) -> list[dict]:
    pages = json.loads(gh("api", "--paginate", "--slurp", endpoint))
    return [item for page in pages for item in page if item["tag_name"] == version]


def check_tag(repo: str, version: str, revision: str, required: bool = False) -> None:
    git = f"repos/{repo}/git"
    refs = json.loads(gh("api", f"{git}/matching-refs/tags/{version}"))
    target = next((item["object"] for item in refs if item["ref"] == f"refs/tags/{version}"), None)
    if target is None and not required:
        return
    while target is not None and target["type"] == "tag":
        target = json.loads(gh("api", f"{git}/tags/{target['sha']}"))["object"]
    if target is None or target["type"] != "commit" or target["sha"] != revision:
        raise manifest.ManifestError("release Git tag does not resolve to the verified revision")


def publish(repo: str, version: str, revision: str, packages: dict[str, tuple[Path, str]]) -> None:
    endpoint = f"repos/{repo}/releases"
    check_tag(repo, version, revision)
    matching = matching_releases(endpoint, version)
    if len(matching) > 1:
        raise manifest.ManifestError(f"multiple releases for version {version}")
    if not matching:
        gh("release", "create", version, "--repo", repo, "--draft", "--target", revision,
           "--title", version, "--generate-notes")
        matching = matching_releases(endpoint, version)
        if len(matching) != 1:
            raise manifest.ManifestError(f"could not identify the newly created draft {version}")
    release = checked_release(matching[0], version, revision)
    existing = [asset["name"] for asset in release["assets"]]
    if len(existing) != len(set(existing)) or not set(existing).issubset(packages):
        raise manifest.ManifestError("release has duplicate or unexpected assets")
    if release["draft"]:
        paths = [str(path) for path, _ in packages.values()]
        gh("release", "upload", version, *paths, "--repo", repo, "--clobber")
    current = checked_release(json.loads(gh("api", f"{endpoint}/{release['id']}")), version, revision)
    if sorted(asset["name"] for asset in current["assets"]) != sorted(packages):
        raise manifest.ManifestError("uploaded assets do not cover the verified release packages")
    with TemporaryDirectory() as temporary:
        gh("release", "download", version, "--repo", repo, "--dir", temporary, "--pattern", "*.tar.gz")
        for name, (_, expected) in packages.items():
            if digest(Path(temporary) / name) != expected:
                raise manifest.ManifestError(f"uploaded asset {name!r} differs from the verified package")
    if current["draft"]:
        check_tag(repo, version, revision)
        gh("release", "edit", version, "--repo", repo, "--draft=false")
    check_tag(repo, version, revision, required=True)


def main() -> int:
    parser = argparse.ArgumentParser(description="Record package evidence and publish a verified release.")
    parser.add_argument("--version", required=True)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--packages", type=Path, required=True)
    parser.add_argument("--verified", type=Path, required=True)
    commands = parser.add_subparsers(dest="command", required=True)
    record = commands.add_parser("record", help="print fresh and accepted artifact checksums")
    record.add_argument("--acceptance", type=Path, required=True)
    upload = commands.add_parser("publish", help="upload, verify and publish both artifact formats")
    upload.add_argument("--repo", required=True)
    args = parser.parse_args()
    try:
        if not manifest.VERSION.fullmatch(args.version) or not manifest.OBJECT_ID.fullmatch(args.revision):
            raise manifest.ManifestError("publication requires a canonical version and exact Git revision")
        evidence = json.loads(args.verified.read_bytes())
        packages = collect_packages(args.packages, evidence)
        if args.command == "record":
            acceptance = json.loads(args.acceptance.read_bytes())
            if acceptance["go_version"] != args.version:
                raise manifest.ManifestError("release version differs from acceptance")
            print(json.dumps({
                "version": args.version, "revision": args.revision,
                "rehearsal": acceptance["artifacts"], "release": {
                    row["Target"]: {
                        "binary": row["ExecutableSHA256"], "archive": row["ArchiveSHA256"],
                        "bottle": row["BottleSHA256"],
                    } for row in evidence
                },
            }, indent=2))
        else:
            publish(args.repo, args.version, args.revision, packages)
    except (manifest.ManifestError, OSError, ValueError, KeyError, subprocess.CalledProcessError) as exc:
        print(f"publish: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
