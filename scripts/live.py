#!/usr/bin/env python3
"""Live test runner for a running wasabi service (standard library only).

  live.py                      run the whole suite against http://127.0.0.1:2000
  live.py --list               show the tests without running them
  live.py --only loop --only flood      run tests whose name contains any of these
  live.py --language zig       smoke-test one language only (repeatable)
  live.py --skip-slow          leave out the burst test
  live.py --report             print `wasabi report containers memory` at the end

To run a single program, use `wasabi exec FILE`; for a full report of one run, `wasabi test FILE`.

The suite includes deliberately hostile programs (fork bombs, memory hogs). Only point it at a
real wasabi sandbox, never at anything that runs code outside gVisor.
"""
import argparse, json, os, shutil, subprocess, sys, time, urllib.error, urllib.request
from concurrent.futures import ThreadPoolExecutor

URL = "http://127.0.0.1:2000"
USE_COLOR = sys.stdout.isatty() and "NO_COLOR" not in os.environ


def paint(code, text):
    return f"\033[{code}m{text}\033[0m" if USE_COLOR else text


green, red, yellow, dim, bold = (lambda t, c=c: paint(c, t) for c in (32, 31, 33, 2, 1))


# --- talking to the service ---------------------------------------------------------------

def call(method, path, body=None, raw=None, timeout=90):
    """Returns (status, parsed JSON or text, seconds)."""
    data = raw if raw is not None else (json.dumps(body).encode() if body is not None else None)
    req = urllib.request.Request(URL + path, data, {"content-type": "application/json"}, method=method)
    start = time.time()
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            status, text = r.status, r.read().decode(errors="replace")
    except urllib.error.HTTPError as e:
        status, text = e.code, e.read().decode(errors="replace")
    elapsed = time.time() - start
    try:
        return status, json.loads(text), elapsed
    except ValueError:
        return status, text, elapsed


def execute(language, code, stdin=None, raw=None):
    """Runs a snippet. Returns (status, answer, seconds)."""
    body = {"language": language, "code": code}
    if stdin is not None: body["stdin"] = stdin
    return call("POST", "/v1/run", raw=raw) if raw is not None else call("POST", "/v1/run", body)


def runtimes():
    status, data, _ = call("GET", "/v1/languages")
    if status != 200: sys.exit(f"cannot list languages: {status} {data}")
    return data


# --- test framework -----------------------------------------------------------------------

class Failure(Exception):
    pass


def check(condition, message):
    if not condition: raise Failure(message)


def ok200(status, data):
    check(status == 200, f"expected 200, got {status}: {str(data)[:200]}")
    return data


TESTS = []


def test(name, slow=False):
    def register(fn):
        TESTS.append((name, slow, fn))
        return fn
    return register


# One hello world, and one program that does not compile or parse, per language name.
HELLO = {
    "python": 'print("hello")', "bash": "echo hello", "lua": 'print("hello")',
    "c": '#include <stdio.h>\nint main(void) { puts("hello"); return 0; }',
    "go": 'package main\nimport "fmt"\nfunc main() { fmt.Println("hello") }',
    "rust": 'fn main() { println!("hello"); }',
    "java": 'public class Main { public static void main(String[] a) { System.out.println("hello"); } }',
    "zig": 'const std = @import("std");\npub fn main() void { std.debug.print("hello\\n", .{}); }',
    "odin": 'package main\nimport "core:fmt"\nmain :: proc() { fmt.println("hello") }',
    "javascript": 'console.log("hello")', "ruby": 'puts "hello"', "perl": 'print "hello\\n";', "php": '<?php echo "hello\\n";',
}
BROKEN = {
    "python": "def (", "c": "int main( {", "go": "package main\nfunc main( {", "rust": "fn main( {",
    "java": "public class Main { void", "zig": "pub fn main( {", "odin": "package main\nmain :: proc( {", "lua": "x = = 1",
}
ALIASES = {"py": "python", "python3": "python", "sh": "bash", "js": "javascript", "node": "javascript", "gcc": "c", "golang": "go"}


def canonical(name):
    return ALIASES.get(name, name)


def probe_language():
    names = {canonical(r["name"]) for r in runtimes()}
    return "python" if "python" in names else None


@test("service: health check")
def _():
    status, body, _ = call("GET", "/healthz")
    check((status, body) == (200, "ok"), f"{status} {body!r}")


@test("service: languages are listed")
def _():
    data = ok200(*call("GET", "/v1/languages")[:2])
    check(isinstance(data, list) and data, "no languages installed: run `wasabi add`")
    for r in data:
        check({"name", "version", "aliases", "extension"} <= set(r), f"odd entry {r}")


@test("errors: an unknown language is a clear 400")
def _():
    status, data, _ = execute("no-such-language", "x")
    check(status == 400 and data.get("error_code") == "unknown_runtime", f"{status} {data}")


@test("errors: bad bodies are 400 with a message")
def _():
    for raw in (b"not json", b"{}", b'{"language":"python"}', b'{"language":"python","code":5}'):
        status, data, _ = execute(None, None, raw=raw)
        check(status == 400 and data.get("message"), f"{raw!r}: {status} {data}")


@test("errors: fields from other APIs are refused, not ignored")
def _():
    body = {"language": "python", "code": "print(1)", "files": [{"content": "x"}]}
    status, data, _ = call("POST", "/v1/run", body)
    check(status == 400 and "unknown field" in data.get("message", ""), f"{status} {data}")


def smoke_tests():
    seen = set()
    for r in runtimes():
        language = canonical(r["name"])
        if language in HELLO and r["name"] not in seen:
            seen.add(r["name"])
            yield r["name"], r["version"], language


def make_smoke(name, version, language):
    @test(f"smoke: {name} {version} hello world")
    def _():
        status, data, secs = execute(name, HELLO[language])
        data = ok200(status, data)
        # Some languages print to stderr, so look at both streams.
        check("hello" in data["stdout"] + data["stderr"] and data["exit_code"] == 0,
              f"stage={data['stage']} exit={data['exit_code']} stdout={data['stdout'][:200]!r} stderr={data['stderr'][:200]!r}")
    if language in BROKEN:
        @test(f"smoke: {name} {version} reports a syntax or compile error")
        def _():
            status, data, _ = execute(name, BROKEN[language])
            data = ok200(status, data)
            check(data["exit_code"] != 0 and (data["stdout"] + data["stderr"]).strip(), f"exit={data['exit_code']} {data['stderr']!r}")


@test("python: stdin and unicode")
def _():
    lang = probe_language() or sys.exit("needs python")
    code = "import sys\nprint(sys.stdin.read().strip(), 'arg', 'héllo 🦀')"
    run = ok200(*execute(lang, code, stdin="in\n")[:2])
    check(run["stdout"] == "in arg héllo 🦀\n", repr(run["stdout"]))


@test("abuse: an infinite loop is stopped at the time limit")
def _():
    status, data, secs = execute("python", "while True: pass")
    run = ok200(status, data)
    check(run["signal"] == "SIGKILL" and run["exit_code"] is None, f"{run}")
    check(secs < 20, f"took {secs:.1f}s")


@test("abuse: an endless flood of output is capped")
def _():
    status, data, secs = execute("python", 'while True: print("x" * 1000)')
    run = ok200(status, data)
    check(run["signal"] == "SIGKILL", f"signal={run['signal']}")
    check(1000 <= len(run["stdout"]) <= 1 << 20, f"stdout was {len(run['stdout'])} bytes")


@test("abuse: a memory hog is killed")
def _():
    run = ok200(*execute("python", 'x = bytearray(2 * 1024**3)\nprint("limit NOT enforced")')[:2])
    check("NOT enforced" not in run["stdout"], "the program allocated 2 GiB")
    check(run["exit_code"] != 0, f"exit_code={run['exit_code']}")


@test("abuse: filling /tmp fails instead of using the disk")
def _():
    code = ("try:\n  f = open('/tmp/big', 'wb')\n  [f.write(b'0' * 1048576) for _ in range(500)]\n  f.flush()\n"
            "  print('NOT LIMITED')\nexcept OSError as e:\n  print('limited', e.errno)")
    run = ok200(*execute("python", code)[:2])
    check("NOT LIMITED" not in run["stdout"], "wrote 500 MiB")


@test("abuse: a fork bomb only hurts its own sandbox")
def _():
    status, data, secs = execute("python", "import os\nwhile True: os.fork()")
    ok200(status, data)
    check(secs < 30, f"took {secs:.1f}s")
    after = ok200(*execute("python", 'print("alive")')[:2])
    check("alive" in after["stdout"], "the service did not recover")


@test("abuse: the network is unreachable")
def _():
    code = ("import socket\ntry:\n  socket.create_connection(('1.1.1.1', 53), timeout=3)\n  print('NETWORK UP')\n"
            "except OSError as e:\n  print('no network')")
    run = ok200(*execute("python", code)[:2])
    check("NETWORK UP" not in run["stdout"], "the sandbox reached the internet")


@test("abuse: the sandbox cannot see host files")
def _():
    code = "import os\nprint(sorted(os.listdir('/home')))\nprint(os.path.exists('/var/lib/wasabi'))"
    run = ok200(*execute("python", code)[:2])
    check("True" not in run["stdout"], f"saw the host: {run['stdout']!r}")


@test("concurrency: infinite loops run side by side, not one after another")
def _():
    _, _, single = execute("python", "while True: pass")
    start = time.time()
    with ThreadPoolExecutor(3) as pool:
        results = list(pool.map(lambda _: execute("python", "while True: pass"), range(3)))
    total = time.time() - start
    for status, data, _ in results:
        check(ok200(status, data)["signal"] == "SIGKILL", "a loop was not stopped")
    check(total < single * 1.8 + 3, f"3 loops took {total:.1f}s but one takes {single:.1f}s")


@test("concurrency: a burst of 40 requests gets only 200 or 503", slow=True)
def _():
    with ThreadPoolExecutor(40) as pool:
        results = list(pool.map(lambda _: execute("python", "import time; time.sleep(2)")[0], range(40)))
    counts = {s: results.count(s) for s in set(results)}
    check(set(counts) <= {200, 503}, f"unexpected statuses {counts}")
    check(counts.get(200, 0) > 0, f"nothing succeeded {counts}")
    after = ok200(*execute("python", 'print("recovered")')[:2])
    check("recovered" in after["stdout"], "no recovery after the burst")


# --- running ------------------------------------------------------------------------------

def run_suite(args):
    for name, version, language in smoke_tests():
        if not args.language or name in args.language or language in args.language:
            make_smoke(name, version, language)
    selected = [(n, s, f) for n, s, f in TESTS
                if (not args.only or any(o in n for o in args.only)) and not (args.skip_slow and s)]
    if args.language and not args.only:
        selected = [t for t in selected if t[0].startswith(("smoke:", "service:"))]
    if args.list:
        for name, slow, _ in selected: print(name + (dim("  (slow)") if slow else ""))
        return 0
    if not selected: sys.exit("no tests selected")
    needs_python = any(n.startswith(("abuse", "python", "concurrency")) for n, _, _ in selected)
    if needs_python and not probe_language():
        print(yellow("python is not installed: skipping the tests that need it"))
        selected = [t for t in selected if not t[0].startswith(("abuse", "python", "concurrency"))]
    width = max(len(n) for n, _, _ in selected)
    failed = []
    began = time.time()
    for name, _, fn in selected:
        start = time.time()
        try:
            fn()
            print(f"{green('PASS')}  {name:<{width}}  {dim(f'{time.time() - start:5.1f}s')}")
        except Failure as e:
            failed.append(name)
            print(f"{red('FAIL')}  {name:<{width}}  {dim(f'{time.time() - start:5.1f}s')}\n        {red(str(e))}")
        except Exception as e:  # network errors, timeouts: report, keep going
            failed.append(name)
            print(f"{red('ERROR')} {name:<{width}}\n        {red(f'{type(e).__name__}: {e}')}")
    passed = len(selected) - len(failed)
    print(f"\n{bold(str(passed))} passed, {bold(str(len(failed)))} failed in {time.time() - began:.0f}s")
    if args.report and shutil.which("wasabi"):
        print(f"\n{bold('Leftovers and memory (wasabi report):')}")
        subprocess.run(["wasabi", "report", "containers", "memory"])
    elif args.report:
        print("`wasabi` is not on PATH; run `wasabi report containers memory` yourself")
    return 1 if failed else 0


def main():
    global URL, USE_COLOR
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--url", default=os.environ.get("WASABI_URL", URL), help="service address (default %(default)s)")
    p.add_argument("--no-color", action="store_true")
    p.add_argument("--only", action="append", help="run tests whose name contains this (repeatable)")
    p.add_argument("--language", action="append", help="smoke-test only this language (repeatable)")
    p.add_argument("--skip-slow", action="store_true")
    p.add_argument("--list", action="store_true")
    p.add_argument("--report", action="store_true", help="run `wasabi report containers memory` afterwards")
    args = p.parse_args()
    URL = args.url.rstrip("/")
    if args.no_color: USE_COLOR = False
    try:
        sys.exit(run_suite(args))
    except urllib.error.URLError as e:
        sys.exit(f"cannot reach {URL}: {e.reason}")


if __name__ == "__main__":
    main()
