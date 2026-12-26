import copy
import io
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

from release_files import publication_paths


def mutate_bottle(source, destination, executable_path, mutation):
    found = False
    with tarfile.open(source, "r:gz") as original, tarfile.open(destination, "w:gz") as changed:
        for entry in original:
            payload = original.extractfile(entry) if entry.isreg() else None
            if entry.name == executable_path:
                if found or payload is None:
                    raise ValueError(f"expected one regular member at {executable_path}")
                found = True
                entry = copy.copy(entry)
                if mutation == "payload":
                    with payload:
                        contents = payload.read()
                    if not contents:
                        raise ValueError(f"empty executable at {executable_path}")
                    payload = io.BytesIO(bytes([contents[0] ^ 1]) + contents[1:])
                else:
                    entry.mode &= ~0o111
            changed.addfile(entry, payload)
            if payload is not None:
                payload.close()
    if not found:
        raise ValueError(f"missing executable at {executable_path}")


def verify(command, label, bottle, expected_error=None):
    result = subprocess.run([*command, bottle], capture_output=True, text=True)
    if expected_error is None:
        matches = result.returncode == 0
    else:
        matches = result.returncode == 1 and expected_error in result.stderr.lower()
    if not matches:
        raise SystemExit(
            f"{label}: unexpected verifier result (exit {result.returncode})\n"
            f"{result.stdout}{result.stderr}"
        )
    print(f"Release package control passed: {label}")


def main(verifier, target, bottle_tag, version, binary, archive, bottle):
    command = [sys.executable, verifier, target, bottle_tag, version, binary, archive]
    bottle = Path(bottle)
    verify(command, "intact archive and bottle", bottle)
    executable_path = f"cafleet/{version}/bin/cafleet"
    with tempfile.TemporaryDirectory() as scratch:
        root = Path(scratch) / "packages"
        row = root / f"packages-{target}"
        row.mkdir(parents=True)
        matrix = [{"target": target, "bottle_tag": bottle_tag}]
        paths = [row / Path(archive).name, row / bottle.name]
        for path in paths:
            path.touch()
        if set(publication_paths(root, version, matrix)) != set(paths):
            raise SystemExit("publication omitted a verified package")
        (row / "other.tar.gz").touch()
        try:
            publication_paths(root, version, matrix)
        except ValueError as error:
            if "other.tar.gz" not in str(error):
                raise
        else:
            raise SystemExit("publication accepted an additional package")
        print("Release package control passed: extra publication file rejected")
        verify(command, "missing bottle", Path(scratch) / bottle.name, "missing bottle")
        for mutation, expected_error in (("payload", "payload differs"), ("mode", "mode differs")):
            destination = Path(scratch) / mutation / bottle.name
            destination.parent.mkdir()
            mutate_bottle(bottle, destination, executable_path, mutation)
            verify(command, f"bottle {mutation}", destination, expected_error)


if __name__ == "__main__":
    main(*sys.argv[1:])
