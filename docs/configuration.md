# Configuration

Two kinds of files: `config.toml` (the service, read at startup) and language manifests (`languages/*.toml`, hot-reloadable).

The service reads the file given by `--config` (or `WASABI_CONFIG`, default `config.toml`). The installed service uses `/etc/wasabi/config.toml`. **Changing `config.toml` needs a restart**; manifests only need `wasabi reload`.

## config.toml

```toml
[server]
bind = "127.0.0.1:2000"
max_body_bytes = 65536

[pool]
max_concurrent = 6
queue_capacity = 32
acquire_timeout_ms = 5000

[runtime]
engine = "podman"
oci_runtime = "/usr/bin/runsc"
runtime_flags = ["ignore-cgroups"]
languages_dir = "/etc/wasabi/languages"
scratch_tmpfs_mib = 64

[limits]
default_compile_timeout_ms = 6000
default_run_timeout_ms = 3000
max_output_bytes = 262144
memory_mib = 256
cpus = "1.0"
pids_limit = 64

[logging]
level = "info"
format = "json"
```

| Key | Meaning |
|---|---|
| `server.bind` | Address of the API. Keep it on `127.0.0.1` unless something in front adds authentication. |
| `server.max_body_bytes` | Largest accepted request body. There is deliberately no limit on code length; the client (for example Discord) enforces its own. |
| `pool.max_concurrent` | Sandboxes running at once. Size it against RAM: worst case is this number times the largest `memory_mib`. |
| `pool.queue_capacity` | Extra requests allowed to wait. Beyond that: `503 queue full`. |
| `pool.acquire_timeout_ms` | How long a waiting request may wait for a slot before `503 server busy`. |
| `runtime.engine` | Container engine command. Only Podman is supported (the systemd-scope approach is Podman-specific). |
| `runtime.oci_runtime` | gVisor's `runsc`. Use an absolute path: a bare name may not be found by Podman. |
| `runtime.runtime_flags` | Extra flags passed to `runsc`. `ignore-cgroups` is required for rootless operation. |
| `runtime.languages_dir` | Directory holding the manifests. |
| `runtime.scratch_tmpfs_mib` | Size of **each** of the `/work` and `/tmp` tmpfs mounts. Their contents count towards the memory limit. |
| `limits.default_compile_timeout_ms` / `default_run_timeout_ms` | Time limits for each stage. |
| `limits.max_output_bytes` | Cap per output stream (stdout and stderr each). |
| `limits.memory_mib` | Memory limit of a sandbox (includes the tmpfs contents and the gVisor sentry's own use). |
| `limits.cpus` | CPU quota as a decimal number of cores, for example `"1.0"` or `"2.5"`. |
| `limits.pids_limit` | Task limit; the effective value is `max(pids_limit, 256)` because gVisor's host threads count. |
| `limits.deadline_slack_ms` | Optional, default 60000. Extra time on top of the compile and run timeouts before a whole request is abandoned with `504`. Covers a stalled container start or copy. |
| `logging.level` | Optional, default `info`. A level or a filter such as `wasabi=debug`; the `RUST_LOG` variable overrides it. |
| `logging.format` | Optional, default `json`. `json` (one object per line) or `pretty`. See [operations](operations.md#logs). |

Unknown keys, such as old `admin_bind` or `max_code_chars` lines, are ignored.

## Language manifests

One file per language version in `languages_dir`.

```toml
name = "zig"
version = "0.17.1"
aliases = ["zigc"]
enabled = true
image = "localhost/zig:edge"
filename = "main.zig"
compile = ["zig", "build-exe", "/work/main.zig", "-O", "ReleaseSmall", "-femit-bin=/tmp/app",
           "--cache-dir", "/work/.zig-cache", "--global-cache-dir", "/work/.zig-global"]
run = ["/tmp/app"]
memory_mib = 1024
cpus = "3.0"
compile_timeout_ms = 30000
```

| Key | Required | Meaning |
|---|---|---|
| `name` | yes | Language name used in requests (matching ignores case). |
| `version` | yes | Version string, reported in answers. Requests cannot choose a version: if several manifests share a name, the highest installed one is used. |
| `aliases` | no | Other names for the language. |
| `enabled` | no (default true) | `false` hides the language without deleting the file. |
| `image` | yes | Container image. A name starting with `localhost/` is built from `images/<name>/Containerfile` by `wasabi add`; anything else is pulled. |
| `filename` | yes | Name the source file gets in `/work`. Letters, digits, `.`, `_`, `-` only; must not start with `.` or `-`. The extension also lets `wasabi exec FILE` pick this language. |
| `compile` | no | Command (argument list, **not** a shell string) for the compile stage. Omit for interpreted languages. |
| `run` | yes | Command for the run stage. Must not be empty. |
| `memory_mib`, `cpus`, `compile_timeout_ms`, `run_timeout_ms` | no | Override the `[limits]` defaults for this language. |

Commands run with `/work` as a writable directory (the source file is there) and `/tmp` writable. To use a shell feature, call the shell explicitly: `run = ["sh", "-c", "..."]`.

### Validation

A manifest set is rejected as a whole (on reload) or at load time (startup) when:

- a file is not valid TOML, or has an unknown key;
- `run` is empty, or `cpus` is not a number;
- `image` starts with `-`, or `filename` is not a plain name;
- two files define the same name or alias for the same version (ignoring case).

At startup, an invalid set stops the service from starting. On reload, the previous set stays active and the reason is logged.
