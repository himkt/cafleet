# CAFleet

<p align="center">
  <img src=".github/assets/cafleet.png" alt="cafleet" width="15%" />
</p>

<p align="center">
  <a href="https://www.himkt.dev/cafleet/">himkt.dev/cafleet</a> · <a href="#install">Install</a> · <a href="#documentation">Documentation</a>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue?labelColor=333333" alt="MIT license" /></a>
  <a href="https://github.com/himkt/cafleet/stargazers"><img src="https://img.shields.io/github/stars/himkt/cafleet?labelColor=333333&color=666666&logo=github" alt="GitHub stars" /></a>
  <a href="https://github.com/himkt/cafleet/releases/latest"><img src="https://img.shields.io/github/v/release/himkt/cafleet?label=release&labelColor=333333&color=666666" alt="latest stable release" /></a>
  <a href="https://x.com/himako_h"><img src="https://img.shields.io/badge/follow-%40himako_h-000000?logo=x&logoColor=white" alt="follow @himako_h on X" /></a>
</p>

---

https://github.com/user-attachments/assets/72140470-3579-4085-b892-d9d0a07b305b

CAFleet multiplexes independent coding-agent sessions in tmux or herdr and coordinates them through durable messages: collaborative coding across multiple coding-agent backends, with full code transparency. Use its CLI and skills to delegate research, implementation and review, then collect durable replies while your session continues the task.

## Install

Install the native coding agents you intend to use and choose any relocated configuration directories as described in the [Quickstart](https://www.himkt.dev/cafleet/quickstart#install). Install the Go CLI with Homebrew and run the shared setup. The released CLI is a standalone executable.

```bash
brew install himkt/tap/cafleet
cafleet setup
```

Alternatively, choose the `cafleet-v<version>-<target>.tar.gz` archive for your platform from the [GitHub release assets](https://github.com/himkt/cafleet/releases). Substitute the downloaded filename and use an installation directory on your `PATH`. The example uses `~/.local/bin`.

```bash
tar -xzf "cafleet-v<version>-<target>.tar.gz"
mkdir -p ~/.local/bin
mv cafleet ~/.local/bin/
cafleet setup
```

After upgrading, run setup again to install the assets and initialize the database for the installed version. Keep the matching executable to inspect [history from an earlier release](https://www.himkt.dev/cafleet/concepts/storage#upgrading-cafleet).

Start your Director inside tmux or herdr to receive messages automatically. To use Codex, run the following command and ask it to create a fleet.

```bash
cafleet launch -- codex --no-daemon
```

CAFleet waits for an empty chat editor before inserting a short message or a fetch reference. Use the inline body directly or retrieve the exact message by ID from the fleet's database. If you edit the notification, submit it manually to resume delivery. See [Director sessions](https://www.himkt.dev/cafleet/concepts/director) for recovery.

## Documentation

Follow the [Quickstart](https://www.himkt.dev/cafleet/quickstart) to configure your backend and run your first fleet. Read the [specification](SPEC.md) for the runtime, broker and CLI contracts and [backend terminal behavior](SPEC.md#backend-terminal-behavior) for native editor, delivery and answer handling.

The [contributor guide](https://www.himkt.dev/cafleet/contributing#development) covers building the CLI from source and using the independent Rust terminal library.

## License

MIT
