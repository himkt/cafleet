from argparse import ArgumentParser
from pathlib import Path
import sys
import tarfile


def verify_package(path, label, expected_name, executable_path, executable):
    if not path.is_file():
        raise ValueError(f"missing {label}: {path}")
    if path.name != expected_name:
        raise ValueError(f"{label}: name differs: expected {expected_name}, got {path.name}")

    ancestors = {parent.as_posix() for parent in Path(executable_path).parents} - {"."}
    seen = set()
    with tarfile.open(path, "r:gz") as package:
        for member in package:
            if member.name in seen:
                raise ValueError(f"{label}: duplicate member {member.name}")
            seen.add(member.name)
            if member.name in ancestors and member.isdir():
                continue
            if member.name != executable_path or member.type not in (tarfile.REGTYPE, tarfile.AREGTYPE):
                raise ValueError(f"{label}: unexpected member path or kind: {member.name}")
            if member.mode != 0o755:
                raise ValueError(f"{label}: executable mode differs: {member.mode:04o}")
            with package.extractfile(member) as payload:
                if payload.read() != executable:
                    raise ValueError(f"{label}: executable payload differs")
    if executable_path not in seen:
        raise ValueError(f"{label}: missing executable {executable_path}")


def main():
    parser = ArgumentParser()
    parser.add_argument("target")
    parser.add_argument("bottle_tag")
    parser.add_argument("version")
    parser.add_argument("binary", type=Path)
    parser.add_argument("archive", type=Path)
    parser.add_argument("bottle", type=Path)
    args = parser.parse_args()
    try:
        executable = args.binary.read_bytes()
        if not executable:
            raise ValueError("build executable is empty")
        verify_package(
            args.archive,
            "archive",
            f"cafleet-v{args.version}-{args.target}.tar.gz",
            "cafleet",
            executable,
        )
        verify_package(
            args.bottle,
            "bottle",
            f"cafleet-{args.version}.{args.bottle_tag}.bottle.tar.gz",
            f"cafleet/{args.version}/bin/cafleet",
            executable,
        )
    except (OSError, EOFError, ValueError, tarfile.TarError) as error:
        print(f"{args.target}: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
