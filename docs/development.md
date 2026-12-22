# Development

## Building

```sh
cargo build --release          # binary at target/release/wasabi
cargo test                     # unit tests (few so far)
```

Rust 1.89 or newer (edition 2024).

## just recipes

`justfile` in the project root:

| Recipe | Does |
|---|---|
| `just build` | `cargo build --release` |
| `just install` | Build, then install to `/usr/local/bin/wasabi` (sudo) |
| `just restart` | Restart the service so it runs the installed binary |
| `just deploy` | `install` and `restart` |
| `just fmt` / `just check` | Format; format check, clippy (`-D warnings`) and tests |
| `just deb` | Build the Debian package |
| `just logs` | Last 40 lines of the service log |

Do not `just install` on a machine that uses the Debian package: `/usr/local/bin` takes precedence over `/usr/bin` and you would run the wrong version.

## Source layout

See [architecture](architecture.md#source-layout). Key rules the code relies on:

- All commands that act on the installation go through `sudo` and `systemd-run --machine=wasabi@.host`; the service itself never uses either.
- The service is the only long-running piece; reload is a `SIGHUP`.
- Anything started with `Command` uses an argument list, never a shell string built from user input. User-controlled text (source, stdin, args) reaches the sandbox only through stdin or as arguments of the language's own run command.

## Packaging (.deb)

```sh
sh packaging/build-deb.sh        # builds inside a Debian 12 container (needs podman)
```

Produces `target/deb/wasabi_<version>_<arch>.deb`. Building in Debian 12 keeps the binary compatible with Debian 12 and newer; a build on a newer system may need a libc the server lacks. The package installs the binary, the user unit, and `/usr/share/wasabi/` (example config, `languages/`, `images/`). It creates no users and changes no system settings: run `wasabi setup` afterwards. It declares dependencies on `podman`, `uidmap`, `sudo`, `dbus-user-session`, `systemd-container`, `passwd`; gVisor must be installed separately. `Cargo.lock` must be committed (the build uses `--locked`).

## Manual tests

There is no automated end-to-end suite yet (it needs a real gVisor and Podman). `scripts/try.py <language> <file>` sends a file to the local API and prints the timing and results:

```sh
python3 scripts/try.py python tests/loop.py
```

Run these after changes to the sandbox, limits or cleanup code, and then `wasabi report containers` (nothing left over):

| Test | Expected |
|---|---|
| Hello world in each language | Correct output, exit code 0 |
| Program with a compile error | `compile.code` non-zero, same text in `run` |
| `while True: pass` | About the run timeout (3 s), `signal: SIGKILL` |
| Three infinite loops at once (`&` in the shell) | All finish together, not one after another |
| `while True: print("x" * 1000)` | Stops at the timeout; output about 256 KiB |
| `x = bytearray(1024**3)` | Killed, message about the memory limit |
| `import os\nwhile True: os.fork()` | Only that sandbox dies; the service keeps answering |
| 50 requests at once | Only `200` and `503`; no leftover containers or scopes |
| Unknown language | `400 unknown runtime` |
| Language whose image was removed | `400 language detected but not installed` |

## Conventions

- Commit messages follow Conventional Commits (`feat:`, `fix:`, `docs:` ...).
- The code uses `tracing` for logs; never log submitted code.
- Add a manifest and its Containerfile in the same commit.
