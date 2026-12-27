# HTTP API

A small JSON API with three endpoints. Every response, success or error, carries an `x-request-id` header; the same id is in the body and in the service log, so quote it when reporting a problem.

| Method and path | Purpose |
|---|---|
| `GET /healthz` | Liveness check; returns `ok`. |
| `GET /v1/languages` | Languages that can run now. |
| `POST /v1/run` | Run a snippet. |

For quick runs from a terminal, use [`wasabi exec` and `wasabi test`](cli.md#exec) instead of writing HTTP by hand.

## GET /v1/languages

```json
[
  {"name": "c", "version": "16", "aliases": ["gcc"], "extension": "c"},
  {"name": "python", "version": "3.12", "aliases": ["py", "python3"], "extension": "py"}
]
```

Only enabled, **installed** languages are listed, sorted by name. `extension` is the extension of the file name the language expects (`py` for `main.py`), or `null`; `wasabi exec FILE` uses it to choose a language.

## POST /v1/run

Request:

```json
{
  "language": "python",
  "code": "print(input())",
  "stdin": "hello"
}
```

| Field | Required | Notes |
|---|---|---|
| `language` | yes | A language name or alias, **ignoring case** (`python`, `Python`, `py`). |
| `code` | yes | The source code. |
| `stdin` | no | Text fed to the program. `null` means none. |

That is all. The request is deliberately minimal:

- **One source file per request.** Its name comes from the language's manifest, not the client.
- **No version.** The version is whatever the manifest configures; if several versions of a language are configured, the highest installed one runs. The answer says which.
- **No client-side limits.** Time, memory and output limits are set by the administrator per language.
- **Unknown fields are refused**, not ignored: a request with `files`, `version`, `args` and so on fails with `400` and a message naming the field. That keeps a request written for another API from being half understood, and leaves room to add optional fields later without breaking anyone.
- There is **no limit on code length** beyond `max_body_bytes` (default 64 KiB); a client such as Discord enforces its own.

Answer (`200`):

```json
{
  "request_id": "efb8371e-6f6f-4c0e-9b3a-0a8f1d2c3e4f",
  "language": "python",
  "version": "3.12",
  "stage": "run",
  "outcome": "ok",
  "exit_code": 0,
  "signal": null,
  "stdout": "hello\n",
  "stderr": "",
  "compile": null,
  "timings_ms": {"total": 412, "queue": 0, "start": 310, "copy": 41, "compile": null, "run": 38, "cleanup": 23}
}
```

| Field | Meaning |
|---|---|
| `request_id` | Identifies the request in the log; same as the `x-request-id` header. |
| `language`, `version` | What actually ran. |
| `stage` | Which stage produced the result below: `run`, or `compile` when the compiler failed or was stopped. |
| `outcome` | How it ended, see below. |
| `exit_code` | Exit code of that stage, or `null` if it was stopped by the time limit. |
| `signal` | `"SIGKILL"` when the stage was stopped (time limit) or killed (memory); otherwise `null`. |
| `stdout`, `stderr` | Captured text of that stage, each cut at `max_output_bytes`. |
| `compile` | The compiler's own output (`exit_code`, `signal`, `stdout`, `stderr`) when a compile step ran **and succeeded**, for warnings. Otherwise `null`. |
| `timings_ms` | Where the time went. A stage that did not run is `null`. Informational; the same numbers are in the service log. |

Because the stage that decided the outcome is always at the top level, a client that only reads `stdout`, `stderr` and `exit_code` shows the right thing, including compiler errors.

| `outcome` | Meaning |
|---|---|
| `ok` | The program exited with code 0. |
| `nonzero_exit` | The program exited with another code. |
| `timeout` | The program hit the time limit and was stopped. |
| `killed` | The program was killed, almost always the memory limit. `stderr` says so. |
| `compile_failed`, `compile_timeout`, `compile_killed` | The same three, for the compile stage (`stage` is `compile`). |

A **`200` does not mean the program succeeded**: look at `outcome`. A program that fails, crashes, times out or runs out of memory is still a `200`.

## Errors

Every error is `{"message": "...", "request_id": "...", "error_code": "..."}`. `message` is for people and may be reworded; **`error_code` is stable** and meant for programs.

| Status | `error_code` | Message | Meaning |
|---|---|---|---|
| 400 | `bad_request` | (parser text) | Not valid JSON, a field is missing or has the wrong type, or there is an unknown field. |
| 400 | `unknown_runtime` | `unknown runtime` | No enabled language has that name or alias. |
| 400 | `not_installed` | `language detected but not installed: ask the administrator to install it` | The manifest exists but its image does not (`wasabi add` it). |
| 413 | `body_too_large` | `request body is larger than N bytes` | Body larger than `max_body_bytes`. |
| 503 | `queue_full` | `queue full` | Running slots and the waiting queue are both full. Retry later. |
| 503 | `server_busy` | `server busy` | Waited `acquire_timeout_ms` for a slot without getting one. |
| 502 | `sandbox_failed` | `sandbox failure` | Wasabi could not run the container. The reason is in the service log under the `request_id`; it is not returned. |
| 504 | `deadline_exceeded` | `request exceeded its overall time limit` | A stage stalled past the overall deadline (compile timeout + run timeout + `deadline_slack_ms`). |

Other paths answer `404`, and a wrong method on a known path answers `405`.

**Client advice:** check the HTTP status *before* reading the body as a result. Error bodies have a different shape (`message`, no `stdout`), and a client that always decodes a result will show an unrelated decoding error instead of the message.
