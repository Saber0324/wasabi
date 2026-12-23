# Operations

## Logs

The service writes **one JSON object per line** to stdout, which systemd sends to the journal. Fields sit at the top level, so the lines work with `jq` directly:

```sh
sudo journalctl _SYSTEMD_USER_UNIT=wasabi.service _UID=$(id -u wasabi) -o cat -n 50 --no-pager
```

### What gets logged

| Message | Level | When |
|---|---|---|
| `listening` | info | Startup: `version`, `bind`, `languages`, `installed`, `max_concurrent`, `queue_capacity`. |
| `request finished` | info | **Every request that ran in a sandbox and produced a result.** The *program* may still have failed; see `outcome`. |
| `request rejected` | info (warn for 503) | The request was refused before any sandbox started: `error_code`, `status`, and the asked-for `language` (cut to 64 characters). 503s add `running` and `in_flight`. |
| `request failed` | error | The sandbox itself failed: `error_code`, `stage`, the internal `reason`, and the timings so far. |
| `languages reloaded` | info | A reload succeeded: `added`, `updated`, `removed`, `missing`. |
| `reload rejected; keeping the current languages` | warn | A manifest is invalid; nothing changed. `error` names the file. |
| `image missing: language not installed` | warn | At startup or reload. |
| `cleanup failed` | warn | A container could not be removed; check `wasabi report containers`. |

Every request has exactly one closing line (`finished`, `rejected` or `failed`), and all carry the same `request_id` the client received in the `x-request-id` header and in error bodies.

### Fields of `request finished`

| Field | Meaning |
|---|---|
| `request_id`, `language`, `version`, `status` | Which request, which language (as resolved), HTTP status. |
| `outcome` | How it ended: `ok`, `nonzero_exit`, `timeout`, `killed` (memory), or `compile_failed`, `compile_timeout`, `compile_killed`. |
| `total_ms` | The whole request, from arrival to response. |
| `queue_ms` | Time waiting for a free slot. |
| `start_ms`, `copy_ms`, `compile_ms`, `run_ms`, `cleanup_ms` | Time in each stage: starting the container, copying the source in, compiling, running, removing the container. A stage that did not run has no field. |
| `compile_code`, `run_code`, `signal` | Exit codes; `signal` is `SIGKILL` when the time limit killed the program. |
| `stdout_bytes`, `stderr_bytes` | Size of the captured output (after the cap). |
| `source_bytes`, `stdin_bytes` | Size of what was submitted, never the content. |
| `running`, `in_flight` | Sandboxes running now, and requests running or waiting. |

The stages add up to at most `total_ms`. A high `start_ms` points at the container engine, a high `compile_ms` at the language or its CPU limit, a high `queue_ms` at too few slots.

### Error codes

`error_code` is stable, for programs. It is in the log line **and** in the JSON error the client gets (see the [API](api.md#errors)): `bad_request`, `body_too_large`, `one_file_required`, `unknown_runtime`, `not_installed`, `queue_full`, `server_busy`, `sandbox_failed`, `deadline_exceeded`.

### Examples

```json
{"timestamp":"2026-12-23T18:40:30Z","level":"INFO","message":"request finished","request_id":"efb8371e-...","language":"sh","version":"1","status":200,"outcome":"ok","total_ms":10,"queue_ms":0,"start_ms":3,"copy_ms":2,"run_ms":1,"cleanup_ms":2,"run_code":0,"stdout_bytes":3,"stderr_bytes":0,"source_bytes":7,"stdin_bytes":0,"running":1,"in_flight":1}
{"timestamp":"...","level":"INFO","message":"request rejected","request_id":"07c239b6-...","status":400,"error_code":"unknown_runtime","language":"cobol"}
```

With `jq` (not a dependency; install it if you want these):

```sh
J='sudo journalctl _SYSTEMD_USER_UNIT=wasabi.service _UID=$(id -u wasabi) -o cat --no-pager'
eval "$J" | jq -r 'select(.message=="request finished") | .outcome' | sort | uniq -c        # outcomes
eval "$J" | jq 'select(.message=="request finished") | {language, total_ms, compile_ms, run_ms}'  # timings
eval "$J" | jq 'select(.level=="ERROR" or .level=="WARN")'                                  # problems only
eval "$J" | jq 'select(.request_id=="<id from the client>")'                                  # one request
```

### What is never logged

Submitted source code, stdin and program output, and the parser's error text for malformed requests (it can quote what was sent; the client still receives it). Only sizes are logged. Kernel out-of-memory kills of sandboxes show in `sudo journalctl -k | grep -i "out of memory"`.

### Level and format

In `config.toml`:

```toml
[logging]
level = "info"      # error, warn, info, debug, or a filter such as "wasabi=debug"
format = "json"     # or "pretty" for reading in a terminal
```

`warn` keeps only overload, failures and reload problems. The environment variable `RUST_LOG`, if set for the service, overrides `level`. An invalid value stops the service from starting with a message naming the setting. Changing logging needs a restart.

## Health and usage

```sh
curl -s localhost:2000/healthz          # liveness
wasabi list                              # which languages work
wasabi report                            # disk, images, leftovers, memory
wasabi doctor --config /etc/wasabi/config.toml    # environment checks (run as the wasabi user via systemd-run)
```

## Keeping disk use under control

Disk use comes from container images in `/var/lib/wasabi`. Watch it with `wasabi report disk`:

- `images` shows each image's size. Large toolchains (Java, Rust, Go) dominate.
- `<none>:<none>` entries are old layers left behind when an image is rebuilt under the same tag.
- `wasabi prune` deletes everything unused; then `wasabi add` the languages you still want.

Sandboxes leave nothing behind: their containers are removed after every request and their scratch space is memory. `wasabi report containers` should be empty when idle.

## Upgrading

- **Manual install:** `just deploy` (build, install, restart), or `cargo build --release`, copy the binary over `/usr/local/bin/wasabi`, then `sudo systemctl --user --machine=wasabi@.host restart wasabi.service`. The CLI uses the new binary immediately; the service only after the restart.
- **Package:** `sudo apt install ./wasabi_<newer>_amd64.deb`. The package restarts the service when the `wasabi` user exists.
- **Unit file changes** are not applied by `setup` to an existing manual install; edit `~wasabi/.config/systemd/user/wasabi.service`, then `systemctl --user --machine=wasabi@.host daemon-reload` and restart.
- **Config changes** need a restart. **Manifest changes** need only `wasabi reload` (`wasabi add` does it for you).

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| `no valid executable found for OCI runtime runsc` | `oci_runtime` is a bare name. Set it to the full path (`command -v runsc`). |
| `systemd error: Access denied ... interactive authentication` (from runsc) | `runtime_flags` lacks `ignore-cgroups`. Add it and restart. |
| `Connection refused` right after a restart | The service checks every image before it starts listening; wait a few seconds. |
| Client shows a decoding error | The service returned an error body (`message`); the client must check the HTTP status first. See [API](api.md#errors). |
| `502 sandbox failure` | Find the `request failed` line for the `request_id`: `stage` and `reason` say what broke. Usual causes: missing image, engine problem. |
| `504 request exceeded its overall time limit` | A stage stalled past its own timeout (usually starting the container). The `request failed` line shows the timings so far. |
| `language detected but not installed` | The manifest exists but its image does not. `wasabi add <manifest>`. After a `prune`, re-add everything. |
| Compile exits with `137`/killed and no message | Memory limit. Raise the language's `memory_mib`. Confirm with the kernel log. |
| Compiler fails to link (`cannot find -lgcc_s`, `posix_spawn failed`) | The image lacks packages the compiler needs (linker, libc headers). Fix the Containerfile; see the Odin example. |
| A language is slower than expected with plenty of CPU free | The per-language `cpus` limit; Wasabi's default is one core. |
| `lingering` fails in `doctor` | Only matters for the `wasabi` account: `sudo loginctl enable-linger wasabi`. |
| `cpu controller delegated` fails | The service user's systemd does not hand out the CPU controller. Add a `Delegate=cpu memory pids` drop-in for `user@.service`, then log in again. |
| `reload rejected` in the log | A manifest is invalid (duplicate alias, empty `run`, unknown key). The log line names the file. |
| Requests slow or 503 under load | The pool is full. Check `wasabi report memory`; adjust `[pool]` against available RAM. |

## Running behind something else

The API has no authentication. Keep `bind` on `127.0.0.1` and let the bot or a reverse proxy on the same machine reach it. If you expose it, put authentication and rate limiting in front (see [security](security.md)).
