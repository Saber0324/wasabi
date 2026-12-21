use crate::config::{Config, Language};
use serde::Serialize;
use std::{io, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

#[derive(Serialize, Clone)]
pub struct Stage {
    pub stdout: String,
    pub stderr: String,
    pub code: Option<i32>,
    pub signal: Option<&'static str>,
    pub output: String,
}

#[derive(Serialize)]
pub struct Execution {
    pub compile: Option<Stage>,
    pub run: Stage,
}

pub struct Job<'a> {
    pub id: &'a str,
    pub code: &'a str,
    pub stdin: &'a str,
    pub args: &'a [String],
}

pub trait SandboxBackend {
    fn execute(
        &self,
        cfg: &Config,
        lang: &Language,
        job: Job<'_>,
    ) -> impl Future<Output = io::Result<Execution>> + Send;
}
pub struct Gvisor;

/// Removes the container even if the request is cancelled.
struct Cleanup {
    engine: String,
    name: String,
}
impl Drop for Cleanup {
    fn drop(&mut self) {
        let (engine, name) = (self.engine.clone(), self.name.clone());
        tokio::spawn(async move {
            let out = Command::new(engine)
                .args(["rm", "-f", &name])
                .output()
                .await;
            if !matches!(&out, Ok(o) if o.status.success()) {
                tracing::warn!(container = %name, "cleanup failed");
            }
        });
    }
}

async fn capped(mut pipe: impl AsyncRead + Unpin, limit: u64) -> io::Result<String> {
    let mut kept = Vec::new();
    (&mut pipe).take(limit).read_to_end(&mut kept).await?;
    tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await?;
    Ok(String::from_utf8_lossy(&kept).into_owned())
}

/// Replaces the confusing kill symptoms with a clear explanation.
fn explain_kill(stage: &mut Stage, what: &str) {
    let died = stage.code == Some(128) && stage.stderr.contains("containerManager.WaitPID");
    if died || stage.code == Some(137) {
        if died {
            stage.stderr.clear();
        }
        stage.stderr.push_str(&format!(
            "{what} was killed (likely memory limit exceeded)\n"
        ));
        stage.signal = Some("SIGKILL");
        stage.output = format!("{}{}", stage.stdout, stage.stderr);
    }
}
async fn call(
    engine: &str,
    args: &[String],
    input: &str,
    ms: u64,
    limit: u64,
) -> io::Result<Stage> {
    let mut child = Command::new(engine)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let (Some(mut sin), Some(out), Some(err)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(io::Error::other("missing pipe"));
    };
    let input = input.to_owned();
    // A program may exit without reading stdin, so a write error is fine.
    tokio::spawn(async move {
        let _ = sin.write_all(input.as_bytes()).await;
    });
    let out = tokio::spawn(capped(out, limit));
    let err = tokio::spawn(capped(err, limit));
    let (code, signal) = match tokio::time::timeout(Duration::from_millis(ms), child.wait()).await {
        Ok(status) => (status?.code(), None),
        Err(_) => {
            child.kill().await?;
            (None, Some("SIGKILL"))
        }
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
    Ok(Stage {
        stdout,
        stderr,
        code,
        signal,
        output,
    })
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(ToString::to_string).collect()
}

impl SandboxBackend for Gvisor {
    async fn execute(&self, cfg: &Config, lang: &Language, job: Job<'_>) -> io::Result<Execution> {
        let (rt, lim) = (&cfg.runtime, &cfg.limits);
        let (engine, max) = (rt.engine.as_str(), lim.max_output_bytes);
        let name = format!("wasabi-{}", job.id);
        let compile_ms = lang
            .compile_timeout_ms
            .unwrap_or(lim.default_compile_timeout_ms);
        let run_ms = lang.run_timeout_ms.unwrap_or(lim.default_run_timeout_ms);
        let _cleanup = Cleanup {
            engine: engine.into(),
            name: name.clone(),
        };

        // runsc cannot apply limits rootless, so a systemd user scope around the sandbox does.
        let cpus: f64 = lang
            .cpus
            .as_deref()
            .unwrap_or(&lim.cpus)
            .parse()
            .map_err(io::Error::other)?;
        let mut start = strings(&["--user", "--scope", "--quiet", "--collect"]);
        start.push(format!("--unit={name}"));
        start.push(format!(
            "--property=MemoryMax={}M",
            lang.memory_mib.unwrap_or(lim.memory_mib)
        ));
        start.push("--property=MemorySwapMax=0".into());
        start.push(format!("--property=CPUQuota={:.0}%", cpus * 100.0));
        // TasksMax counts the sandbox's host threads, so it needs headroom.
        start.push(format!("--property=TasksMax={}", lim.pids_limit.max(256)));
        start.extend(strings(&[
            "--",
            engine,
            "--cgroup-manager=cgroupfs",
            "run",
            "-d",
            "--rm",
            "--network=none",
            "--pull=never",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--user=65534:65534",
            "--entrypoint=sleep",
        ]));
        start.push(format!("--name={name}"));
        start.push(format!("--runtime={}", rt.oci_runtime));
        // --runtime-flag is Podman-only.
        start.extend(
            rt.runtime_flags
                .iter()
                .map(|f| format!("--runtime-flag={f}")),
        );
        for dir in ["/work", "/tmp"] {
            start.push(format!(
                "--mount=type=tmpfs,destination={dir},tmpfs-size={},tmpfs-mode=1777",
                rt.scratch_tmpfs_mib << 20
            ));
        }
        // The container exits by itself if wasabi dies before cleanup.
        start.extend([
            lang.image.clone(),
            ((compile_ms + run_ms) / 1000 + 30).to_string(),
        ]);
        let started = call("systemd-run", &start, "", 30_000, max).await?;
        if started.code != Some(0) {
            return Err(io::Error::other(format!(
                "start failed: {}",
                started.stderr
            )));
        }

        let exec = |cmd: Vec<String>| [strings(&["exec", "-i", &name]), cmd].concat();
        let write = exec(strings(&[
            "sh",
            "-c",
            "cat > \"/work/$1\"",
            "sh",
            &lang.filename,
        ]));
        let wrote = call(engine, &write, job.code, 10_000, max).await?;
        if wrote.code != Some(0) {
            return Err(io::Error::other(format!("copy failed: {}", wrote.stderr)));
        }

        let mut compile = None;
        if !lang.compile.is_empty() {
            let mut stage = call(engine, &exec(lang.compile.clone()), "", compile_ms, max).await?;
            explain_kill(&mut stage, "compiler");
            if stage.code != Some(0) {
                return Ok(Execution {
                    run: stage.clone(),
                    compile: Some(stage),
                });
            }
            compile = Some(stage);
        }
        let cmd = [lang.run.as_slice(), job.args].concat();
        let mut run = call(engine, &exec(cmd), job.stdin, run_ms, max).await?;
        explain_kill(&mut run, "program");
        Ok(Execution { compile, run })
    }
}
