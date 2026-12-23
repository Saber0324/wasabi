use crate::config::{Config, Language};
use serde::Serialize;
use std::{io, process::Stdio, time::{Duration, Instant}};
use tokio::{io::{AsyncRead, AsyncReadExt, AsyncWriteExt}, process::Command};

#[derive(Serialize, Clone)]
pub struct Stage { pub stdout: String, pub stderr: String, pub code: Option<i32>, pub signal: Option<&'static str>, pub output: String }
/// How long each stage took, in milliseconds. `None` means the stage did not run.
#[derive(Default, Clone, Copy, Debug)]
pub struct Timings {
    pub start_ms: u64,
    pub copy_ms: Option<u64>,
    pub compile_ms: Option<u64>,
    pub run_ms: Option<u64>,
    pub cleanup_ms: u64,
}

#[derive(Serialize)]
pub struct Execution {
    pub compile: Option<Stage>,
    pub run: Stage,
    #[serde(skip)]
    pub timings: Timings,
}

/// The sandbox itself failed (not the user's program): which stage, and the internal reason.
#[derive(Debug)]
pub struct Failed { pub stage: &'static str, pub message: String, pub timings: Timings }

/// Milliseconds since `start`.
pub fn since(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// One word for how a stage ended.
fn stage_outcome(stage: &Stage) -> &'static str {
    match (stage.code, stage.signal) {
        (Some(0), None) => "ok",
        (None, Some(_)) => "timeout",
        (_, Some(_)) => "killed",
        _ => "nonzero_exit",
    }
}

impl Execution {
    /// One word for how the whole request ended, for logs: `ok`, `nonzero_exit`, `timeout`, `killed`,
    /// or the same prefixed with `compile_` when the compiler is what failed.
    pub fn outcome(&self) -> &'static str {
        match self.compile.as_ref().filter(|c| c.code != Some(0)) {
            Some(c) => match stage_outcome(c) {
                "timeout" => "compile_timeout",
                "killed" => "compile_killed",
                _ => "compile_failed",
            },
            None => stage_outcome(&self.run),
        }
    }
}
pub struct Job<'a> { pub id: &'a str, pub code: &'a str, pub stdin: &'a str, pub args: &'a [String] }

pub trait SandboxBackend {
    fn execute(&self, cfg: &Config, lang: &Language, job: Job<'_>) -> impl Future<Output = Result<Execution, Failed>> + Send;
}
pub struct Gvisor;

/// Removes the container. `finish` is the normal path; `Drop` covers cancelled requests.
struct Cleanup { engine: String, name: String, armed: bool }
/// `-t 0` kills immediately: the sleeping PID 1 ignores SIGTERM and would otherwise survive 10 s.
async fn remove(engine: &str, name: &str) {
    let out = Command::new(engine).args(["rm", "-f", "-t", "0", name]).output().await;
    if !matches!(&out, Ok(o) if o.status.success()) { tracing::warn!(container = %name, "cleanup failed"); }
}
impl Cleanup {
    async fn finish(mut self) {
        self.armed = false;
        remove(&self.engine, &self.name).await;
    }
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        if self.armed {
            let (engine, name) = (self.engine.clone(), self.name.clone());
            tokio::spawn(async move { remove(&engine, &name).await });
        }
    }
}

async fn capped(mut pipe: impl AsyncRead + Unpin, limit: u64) -> io::Result<String> {
    let mut kept = Vec::new();
    (&mut pipe).take(limit).read_to_end(&mut kept).await?;
    tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await?;
    Ok(String::from_utf8_lossy(&kept).into_owned())
}

async fn call(engine: &str, args: &[String], input: &str, ms: u64, limit: u64) -> io::Result<Stage> {
    let mut child = Command::new(engine).args(args)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .kill_on_drop(true).spawn()?;
    let (Some(mut sin), Some(out), Some(err)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
        return Err(io::Error::other("missing pipe"));
    };
    let input = input.to_owned();
    // A program may exit without reading stdin, so a write error is fine.
    tokio::spawn(async move { let _ = sin.write_all(input.as_bytes()).await; });
    let out = tokio::spawn(capped(out, limit));
    let err = tokio::spawn(capped(err, limit));
    let (code, signal) = match tokio::time::timeout(Duration::from_millis(ms), child.wait()).await {
        Ok(status) => (status?.code(), None),
        Err(_) => { child.kill().await?; (None, Some("SIGKILL")) }
    };
    // After a timeout the program may still hold the pipes until the container is removed.
    let grab = |task: tokio::task::JoinHandle<io::Result<String>>| async {
        match tokio::time::timeout(Duration::from_secs(1), task).await {
            Ok(done) => done.map_err(io::Error::other)?,
            Err(_) => Ok(String::new()),
        }
    };
    let (stdout, stderr) = (grab(out).await?, grab(err).await?);
    let output = format!("{stdout}{stderr}");
    Ok(Stage { stdout, stderr, code, signal, output })
}

/// Replaces the confusing kill symptoms with a clear explanation.
fn explain_kill(stage: &mut Stage, what: &str) {
    let died = stage.code == Some(128) && stage.stderr.contains("containerManager.WaitPID");
    if died || stage.code == Some(137) {
        if died {
            stage.stderr.clear();
        }
        stage.stderr.push_str(&format!("{what} was killed (likely memory limit exceeded)\n"));
        stage.signal = Some("SIGKILL");
        stage.output = format!("{}{}", stage.stdout, stage.stderr);
    }
}

fn strings(items: &[&str]) -> Vec<String> { items.iter().map(ToString::to_string).collect() }

impl SandboxBackend for Gvisor {
    async fn execute(&self, cfg: &Config, lang: &Language, job: Job<'_>) -> Result<Execution, Failed> {
        let (rt, lim) = (&cfg.runtime, &cfg.limits);
        let (engine, max) = (rt.engine.as_str(), lim.max_output_bytes);
        let name = format!("wasabi-{}", job.id);
        let compile_ms = lang.compile_timeout_ms.unwrap_or(lim.default_compile_timeout_ms);
        let run_ms = lang.run_timeout_ms.unwrap_or(lim.default_run_timeout_ms);
        let mut t = Timings::default();
        let cleanup = Cleanup { engine: engine.into(), name: name.clone(), armed: true };

        let ran: Result<(Option<Stage>, Stage), (&'static str, String)> = async {
            // runsc cannot apply limits rootless, so a systemd user scope around the sandbox does.
            let cpus: f64 = lang.cpus.as_deref().unwrap_or(&lim.cpus).parse()
                .map_err(|e| ("config", format!("bad cpus value: {e}")))?;
            let mut start = strings(&["--user", "--scope", "--quiet", "--collect"]);
            start.push(format!("--unit={name}"));
            start.push(format!("--property=MemoryMax={}M", lang.memory_mib.unwrap_or(lim.memory_mib)));
            start.push("--property=MemorySwapMax=0".into());
            start.push(format!("--property=CPUQuota={:.0}%", cpus * 100.0));
            // TasksMax counts the sandbox's host threads, so it needs headroom.
            start.push(format!("--property=TasksMax={}", lim.pids_limit.max(256)));
            start.extend(strings(&["--", engine, "--cgroup-manager=cgroupfs", "run", "-d", "--rm",
                "--network=none", "--pull=never", "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges",
                "--user=65534:65534", "--entrypoint=sleep"]));
            start.push(format!("--name={name}"));
            start.push(format!("--runtime={}", rt.oci_runtime));
            // --runtime-flag is Podman-only.
            start.extend(rt.runtime_flags.iter().map(|f| format!("--runtime-flag={f}")));
            for dir in ["/work", "/tmp"] {
                start.push(format!("--mount=type=tmpfs,destination={dir},tmpfs-size={},tmpfs-mode=1777", rt.scratch_tmpfs_mib << 20));
            }
            // The container exits by itself if wasabi dies before cleanup.
            start.extend([lang.image.clone(), ((compile_ms + run_ms) / 1000 + 30).to_string()]);
            let began = Instant::now();
            let started = call("systemd-run", &start, "", 30_000, max).await;
            t.start_ms = since(began);
            let started = started.map_err(|e| ("start", e.to_string()))?;
            if started.code != Some(0) { return Err(("start", format!("start failed: {}", started.stderr))); }

            let exec = |cmd: Vec<String>| [strings(&["exec", "-i", &name]), cmd].concat();
            let write = exec(strings(&["sh", "-c", "cat > \"/work/$1\"", "sh", &lang.filename]));
            let began = Instant::now();
            let wrote = call(engine, &write, job.code, 10_000, max).await;
            t.copy_ms = Some(since(began));
            let wrote = wrote.map_err(|e| ("copy", e.to_string()))?;
            if wrote.code != Some(0) { return Err(("copy", format!("copy failed: {}", wrote.stderr))); }

            let mut compile = None;
            if !lang.compile.is_empty() {
                let began = Instant::now();
                let stage = call(engine, &exec(lang.compile.clone()), "", compile_ms, max).await;
                t.compile_ms = Some(since(began));
                let mut stage = stage.map_err(|e| ("compile", e.to_string()))?;
                explain_kill(&mut stage, "compiler");
                if stage.code != Some(0) {
                    // Nothing ran after the compiler; clients that only read `run` still see the error.
                    let run = stage.clone();
                    return Ok((Some(stage), run));
                }
                compile = Some(stage);
            }
            let cmd = [lang.run.as_slice(), job.args].concat();
            let began = Instant::now();
            let run = call(engine, &exec(cmd), job.stdin, run_ms, max).await;
            t.run_ms = Some(since(began));
            let mut run = run.map_err(|e| ("run", e.to_string()))?;
            explain_kill(&mut run, "program");
            Ok((compile, run))
        }.await;

        let began = Instant::now();
        cleanup.finish().await;
        t.cleanup_ms = since(began);
        match ran {
            Ok((compile, run)) => Ok(Execution { compile, run, timings: t }),
            Err((stage, message)) => Err(Failed { stage, message, timings: t }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn stage(code: Option<i32>, stdout: &str, stderr: &str) -> Stage {
        Stage { stdout: stdout.into(), stderr: stderr.into(), code, signal: None, output: format!("{stdout}{stderr}") }
    }

    fn execution(compile: Option<Stage>, run: Stage) -> Execution {
        Execution { compile, run, timings: Timings::default() }
    }

    #[test]
    fn outcomes_are_one_clear_word() {
        let killed = {
            let mut s = stage(Some(137), "", "");
            s.signal = Some("SIGKILL");
            s
        };
        let timed_out = Stage { signal: Some("SIGKILL"), ..stage(None, "", "") };
        assert_eq!(execution(None, stage(Some(0), "", "")).outcome(), "ok");
        assert_eq!(execution(None, stage(Some(3), "", "")).outcome(), "nonzero_exit");
        assert_eq!(execution(None, timed_out.clone()).outcome(), "timeout");
        assert_eq!(execution(None, killed.clone()).outcome(), "killed");
        assert_eq!(execution(Some(stage(Some(0), "", "")), stage(Some(0), "", "")).outcome(), "ok");
        let failed = stage(Some(1), "", "");
        assert_eq!(execution(Some(failed.clone()), failed).outcome(), "compile_failed");
        assert_eq!(execution(Some(timed_out.clone()), timed_out).outcome(), "compile_timeout");
        assert_eq!(execution(Some(killed.clone()), killed).outcome(), "compile_killed");
    }

    #[tokio::test]
    async fn capped_keeps_only_the_limit() {
        assert_eq!(capped(&b"hello world"[..], 5).await.expect("read"), "hello");
        assert_eq!(capped(&b"hi"[..], 5).await.expect("read"), "hi");
        assert_eq!(capped(&b"hi"[..], 0).await.expect("read"), "");
    }

    #[tokio::test]
    async fn capped_survives_invalid_utf8() {
        assert!(capped(&[0xff_u8, 0xfe, b'a'][..], 10).await.expect("read").ends_with('a'));
    }

    #[test]
    fn kills_are_explained() {
        let mut s = stage(Some(137), "partial", "");
        explain_kill(&mut s, "program");
        assert_eq!(s.signal, Some("SIGKILL"));
        assert!(s.stderr.starts_with("program was killed"), "{}", s.stderr);
        assert_eq!(s.output, format!("partial{}", s.stderr));

        let mut s = stage(Some(128), "", "waiting on pid 4: containerManager.WaitPID failed: EOF\n");
        explain_kill(&mut s, "compiler");
        assert!(s.stderr.starts_with("compiler was killed") && !s.stderr.contains("WaitPID"), "{}", s.stderr);
    }

    #[test]
    fn ordinary_failures_are_left_alone() {
        for code in [Some(0), Some(1), Some(2), Some(128), None] {
            let mut s = stage(code, "o", "e");
            explain_kill(&mut s, "program");
            assert_eq!((s.stderr.as_str(), s.signal), ("e", None), "{code:?}");
        }
    }

    #[tokio::test]
    async fn call_captures_streams_and_exit_code() {
        let s = call("sh", &strings(&["-c", "echo out; echo err >&2; exit 3"]), "", 5000, 1000).await.expect("ran");
        assert_eq!((s.stdout.as_str(), s.stderr.as_str(), s.code, s.signal), ("out\n", "err\n", Some(3), None));
        assert_eq!(s.output, "out\nerr\n");
    }

    #[tokio::test]
    async fn call_feeds_stdin() {
        let s = call("cat", &[], "héllo\n", 5000, 1000).await.expect("ran");
        assert_eq!(s.stdout, "héllo\n");
    }

    #[tokio::test]
    async fn call_kills_on_timeout() {
        let began = Instant::now();
        let s = call("sh", &strings(&["-c", "exec sleep 10"]), "", 300, 1000).await.expect("ran");
        assert_eq!((s.code, s.signal), (None, Some("SIGKILL")));
        assert!(began.elapsed() < Duration::from_secs(4));
    }

    #[tokio::test]
    async fn call_caps_output_without_blocking_the_program() {
        let s = call("sh", &strings(&["-c", "yes x | head -c 200000"]), "", 5000, 100).await.expect("ran");
        assert_eq!(s.stdout.len(), 100);
        assert_eq!(s.code, Some(0));
    }

    #[tokio::test]
    async fn call_reports_a_missing_program() {
        assert!(call("/no/such/program", &[], "", 1000, 10).await.is_err());
    }
}
