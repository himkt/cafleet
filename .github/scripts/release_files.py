"""Select the exact verified release files from the downloaded matrix artifacts."""

import json
from pathlib import Path
import sys


def publication_paths(root, version, rows):
    packages = []
    for row in rows:
        target = row["target"]
        directory = root / f"packages-{target}"
        packages.extend([
            directory / f"cafleet-v{version}-{target}.tar.gz",
            directory / f"cafleet-{version}.{row['bottle_tag']}.bottle.tar.gz",
        ])
    if not packages or len({path.name for path in packages}) != len(packages):
        raise ValueError("release matrix must produce distinct package names")
    expected = set(packages) | {path.parent for path in packages}
    actual = set(root.rglob("*"))
    if actual != expected:
        raise ValueError(f"publication file set differs: {sorted(actual ^ expected)}")
    if any(path.is_symlink() for path in actual) or not all(path.is_file() for path in packages):
        raise ValueError("release packages must be regular files under real directories")
    return packages


if __name__ == "__main__":
    directory, version, matrix = sys.argv[1:]
    for package in publication_paths(Path(directory), version, json.loads(matrix)["include"]):
        print(package)
