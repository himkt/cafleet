#!/usr/bin/python3
import errno
import fcntl
import json
import os
from pathlib import Path
import select
import signal
import struct
import sys
import termios
import time
import tty


def write_all(descriptor, data):
    pending = memoryview(data)
    while pending:
        count = os.write(descriptor, pending)
        if count <= 0:
            raise RuntimeError("PTY relay write made no progress")
        pending = pending[count:]


def main():
    configuration = json.loads(Path(sys.argv[0]).with_suffix(".json").read_text())
    native = configuration["native"]
    argv = [native, *sys.argv[1:]]
    if not os.isatty(0) or sys.argv[1:] in (["--version"], ["-v"], ["--help"]):
        os.execv(native, argv)

    directory = Path(configuration["traces"])
    saved = termios.tcgetattr(0)
    dimensions = fcntl.ioctl(0, termios.TIOCGWINSZ, bytes(8))
    master, slave = os.openpty()
    termios.tcsetattr(slave, termios.TCSANOW, saved)
    fcntl.ioctl(slave, termios.TIOCSWINSZ, dimensions)
    child = os.fork()
    if child == 0:
        os.close(master)
        os.setsid()
        fcntl.ioctl(slave, termios.TIOCSCTTY)
        for descriptor in (0, 1, 2):
            os.dup2(slave, descriptor)
        os.close(slave)
        os.execv(native, argv)

    inner_tty = os.ttyname(slave)
    os.close(slave)
    tty.setraw(0)
    stopping = False
    resizing = True
    offsets = {"output": 0, "input": 0}

    def resize(*_):
        nonlocal resizing
        resizing = True

    def stop(*_):
        nonlocal stopping
        stopping = True

    signal.signal(signal.SIGWINCH, resize)
    for sig in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, stop)

    try:
        with (directory / "member.vt").open("xb", buffering=0) as output, \
             (directory / "member.input").open("xb", buffering=0) as input_log, \
             (directory / "member.pty.jsonl").open("x", buffering=1) as timeline:
            def record(kind, **fields):
                print(json.dumps(dict(kind=kind, monotonic_ns=time.monotonic_ns(), **fields)),
                      file=timeline)

            record("identity", relay_pid=os.getpid(), native_pid=child,
                   argv=argv, cwd=os.getcwd(), term=os.environ["TERM"],
                   outer_tty=os.ttyname(0), native_tty=inner_tty)
            while not stopping:
                if resizing:
                    resizing = False
                    dimensions = fcntl.ioctl(0, termios.TIOCGWINSZ, bytes(8))
                    fcntl.ioctl(master, termios.TIOCSWINSZ, dimensions)
                    rows, columns, _, _ = struct.unpack("HHHH", dimensions)
                    record("resize", rows=rows, columns=columns, output_offset=offsets["output"])
                ready, _, _ = select.select([master, 0], [], [], 0.05)
                for descriptor in ready:
                    kind = "output" if descriptor == master else "input"
                    try:
                        data = os.read(descriptor, 65536)
                    except OSError as error:
                        if descriptor != master or error.errno != errno.EIO:
                            raise
                        data = b""
                    if not data:
                        stopping = True
                        break
                    record(kind, offset=offsets[kind], length=len(data))
                    offsets[kind] += len(data)
                    if descriptor == master:
                        output.write(data)
                        write_all(1, data)
                    else:
                        input_log.write(data)
                        write_all(master, data)
    finally:
        try:
            termios.tcsetattr(0, termios.TCSANOW, saved)
        finally:
            os.close(master)
            try:
                os.killpg(child, signal.SIGHUP)
            except ProcessLookupError:
                pass
            deadline = time.monotonic() + 0.5
            pid, status = os.waitpid(child, os.WNOHANG)
            while not pid and time.monotonic() < deadline:
                time.sleep(0.025)
                pid, status = os.waitpid(child, os.WNOHANG)
            if not pid:
                try:
                    os.kill(child, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                _, status = os.waitpid(child, 0)
    return os.waitstatus_to_exitcode(status)


if __name__ == "__main__":
    raise SystemExit(main())
