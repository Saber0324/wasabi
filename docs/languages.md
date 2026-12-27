# Adding languages

A language is a manifest (`languages/<name>.toml`, see [configuration](configuration.md#language-manifests)) plus an image that contains its tools. Install it with `wasabi add`; no restart is needed.

## Image requirements

Whatever the image, it must have:

- `sh`, `cat` and `sleep` (Wasabi uses them to start the container and copy the source in);
- the compiler or interpreter on the default `PATH`, runnable as an unprivileged user (uid 65534) on a read-only filesystem;
- everything it needs at run time already inside it: sandboxes have no network.

`wasabi add` checks the tools exist and that the image starts under gVisor before installing the manifest.

## How clients pick a language

Requests name a language (or an alias) and the match **ignores case**. `wasabi exec FILE` instead looks at the file's extension and picks the installed language whose manifest `filename` has the same extension (`main.py` makes `.py` files Python). If two *different* languages share an extension (say `bash` and `dash`, both `main.sh`), `exec` asks for `-l` instead of guessing, so avoid that overlap when you can.

## Using a stock image

If an official image fits (for example `python:3.12-slim`, `gcc:16`, `golang:alpine`), put its name in `image`. It is pulled as the `wasabi` user:

```toml
name = "python"
version = "3.12"
aliases = ["py", "python3"]
image = "docker.io/library/python:3.12-slim"
filename = "main.py"
run = ["python3", "/work/main.py"]
```

Prefer `-slim` or Alpine variants to keep disk use down. Alpine uses musl instead of glibc; it works for most languages, and when it does not, use Debian slim.

## Building your own image

When there is no suitable image, write a `Containerfile` at `images/<name>/Containerfile` and name the image `localhost/<something>`:

```
images/lua/Containerfile
languages/lua.toml        # image = "localhost/wasabi-lua:5.4"
```

`wasabi add languages/lua.toml` copies the Containerfile to `/etc/wasabi/images/lua/` and builds it as `wasabi`. Only the Containerfile is copied, so it cannot `COPY` other files. Package installation happens at build time, which has network access; sandboxes at run time do not.

## Worked examples

**Compiled language, stock image (C)**

```toml
name = "c"
version = "16"
aliases = ["gcc"]
image = "docker.io/library/gcc:16"
filename = "main.c"
compile = ["gcc", "-O2", "/work/main.c", "-o", "/work/app"]
run = ["/work/app"]
compile_timeout_ms = 10000
```

**Odin: own image, more memory and time.** The compiler needs a linker and libc headers, and uses a lot of memory.

```
# images/odin/Containerfile
FROM docker.io/library/alpine:edge
RUN apk add --no-cache -X https://dl-cdn.alpinelinux.org/alpine/edge/testing odin \
 && apk add --no-cache clang musl-dev binutils lld gcc
```

```toml
name = "odin"
version = "0.2026.07"
image = "localhost/odin:edge"
filename = "main.odin"
compile = ["odin", "build", "/work/main.odin", "-file", "-o:minimal", "-out:/tmp/app"]
run = ["/tmp/app"]
memory_mib = 1024
compile_timeout_ms = 30000
```

**Zig: more CPU.** Zig recompiles its standard library on every request, which takes about 6 s even for hello world.

```toml
name = "zig"
version = "0.17.1"
image = "localhost/zig:edge"
filename = "main.zig"
compile = ["zig", "build-exe", "/work/main.zig", "-O", "ReleaseSmall", "-femit-bin=/tmp/app",
           "--cache-dir", "/work/.zig-cache", "--global-cache-dir", "/work/.zig-global"]
run = ["/tmp/app"]
memory_mib = 1024
cpus = "3.0"
compile_timeout_ms = 30000
```

Zig's `std.debug.print` writes to **stderr**, so look for the output there. Pre-building a cache into the image was tried and saved only about 0.4 s, so it is not used.

## Choosing limits

Start with the defaults and raise a limit only when a language needs it:

- A compile killed with no message, or `...killed (likely memory limit exceeded)`: raise `memory_mib`. Compilers that use LLVM (Odin, Zig, Rust, Go builds) often need 1 GiB or more.
- Slow compiles: a higher `cpus` helps compilers that use several threads (Zig went from about 7.7 s to 6 s).
- A compile that times out: raise `compile_timeout_ms`.

Remember that worst-case memory is `max_concurrent` times the largest `memory_mib`.

## Checklist for a new language

1. Write the manifest (and a Containerfile if needed).
2. `wasabi add languages/<name>.toml`.
3. Test hello world, a compile error, an infinite loop and a memory hog through the API (see [development](development.md#manual-tests)).
4. Watch `sudo journalctl -k | grep -i "out of memory"` for memory kills while testing.
5. Commit the manifest and the Containerfile together.

## Removing or disabling

Set `enabled = false` in the installed manifest, or delete the file from `/etc/wasabi/languages/`, then `wasabi reload`. To free the disk space, run `wasabi prune` (which deletes all unused images) and re-add what you still want.
