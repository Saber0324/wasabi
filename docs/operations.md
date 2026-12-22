# Operations

## Logs

The service writes one JSON object per line to stdout, which systemd sends to the journal. With `wasabi` as the service user:

```sh
sudo journalctl _SYSTEMD_USER_UNIT=wasabi.service _UID=$(id -u wasabi) -n 50 --no-pager
```

| Message | Level | Fields | Meaning |
|---|---|---|---|
| `listening` | info | | Service started. |
| `executed` | info | `request_id`, `language`, `version`, `duration_ms` | A request finished (the *program* may still have failed). |
| `sandbox failed` | error | `request_id`, `language`, `duration_ms`, `error` | The container could not run. The client got `502`. |
| `rejected request` | warn | `request_id`, `error` | The body did not parse. |
| `languages reloaded` | info | `added`, `updated`, `removed`, `missing` | A reload succeeded. |
| `reload rejected; keeping the current languages` | warn | `error` | A manifest is invalid; nothing changed. |
| `image missing: language not installed` | warn | `language`, `image` | At startup or reload. |
| `cleanup failed` | warn | `container` | A container could not be removed; run `wasabi report containers`. |

Submitted source code and stdin are never logged. A `request_id` ties a client's error to its log line. Kernel out-of-memory kills of sandboxes show in `sudo journalctl -k | grep -i "out of memory"`.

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
| `502 sandbox failure` | Look up the `request_id` in the log. Usual causes: missing image, engine problem, unexpected container exit. |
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
