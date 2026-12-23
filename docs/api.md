# HTTP API

The API is small and Piston-compatible for the two calls a bot needs. Everything is JSON. Every response, success or error, carries an `x-request-id` header, and error bodies repeat it; quote it when reporting a problem, because the same id appears in the service log.

| Method and path | Purpose |
| --- | --- |
| `GET /healthz` | Liveness check; returns `ok`. |
| `GET /api/v2/runtimes` | Languages that can run now. |
| `POST /api/v2/execute` | Run a snippet. |

## GET /api/v2/runtimes

```json
[
  {"language": "python", "version": "3.12", "aliases": ["py", "python3"]},
  {"language": "c", "version": "16", "aliases": ["gcc"]}
]
```

Only enabled, **installed** languages are listed.

## POST /api/v2/execute

Request:

```json
{
  "language": "python",
  "version": "*",
  "files": [{"content": "print(input())"}],
  "stdin": "hello",
  "args": ["--flag"]
}
```

| Field | Required | Notes |
| --- | --- | --- |
| `language` | yes | A language name or alias. |
| `version` | no | Exact version string, or `*` or omitted for the highest installed version. Not a range. |
| `files` | yes | **Exactly one** file. Only `content` is used; a `name` field is accepted and ignored. The file gets the manifest's `filename`. |
| `stdin` | no | Text fed to the program. `null` is accepted. |
| `args` | no | Extra command-line arguments appended to the run command. `null` is accepted. |

There is no limit on code length beyond `max_body_bytes` (default 64 KiB); per-request time and memory limits cannot be set by the client.

Response (`200`):

```json
{
  "language": "python",
  "version": "3.12",
  "compile": null,
  "run": {
    "stdout": "hello\n",
    "stderr": "",
    "code": 0,
    "signal": null,
    "output": "hello\n"
  }
}
```

| Field | Meaning |
| --- | --- |
| `compile` | `null` for interpreted languages; otherwise the result of the compile stage. |
| `run` | Result of the run stage. If the compile stage failed, `run` repeats the compile result so a client that only reads `run` still shows the error. |
| `stdout`, `stderr` | Captured text, each cut at `max_output_bytes`. |
| `code` | Exit code, or `null` if the program was killed by the time limit. |
| `signal` | `"SIGKILL"` when the time limit killed the program (or Wasabi detected a memory kill); otherwise `null`. |
| `output` | `stdout` followed by `stderr`. |

A **200 does not mean the program succeeded**: check `code`. A user program that fails, crashes, times out or exceeds memory is still a `200`.

Kills are reported in plain language in `stderr`: for example `program was killed (likely memory limit exceeded)`, or `compiler was killed ...`. A time-limit kill has `code: null` and `signal: "SIGKILL"` with empty stderr.

## Errors

Every error is `{"message": "...", "request_id": "...", "error_code": "..."}`. `message` is for people and may be reworded; **`error_code` is stable** and meant for programs.

| Status | `error_code` | Message | Meaning |
| --- | --- | --- | --- |
| 400 | `bad_request` | (parser text) | Body is not valid JSON, or fields are missing or have the wrong type. |
| 400 | `one_file_required` | `exactly one file is supported` | `files` must have one entry. |
| 400 | `unknown_runtime` | `unknown runtime` | No manifest matches the language and version. |
| 400 | `not_installed` | `language detected but not installed: ask the administrator to install it` | The manifest exists but its image does not (`wasabi add` it). |
| 413 | `body_too_large` | `request body is larger than N bytes` | Body larger than `max_body_bytes`. |
| 503 | `queue_full` | `queue full` | Running slots and the waiting queue are both full. Retry later. |
| 503 | `server_busy` | `server busy` | Waited `acquire_timeout_ms` for a slot without getting one. |
| 502 | `sandbox_failed` | `sandbox failure` | Wasabi could not run the container. The reason is in the service log under the `request_id`; it is not returned. |
| 504 | `deadline_exceeded` | `request exceeded its overall time limit` | A stage stalled past the overall deadline (compile timeout + run timeout + `deadline_slack_ms`). |

**Client advice:** check the HTTP status *before* decoding the body as a result. Error bodies have a different shape (`message`, not `run`), and a client that always decodes the result type will show an unrelated decoding error instead of the message.

## Differences from Piston

- One file per request; no multi-file projects.
- `files[].name` is ignored.
- `version` is an exact string or `*`, not a semver range.
- No per-request `run_timeout`, `compile_memory_limit` and similar; limits are set by the administrator per language.
- No package-management endpoints; languages are managed with the CLI.
- `compile` is `null` (not absent) for interpreted languages; `run` is never `null`.
