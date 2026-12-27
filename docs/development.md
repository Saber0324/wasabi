# Development

## Building

```sh
cargo build --release          # binary at target/release/wasabi
cargo test                     # unit and integration tests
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
| `just test` | `cargo test` (unit and integration tests) |
| `just live` | The live suite against the running service |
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

## Tests

Three layers, from fast to realistic.

### 1. Unit tests (inside the source files)

`cargo test` runs them. They cover the pure logic of each module: manifest validation (`config.rs`), language selection, request parsing and the shape of the answer (`api.rs`), the `exec`/`test` client (`client.rs`), output capping, timeouts and kill explanations using real child processes (`backend.rs`), uid-range selection and quoting (`setup.rs`), report sections and memory formatting (`admin.rs`), and the whole command-line definition (`cli.rs`). They also check that the shipped `config.toml` and `languages/*.toml` stay valid.

### 2. Integration tests (`tests/*.rs`)

These start the real `wasabi serve` binary and talk HTTP to it, but replace Podman and `systemd-run` with fakes (`tests/fixtures/`), so they run anywhere, in a few seconds, without gVisor or root.

| File | Covers |
|---|---|
| `tests/execute.rs` | Results, stdin/args, unicode, versions and aliases, compile and run stages, every kind of bad request, error shape and request ids, logs never containing source |
| `tests/limits.rs` | Run and compile timeouts, output caps, floods, scope properties (memory, CPU, tasks), cleanup of every container, queue full / server busy, parallel requests, runaway programs not blocking others |
| `tests/reload.rs` | Reload on `SIGHUP`: add, change, remove, invalid sets rejected, in-flight requests, startup refusing a bad set, images that vanish and return |
| `tests/logging.rs` | The log: one JSON line per request, stage timings, outcomes, error codes in the response and the log, internal reasons logged but not returned, submitted text never logged, level and format settings |
| `tests/exec.rs` | `wasabi exec` and `wasabi test` as real processes: inline code and files, language guessing, stdin, exit codes (program, 124 timeout, 137 killed, 125 wasabi failed), refusals, an unreachable service, the report |
| `tests/cli.rs` | `--help`, usage errors, `doctor` failing cleanly, dry runs changing nothing, the language listing |

How the fakes work: the fake engine (`tests/fixtures/fake-engine.sh`) treats each container as a directory and **runs the submitted "program" as a shell script**, so a test can say `sleep 5`, `exit 137` or `yes x | head -c 100000`. It logs every container start and removal, which is how tests prove nothing is left behind. The fake `systemd-run` records the scope properties so tests can check the limits that were requested. `tests/common/mod.rs` is the harness (server startup, a tiny HTTP client, polling helpers).

What they **cannot** prove: that gVisor isolates anything, that the systemd scope really enforces memory and CPU, or that kernel out-of-memory kills look as expected. That is the job of layer 3.

### 3. Live suite (`scripts/live.py`)

Runs against a real, running service. Standard library only.

```sh
python3 scripts/live.py                      # everything
python3 scripts/live.py --list               # show the tests
python3 scripts/live.py --only loop --only flood
python3 scripts/live.py --language zig       # smoke-test one language
python3 scripts/live.py --skip-slow --report # skip the burst; show leftovers and memory afterwards
```

It runs hello world (and a syntax-error program) for every installed language it has a snippet for, then hostile programs: infinite loop, output flood, memory hog, filling `/tmp`, fork bomb, network access, looking for host files, parallel loops and a 40-request burst. The service must answer correctly *and* stay healthy afterwards. Use `--report` (or `wasabi report containers memory`) to check nothing was left behind. **Run it only against a real gVisor setup:** the programs are genuinely hostile.

Run the live suite after changes to the sandbox, limits or cleanup code, and after adding a language.

To run a single program, or to see everything about one request, use the CLI itself: `wasabi exec FILE`, and `wasabi test FILE` for the report.

## Conventions

- Commit messages follow Conventional Commits (`feat:`, `fix:`, `docs:` ...).
- The code uses `tracing` for logs; never log submitted code.
- Add a manifest and its Containerfile in the same commit.
