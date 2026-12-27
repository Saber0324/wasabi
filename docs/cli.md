# Command line

One binary, `wasabi`. Run `wasabi --help` or `wasabi <command> --help` for the built-in reference. Run administration commands **as yourself, not with sudo**: they call `sudo` for the individual privileged steps.

`exec` and `test` are clients: they talk to the running service over HTTP and need no `sudo`. The other commands administer the installation.

Global option: `-c, --config <FILE>` (also `WASABI_CONFIG`, default `config.toml`) is used by `serve`, `doctor` and `setup`. `add`, `reload`, `list`, `report` and `prune` always use the installed config at `/etc/wasabi/config.toml`.

| Command | Purpose | Needs sudo |
|---|---|---|
| `serve` | Run the service (what the systemd unit runs) | no |
| `doctor [--as-service]` | Check the machine, config and every language | no (`--as-service` uses sudo) |
| `setup [--dry-run] [--yes]` | Install wasabi | yes, per step |
| `uninstall [--dry-run] [--yes]` | Remove everything `setup` installed | yes, per step |
| `add <manifest>...` | Install languages | yes |
| `reload` | Make the service re-read manifests | yes |
| `list` | Show languages and whether their images exist | yes |
| `report [section]...` | Disk and memory use | yes |
| `prune [--yes]` | Delete every unused image | yes |
| `exec FILE` / `exec -l LANG -e CODE` | Run code on the service | no |
| `test FILE` / `test -l LANG -e CODE` | Like `exec`, with a full report | no |

`sudo` is used to act as the `wasabi` user (`systemd-run --machine=wasabi@.host`), to read `/etc/wasabi`, and for installing. It caches your password for a few minutes, so long commands can prompt twice.

## exec

Runs code on the service and behaves like the program: its output on your stdout and stderr, its exit code as yours.

```sh
wasabi exec hello.py                            # language guessed from the extension
wasabi exec -l python -e 'print(1 + 1)'         # code given directly
wasabi exec notes.txt -l python                 # an explicit language wins over the extension
echo 'print(1)' | wasabi exec - -l python       # code from standard input
wasabi exec solve.py --stdin-file input.txt     # give the program some input
```

| Option | Meaning |
|---|---|
| `FILE` | The source file; `-` reads the code from standard input. Exactly one of `FILE` and `-e` is required. |
| `-e, --code TEXT` | The code, instead of a file. Needs `-l`. |
| `-l, --language NAME` | A language name or alias, not case sensitive. Optional with a file. |
| `--stdin TEXT`, `--stdin-file FILE` | Input for the program (not both). |
| `--url URL` | Address of the service (also `WASABI_URL`; default `http://127.0.0.1:2000`). |

**Choosing the language from a file.** `exec` asks the service for its language list and picks the one whose manifest `filename` has the file's extension. If no installed language has it, the error lists the extensions that are known; if several different languages share it, the error names them and asks for `-l`. Code from standard input has no extension, so it needs `-l`.

**Exit codes** follow `timeout(1)` and `docker run`:

| Code | Meaning |
|---|---|
| the program's own | It ran and exited (also the compiler's code when compilation failed). |
| 124 | The program (or the compiler) hit the time limit. |
| 137 | It was killed, almost always by the memory limit. |
| 125 | Wasabi itself could not do it: the service was unreachable, the request was refused (the error says why, with its `error_code` and request id), or the file could not be read. |

Nothing else is printed on success, so `exec` can be used in pipes and scripts. Problems with wasabi (as opposed to the program) go to stderr, prefixed with `wasabi:`.

## test

The same run as `exec`, with the same options and exit code, but prints a report on stdout instead of just the program's output:

```
request    efb8371e-6f6f-4c0e-9b3a-0a8f1d2c3e4f
service    POST http://127.0.0.1:2000/v1/run -> 200 in 431 ms
language   python 3.12
result     ok (stage run, exit code 0)
timings    total 412 ms | queue 0 | start 310 | copy 41 | run 38 | cleanup 23
output     stdout 3 bytes, stderr 0 bytes
log        sudo journalctl _SYSTEMD_USER_UNIT=wasabi.service _UID=$(id -u wasabi) -o cat --no-pager | grep efb8371e-...
--- stdout
hi
```

It also shows the compiler's own output (warnings) when a compile step ran, and for a refused request it shows the error, its code and the request id. The `log` line is a ready-to-paste command that finds this exact request in the service log, so `test` is the first thing to run when something misbehaves. `service` shows the round trip as the client saw it; `total` in `timings` is what the service measured, so the difference is network and client overhead.

## serve

`wasabi serve --config /etc/wasabi/config.toml`. Loads the config and manifests, checks which images exist, listens on `server.bind`, and reloads manifests on `SIGHUP`. Logs are JSON on stdout (journald when run by systemd). See [operations](operations.md#logs).

## doctor

`wasabi doctor` checks as **you**, so it sees *your* Podman images, not the service's: language images live in the `wasabi` user's own storage. Missing images are therefore only warnings, and the message says so. To check the real installation, run **`wasabi doctor --as-service`** (it uses sudo to run `doctor` as the `wasabi` user against `/etc/wasabi/config.toml`).

Read-only checks, each printed as `[ ok ]`, `[warn]` or `[FAIL]` with a fix. Exits 1 if anything failed.

- config file parses; running as a non-root user; cgroup v2;
- rootless Podman; `subuid`/`subgid` entries for the user;
- `oci_runtime` is an absolute path to a working `runsc`; `ignore-cgroups` is set;
- systemd user scopes work; lingering is on (a failure only for the `wasabi` user, a warning for others);
- the `cpu`, `memory` and `pids` cgroup controllers are delegated to the user;
- the manifests are valid;
- per language: image present (a warning if not), and a test container starts under gVisor.

## setup

Asks `[y/N]` before each step and prints the exact command. `--dry-run` only prints the plan. `--yes` skips the prompts. Steps that already hold are skipped, so it is safe to re-run after a failure. Declining a required step stops the run; the last steps (health check, starting the service) can be declined and skipped.

1. Create the `wasabi` system user (home `/var/lib/wasabi`, no login shell).
2. Give it `subuid` and `subgid` ranges (65536 IDs each, above any existing range).
3. Enable lingering and wait for its systemd session.
4. Install the binary to `/usr/local/bin/wasabi` (skipped when installed by the package).
5. Create `/etc/wasabi` and `/etc/wasabi/languages` (mode 0750, group `wasabi`).
6. Write `/etc/wasabi/config.toml` from the given config (or the packaged example), pointing `languages_dir` at `/etc/wasabi/languages`.
7. Install the user service (skipped when provided by the package).
8. Run `doctor` as the `wasabi` user.
9. Enable and start the service.

`setup` installs **no languages**. Add them with `wasabi add`.

## add

```sh
wasabi add languages/lua.toml languages/zig.toml
wasabi add languages/*.toml
```

For each manifest, in order:

1. Validate it; check the name and file are safe.
2. Get the image: for `localhost/...` images, copy `images/<name>/Containerfile` (relative to the manifest's parent folder) to `/etc/wasabi/images/<name>/` and build it as `wasabi`; for other images, pull as `wasabi`.
3. Test that the image starts under gVisor and contains `sh`, `cat`, `sleep` and the language's compiler or interpreter.
4. Install the manifest into `/etc/wasabi/languages` (keeping a backup of any older version).
5. Validate the whole installed set as the `wasabi` user. If it fails, the change is **undone** and the language is reported as failed.

One failure does not stop the others. At the end, the service is told to reload once, and a summary lists what failed. The exit status is non-zero if anything failed. Re-running `add` on an installed language rebuilds or re-pulls it.

## reload and list

`wasabi reload` sends `SIGHUP` to the service. The outcome (added, updated, rejected) is in the service log. `wasabi list` prints each manifest with its state: `installed`, `NOT INSTALLED` or `disabled`.

## report

`wasabi report` prints everything; name sections to print only those.

| Section | Shows |
|---|---|
| `storage` | `podman system df`: images, containers, volumes, reclaimable space |
| `images` | Every image with its size, smallest first |
| `containers` | Containers left behind (should be none when idle) |
| `folders` | Size of `/var/lib/wasabi` and `/etc/wasabi`, free disk space |
| `memory` | The service's memory use and the number of running sandboxes |
| `languages` | Same as `list` |
| `disk` | `storage`, `images` and `folders` |
| `all` | Everything (the default) |

Image sizes are listed in full even when images share layers, so their sum exceeds the real disk use. "Reclaimable 100%" in `storage` only means no container is using the images right now.

## prune

Shows `podman system df`, asks for confirmation (`--yes` skips it), then deletes every image no running sandbox uses and all stopped containers, then reloads the service. **Every language shows `NOT INSTALLED` afterwards** until you run `wasabi add` again. It does not remove the user, config, manifests or service.

## uninstall

Same prompts and flags as `setup`. In order: stop the service; delete the `wasabi` user's containers and images; turn off lingering; end its session; delete the user and its home; remove its `subuid`/`subgid` lines; delete `/etc/wasabi`; delete `/usr/local/bin/wasabi` (and the old `wasabi-lite`). Steps whose target is already gone are skipped. It does not remove Podman, `runsc`, your project folder, or a package installation (use `sudo apt remove wasabi` for that). At the end it verifies that nothing is left and says so.
