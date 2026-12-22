# Security

Wasabi runs code written by strangers, so it assumes every snippet is hostile. This page says what is protected, how, and where the gaps are. It describes the design; it is **not** a substitute for your own review, and no penetration test has been done yet.

## Layers around a snippet

1. **gVisor (`runsc`).** The program runs against a user-space kernel, so it never talks to the host kernel directly. This is the main isolation boundary.
2. **Container hardening.** No network, read-only image filesystem, all capabilities dropped, no privilege escalation, unprivileged user (uid 65534), writable space only in small tmpfs mounts.
3. **Rootless Podman.** The container engine runs as the unprivileged `wasabi` user. An escape from the sandbox would land in that account, not as root.
4. **Resource limits.** A systemd scope caps memory (no swap), CPU and task count; Wasabi enforces time and output limits.
5. **Ephemeral sandboxes.** One fresh container per request, removed afterwards. Users cannot see each other's data, and nothing persists.
6. **Least privilege for the service.** The service needs no sudo and no root. Only the CLI uses `sudo`, run by an administrator, for installation and for acting as the `wasabi` user.

## What is not protected

- **No authentication.** Anyone who can reach the port can run code. Keep `bind` on localhost, or add authentication in front.
- **No per-user rate limiting.** One client can fill the queue and cause `503` for others. The queue and slots bound the *damage* to the host, not the unfairness between users.
- **Image supply chain.** Images come from floating tags (`python:3.12-slim`, `alpine:edge`). An upstream change alters what runs, and nothing verifies image digests yet. Local images are built from the Containerfiles you ship, which pull packages from the network at build time.
- **Large responses.** Each output stream can reach 256 KiB by default, repeated in `stdout` and `output`. Clients should trim before displaying.
- **gVisor and Podman bugs.** The model is only as strong as these components. Keep them updated.
- **Limits depend on the systemd scope.** If the cgroup controllers are not delegated, memory and CPU limits silently do not apply. `wasabi doctor` checks this; a memory-hog test confirms it.
- **Timing and side channels.** Not considered.

## What an administrator can break

- `oci_runtime` pointing at a plain runtime instead of `runsc` removes the main isolation. Keep it `runsc`.
- Raising `memory_mib`, `cpus` or `max_concurrent` increases the host's exposure to resource exhaustion. Worst-case memory is `max_concurrent` times the largest `memory_mib`.
- Putting your own user in the `wasabi` group, or relaxing permissions on `/etc/wasabi`, widens who can change language definitions. A manifest controls which image and command run, so write access to `/etc/wasabi/languages` is code execution as `wasabi`.

## Reporting problems

Include the `request_id` and the relevant log lines, but **not** the offending source if it is itself an exploit; share that privately with the maintainer.
