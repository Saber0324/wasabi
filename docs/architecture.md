# Architecture

## Request lifecycle

`POST /v1/run` goes through these steps (`src/api.rs`, `src/backend.rs`):

1. **Parse and validate.** The body must be valid JSON with a `language`, some `code` and optionally `stdin`; anything else is refused. The language is matched by name or alias, ignoring case. If several versions are configured, the highest installed one is used.
2. **Check the language is installed** (its image exists in Podman). If not, the request is rejected with a clear message.
3. **Admission.** A request first takes a place in the queue (`max_concurrent + queue_capacity` places). If none is free: `503 queue full`. It then waits up to `acquire_timeout_ms` for one of the `max_concurrent` running slots: `503 server busy`.
4. **Start the sandbox.** A detached container is started inside a transient systemd user scope that carries the resource limits. The container runs `sleep` as its main process and is named `wasabi-<request id>`.
5. **Copy the source** into the container's `/work` tmpfs by piping it into `podman exec`, so no file ever touches the host.
6. **Compile** (if the language has a `compile` command), with its own timeout. A failed compile ends the request and is returned as both `compile` and `run`.
7. **Run** the program with the request's stdin and args, with its own timeout.
8. **Clean up.** The container is removed with `rm -f -t 0` (immediate kill) *before* the response is sent and the slot is released.

An **overall deadline** of compile timeout + run timeout + `deadline_slack_ms` (default 60 s) covers any step that stalls. If it passes, the request fails with `504 deadline_exceeded`, and the container is still removed.

## The sandbox

Each container is started with:

| Setting | Effect |
|---|---|
| `--runtime=<oci_runtime>` (gVisor `runsc`) | User-space kernel between the program and the host kernel |
| `--network=none` | No network access at all |
| `--read-only` | Image filesystem cannot be modified |
| `--cap-drop=ALL`, `--security-opt=no-new-privileges` | No capabilities, no privilege escalation |
| `--user=65534:65534` | Runs as `nobody` |
| tmpfs on `/work` and `/tmp` | The only writable places; size `scratch_tmpfs_mib` each, mode 1777 |
| `--pull=never` | Never downloads anything at request time |

The sandboxes are **ephemeral**: one container per request, destroyed afterwards.

## Where limits are enforced

| Limit | Enforced by | Setting |
|---|---|---|
| Memory | systemd scope `MemoryMax` (swap disabled) | `memory_mib`, per language or global |
| CPU | systemd scope `CPUQuota` | `cpus`, per language or global |
| Threads/tasks | systemd scope `TasksMax` (at least 256, because gVisor's host threads count) | `pids_limit` |
| Compile and run time | Wasabi kills the exec after the timeout | `compile_timeout_ms`, `run_timeout_ms` |
| Whole request | Overall deadline in the API | derived, plus `deadline_slack_ms` |
| Output | Each stream is cut at `max_output_bytes`; the rest is discarded | `max_output_bytes` |
| Request body | Rejected above `max_body_bytes` | `max_body_bytes` |
| Concurrency | Two semaphores (running, waiting) | `[pool]` |

**Why systemd scopes?** Under rootless Podman, gVisor cannot create cgroups itself, so `runtime_flags = ["ignore-cgroups"]` is required and Podman's own `--memory`/`--cpus` flags would have no effect. Wasabi therefore wraps each container in `systemd-run --user --scope` with the limits as scope properties, and the sandbox inherits them. This requires the `cpu`, `memory` and `pids` controllers to be delegated to the service user's systemd instance (`wasabi doctor` checks this).

## Language registry and reload

Languages are loaded from `languages_dir` at startup. The registry is swapped atomically, so requests in flight are never affected. `SIGHUP` re-reads the manifests (`wasabi reload` sends it). If any manifest is invalid, the whole reload is rejected and the previous set stays active; the reason is in the log. `config.toml` is read only at startup.

A language whose image is missing is *known but not installed*: it is hidden from `/v1/languages` and requests for it get an explanatory error.

## Installed layout

| Path | Contents |
|---|---|
| `wasabi` user, home `/var/lib/wasabi` | Runs the service; holds Podman's image storage (this is where disk usage grows) |
| `/etc/wasabi/config.toml` | Service config |
| `/etc/wasabi/languages/*.toml` | Language manifests |
| `/etc/wasabi/images/<name>/Containerfile` | Recipes for local images, copied by `wasabi add` |
| `/usr/local/bin/wasabi` or `/usr/bin/wasabi` | Binary (manual install or package) |
| `~wasabi/.config/systemd/user/wasabi.service` or `/usr/lib/systemd/user/wasabi.service` | The service unit (manual install or package) |
| `/usr/share/wasabi/` | With the package: example config, languages and image recipes |
| `/etc/subuid`, `/etc/subgid` | A 65536-ID range for the `wasabi` user (rootless Podman) |
| lingering for `wasabi` | Keeps the user's systemd instance, and so the service, running without a login |

The service runs as a **user service** of the `wasabi` account, not a system service, because rootless Podman needs a user systemd session and its setuid helpers (`newuidmap`).

## Source layout

| File | Role |
|---|---|
| `src/main.rs` | Entry point, `serve`, SIGHUP handling |
| `src/cli.rs` | Command-line definition (clap) |
| `src/config.rs` | Config and manifest types, validation, image checks |
| `src/api.rs` | HTTP routes, admission, language selection, reload |
| `src/backend.rs` | The sandbox: containers, stages, timeouts, cleanup |
| `src/admin.rs` | `add`, `list`, `reload`, `report`, `prune` |
| `src/setup.rs` | `setup` and `uninstall` |
| `src/doctor.rs` | Environment checks |
