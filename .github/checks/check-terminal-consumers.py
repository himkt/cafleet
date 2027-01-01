#!/usr/bin/env python3
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile


TESTS = r"""
use cafleet_terminal::{Size, screen::ScreenModel};

#[test]
fn screen_parses_terminal_output() {
    let size = Size { rows: 3, cols: 20 };
    let mut screen = ScreenModel::new(size).unwrap();
    screen.feed(b"old\x1b[2K\rnew\x1b[?2004h");
    let view = screen.view();
    assert_eq!(view.contents(), "new");
    assert!(view.bracketed_paste());
    assert_eq!(view.cursor_position(), (0, 3));
    assert_eq!(view.size(), size);
}

#[cfg(feature = "pty")]
#[test]
fn pty_child_reads_input_and_observes_resize() {
    use cafleet_terminal::{Command, Session, WaitFrom};
    use std::time::{Duration, Instant};

    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        r#"set -eu
stty -echo
printf 'ready\n'
IFS= read -r line
printf 'reply:%s\n' "$line"
stty size
IFS= read -r line"#,
    ]);
    let initial = Size { rows: 6, cols: 30 };
    let resized = Size { rows: 9, cols: 41 };
    let mut session = Session::spawn(command, initial).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let ready = session
        .wait_for(WaitFrom::Current, deadline, |view| view.contents().contains("ready"))
        .unwrap();
    assert_eq!(ready.view().size(), initial);

    session.resize(resized).unwrap();
    session.send(b"external consumer\n", deadline).unwrap();
    let reply = session
        .wait_for(WaitFrom::NextOutput, deadline, |view| {
            view.contents().contains("reply:external consumer\n9 41")
        })
        .unwrap();
    assert_eq!(reply.view().size(), resized);
    session.shutdown().unwrap();
}
"""


def main():
    parser = argparse.ArgumentParser(
        description="Test the terminal library from standalone path and pinned Git consumers."
    )
    parser.add_argument("repo", type=Path, help="absolute path to the checked-out repository")
    parser.add_argument("revision", help="40-digit commit SHA of the checked-out revision")
    args = parser.parse_args()
    if not args.repo.is_absolute():
        parser.error("repo must be absolute")
    if not re.fullmatch(r"[0-9a-f]{40}", args.revision):
        parser.error("revision must be a full commit SHA")
    repo = args.repo.resolve(strict=True)
    library = repo / "crates" / "cafleet-terminal"
    if not (repo / ".git").exists() or not (library / "Cargo.toml").is_file():
        parser.error("repo must contain a Git checkout and crates/cafleet-terminal")

    with tempfile.TemporaryDirectory(prefix="cafleet-consumers-", dir="/tmp") as temp:
        scratch = Path(temp)
        env = {
            **os.environ,
            "CARGO_TARGET_DIR": str(scratch / "target"),
            "CARGO_NET_GIT_FETCH_WITH_CLI": "false",
        }
        dependencies = {
            "path": f"path = {json.dumps(str(library), ensure_ascii=False)}",
            "git": f"git = {json.dumps(repo.as_uri())}, rev = {json.dumps(args.revision)}",
        }
        for source, dependency in dependencies.items():
            consumer = scratch / source
            tests = consumer / "tests"
            tests.mkdir(parents=True)
            (consumer / "Cargo.toml").write_text(
                '[package]\nname = "terminal-consumer"\nversion = "0.0.0"\n'
                'edition = "2024"\npublish = false\n\n'
                '[features]\npty = ["cafleet-terminal/pty"]\n\n'
                f'[dependencies]\ncafleet-terminal = {{ {dependency} }}\n',
                encoding="utf-8",
            )
            (tests / "consumer.rs").write_text(TESTS.lstrip(), encoding="utf-8")
            for variant in ("default", "pty"):
                print(f"Checking external {source} consumer with {variant} features", flush=True)
                feature_args = ("--locked", "--features", "pty") if variant == "pty" else ()
                subprocess.run(
                    ["cargo", "test", "--test", "consumer", *feature_args],
                    cwd=consumer,
                    env=env,
                    check=True,
                    timeout=600,
                )


if __name__ == "__main__":
    try:
        main()
    except (OSError, subprocess.SubprocessError) as error:
        raise SystemExit(f"check-terminal-consumers: {error}") from None
