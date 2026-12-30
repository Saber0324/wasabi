# Wasabi

Wasabi is a small code execution service. It runs short, untrusted snippets in many languages, each request in its own throwaway [gVisor](https://gvisor.dev) sandbox, under rootless Podman. It was built to back a Discord bot, for around a hundred users.

- **A tiny API**: `POST /v1/run` takes a `language`, some `code` and optional `stdin`; `GET /v1/languages` lists what is installed.
- **A command-line client**: `wasabi exec script.py` runs a file on the service and behaves like the program; `wasabi test` adds a full debugging report.
- **Languages are TOML files.** Add one with `wasabi add languages/lua.toml`; no recompiling, no restart.
- **Unprivileged at runtime.** The service runs as a system user with no sudo and no root. Root is needed only for the one-time install.
- **Bounded.** Memory, CPU, time, output size, concurrency and queue length are all capped.
- **One binary** for the service and for administration (`setup`, `add`, `list`, `report`, `prune`, `doctor`, `uninstall`).

> [!NOTE]
> **Disclosure: this project was written by an AI.** The source code, tests, documentation and this README were written by an AI assistant (Claude), working from the maintainer's instructions and feedback. The maintainer chose the design and ran and tested the result on their own machines.
>
> - Every commit in this repository is AI-authored except [`2e0e932`](https://github.com/Saber0324/wasabi/commit/2e0e932), the only commit written by a human.
> - The most recent AI-authored commit is [`0f6233e`](https://github.com/Saber0324/wasabi/commit/0f6233e).

## How a request runs

```
client ──HTTP──▶ wasabi ──▶ systemd scope (memory/CPU limits)
                              └─ podman run --runtime=runsc  (fresh container)
                                   ├─ copy source into /work
                                   ├─ compile (optional)
                                   └─ run, capture stdout/stderr/exit code
                            ◀── JSON result, container removed
```

Every request gets a new container. Nothing is reused between requests or between users.

## Quick start

On a Debian server (package not yet tested on Debian, see [Status](#status)):

```sh
sudo apt install ./wasabi_<version>_amd64.deb
# install gVisor (runsc) from gvisor.dev; it is not in Debian's repositories
wasabi setup
wasabi add /usr/share/wasabi/languages/*.toml
wasabi exec -l python -e "print(1 + 1)"
```

From source (for example on Arch):

```sh
just install            # cargo build --release + install to /usr/local/bin
wasabi setup            # creates the wasabi user, config, service; asks before each step
wasabi add languages/*.toml
```

Then run something, from a file or from the command line:

```sh
wasabi exec hello.py                       # the language is taken from the .py extension
wasabi exec -l python -e 'print(1 + 1)'    # or give the code directly
wasabi test hello.py                       # the same run, with a full report
```

or over HTTP:

```sh
curl -s localhost:2000/v1/run -H 'content-type: application/json' \
  -d '{"language":"python","code":"print(1 + 1)"}'
```

## Documentation

| Document | What it covers |
| --- | --- |
| [docs/architecture.md](docs/architecture.md) | How a request flows, how the sandbox is built, where limits are enforced, installed layout |
| [docs/configuration.md](docs/configuration.md) | Every `config.toml` and language manifest option |
| [docs/api.md](docs/api.md) | HTTP endpoints, request and response format, errors |
| [docs/cli.md](docs/cli.md) | Every command, what needs `sudo`, what `setup` and `uninstall` do |
| [docs/languages.md](docs/languages.md) | Adding languages, local images, worked examples |
| [docs/operations.md](docs/operations.md) | Logs, `report`, `prune`, upgrades, troubleshooting |
| [docs/security.md](docs/security.md) | What is isolated, what is not, known limits |
| [docs/development.md](docs/development.md) | Building, `just` recipes, source layout, packaging, manual tests |

## Status

Built and tested on one machine (CachyOS/Arch, rootless Podman, gVisor `runsc`) with Python, C, Odin and Zig. Verified there: sandbox start, per-stage timeouts, memory-limit kills, output caps, parallel infinite loops, hot reload, `setup`/`uninstall`/`add`. **Not yet verified**: the Debian package on a real Debian server, and long-term operation under real traffic. There is no API authentication and no per-user rate limiting (see [security](docs/security.md)).
