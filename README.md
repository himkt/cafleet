# CAFleet

<p align="center">
  <img src=".github/assets/cafleet.png" alt="cafleet" width="15%" />
</p>

<p align="center">
  <a href="https://www.himkt.dev/cafleet">himkt.dev/cafleet</a> · <a href="https://www.himkt.dev/cafleet/quickstart#install">install</a> · <a href="https://www.himkt.dev/cafleet/quickstart">quick start</a> · <a href="https://www.himkt.dev/cafleet/">docs</a>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue?labelColor=333333" alt="MIT license" /></a>
  <a href="https://github.com/himkt/cafleet/stargazers"><img src="https://img.shields.io/github/stars/himkt/cafleet?labelColor=333333&color=666666&logo=github" alt="GitHub stars" /></a>
  <a href="https://github.com/himkt/cafleet/releases/latest"><img src="https://img.shields.io/github/v/release/himkt/cafleet?label=release&labelColor=333333&color=666666" alt="latest stable release" /></a>
  <a href="https://x.com/himako_h"><img src="https://img.shields.io/badge/follow-%40himako_h-000000?logo=x&logoColor=white" alt="follow @himako_h on X" /></a>
</p>

---

https://github.com/user-attachments/assets/06e8251e-54a8-41bf-b7be-0d752f605b6e

CAFleet multiplexes independent coding-agent sessions in tmux or herdr and coordinates them through durable messages: collaborative coding across multiple coding-agent backends, with full code transparency. Use its CLI and skills to delegate research, implementation and review, then collect durable replies while your session continues the task.

## Install

Install the native coding agents you intend to use and choose any relocated configuration directories as described in the [Quickstart](https://himkt.github.io/cafleet/quickstart#install). Then install the CLI with Homebrew and run the shared setup:

```bash
brew install himkt/tap/cafleet
cafleet setup
```

Alternatively, choose the `cafleet-v<version>-<target>.tar.gz` archive for your platform from the [GitHub release assets](https://github.com/himkt/cafleet/releases). Extract the `cafleet` binary onto your `PATH` and run setup:

```bash
tar -xzf cafleet-v<version>-<target>.tar.gz
mv cafleet ~/.local/bin/
cafleet setup
```

For automatic previews, start your agent inside tmux or herdr. For example, to use Codex, run the following command and ask it to create a fleet.

```bash
cafleet launch -- codex
```

Keep private notes outside the Director's chat editor. After registration, a preview waiting behind an unchanged draft for 10 minutes can be appended and submitted **together with your draft**. See [Director sessions](https://www.himkt.dev/cafleet/concepts/director) for submission checks, supported launch options and manual polling.

## Documentation

Follow the [Quickstart](https://himkt.github.io/cafleet/quickstart) to configure your backend and run your first fleet. Browse the [documentation site](https://www.himkt.dev/cafleet/) for guides and concepts, and read the [specification](SPEC.md) for the runtime, broker and CLI contracts.

## License

MIT
