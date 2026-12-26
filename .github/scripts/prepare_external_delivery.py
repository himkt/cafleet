#!/usr/bin/env python3
"""Resolve the prior published binary and pin inputs before collecting traces."""

import argparse
import json
from pathlib import Path
import re
import subprocess
import tomllib

from collect_external_delivery import canonical, digest, prior_executable, require, stable_version


TARGET = "aarch64-apple-darwin"


def select_prior(releases, candidate_version):
    candidate = stable_version(candidate_version)
    eligible = []
    for release in releases:
        if release["draft"] or release["prerelease"]:
            continue
        tag = release["tag_name"]
        version = tag.removeprefix("v")
        if re.fullmatch(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", version):
            parsed = stable_version(version)
            if parsed < candidate:
                eligible.append((parsed, version, release))
    require(eligible, f"no published stable release precedes {candidate_version}")
    latest = max(parsed for parsed, _, _ in eligible)
    matches = [(version, release) for parsed, version, release in eligible if parsed == latest]
    require(len(matches) == 1, f"multiple published tags for prior stable version {latest}")
    (version, release), = matches
    asset_name = f"cafleet-v{version}-{TARGET}.tar.gz"
    assets = [asset for asset in release["assets"] if asset["name"] == asset_name]
    require(len(assets) == 1, f"expected one published asset named {asset_name}")
    asset_digest = assets[0]["digest"]
    require(isinstance(asset_digest, str) and re.fullmatch(r"sha256:[0-9a-f]{64}", asset_digest),
            f"missing or invalid published digest for {asset_name}")
    return version, release["tag_name"], asset_name, asset_digest.removeprefix("sha256:")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--prior-archive", type=Path, required=True)
    args = parser.parse_args()
    with args.manifest.open("rb") as manifest:
        candidate_version = tomllib.load(manifest)["package"]["version"]
    candidate_sha256 = digest(args.candidate.read_bytes())
    pages = json.loads(subprocess.check_output([
        "gh", "api", f"repos/{args.repo}/releases?per_page=100", "--paginate", "--slurp",
    ]))
    version, tag, asset, archive_sha256 = select_prior(
        (release for page in pages for release in page), candidate_version,
    )
    subprocess.run([
        "gh", "release", "download", tag, "--repo", args.repo, "--pattern", asset,
        "--output", str(args.prior_archive),
    ], check=True)
    executable_sha256 = digest(prior_executable(args.prior_archive, archive_sha256))
    print(canonical({
        "platform": {"os": "darwin", "arch": "arm64"},
        "candidate": {"version": candidate_version, "sha256": candidate_sha256},
        "prior": {"version": version, "tag": tag, "target": TARGET,
                  "archive_sha256": archive_sha256, "sha256": executable_sha256},
    }).decode())


if __name__ == "__main__":
    main()
