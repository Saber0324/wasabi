//! Test harness: starts the real `wasabi serve` against a fake container engine.
#![allow(dead_code)]

use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    thread,
    time::{Duration, Instant},
};

pub const WASABI: &str = env!("CARGO_BIN_EXE_wasabi");
const ROOT: &str = env!("CARGO_MANIFEST_DIR");

#[derive(Clone)]
pub struct Settings {
    pub max_concurrent: usize,
    pub queue_capacity: usize,
    pub acquire_timeout_ms: u64,
    pub max_output_bytes: u64,
    pub max_body_bytes: usize,
    pub compile_timeout_ms: u64,
    pub run_timeout_ms: u64,
    pub deadline_slack_ms: u64,
    pub log_level: String,
    pub log_format: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self { max_concurrent: 6, queue_capacity: 32, acquire_timeout_ms: 5000, max_output_bytes: 262_144,
            max_body_bytes: 65_536, compile_timeout_ms: 6000, run_timeout_ms: 3000, deadline_slack_ms: 60_000,
            log_level: "info".into(), log_format: "json".into() }
    }
}

pub fn config_text(s: &Settings, port: u16, dir: &Path, engine: &str) -> String {
    format!(
        r#"[server]
bind = "127.0.0.1:{port}"
max_body_bytes = {}

[pool]
max_concurrent = {}
queue_capacity = {}
acquire_timeout_ms = {}

[runtime]
engine = "{engine}"
oci_runtime = "runsc"
runtime_flags = []
languages_dir = "{}"
scratch_tmpfs_mib = 64

[limits]
default_compile_timeout_ms = {}
default_run_timeout_ms = {}
max_output_bytes = {}
memory_mib = 256
cpus = "1.0"
pids_limit = 64
deadline_slack_ms = {}

[logging]
level = "{}"
format = "{}"
"#,
        s.max_body_bytes, s.max_concurrent, s.queue_capacity, s.acquire_timeout_ms,
        dir.join("languages").display(), s.compile_timeout_ms, s.run_timeout_ms, s.max_output_bytes, s.deadline_slack_ms, s.log_level, s.log_format
    )
}

/// A manifest for a language whose "programs" are shell scripts. `extra` lines are appended.
pub fn manifest(name: &str, version: &str, extra: &str) -> String {
    format!("name = {name:?}\nversion = {version:?}\nimage = \"localhost/fake:ok\"\nfilename = \"main.sh\"\nrun = [\"sh\", \"/work/main.sh\"]\n{extra}")
}

/// A manifest with the run (and compile) commands given by the test.
pub fn custom(name: &str, body: &str) -> String {
    format!("name = {name:?}\nversion = \"1\"\nimage = \"localhost/fake:ok\"\nfilename = \"main.sh\"\n{body}")
}

pub fn unique_dir(prefix: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// A port no other test in this process uses. Asking the OS for a free port and releasing it is racy:
/// two tests can get the same one, and the loser would end up talking to the winner's server.
fn next_port() -> u16 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let slot = (std::process::id() % 1000) as u16 * 40;
    loop {
        let port = 20_000 + slot + (NEXT.fetch_add(1, Ordering::Relaxed) % 40) as u16;
        if TcpListener::bind(("127.0.0.1", port)).is_ok() { return port; }
    }
}

/// A directory that is deleted when dropped, even if the test panics first.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(prefix: &str) -> Self { Self(unique_dir(prefix)) }
    pub fn path(&self) -> &Path { &self.0 }
}

impl Drop for TempDir {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.body))
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

fn dechunk(mut s: &str) -> String {
    let mut out = String::new();
    while let Some((size, rest)) = s.split_once("\r\n") {
        let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
        if n == 0 || rest.len() < n + 2 { break; }
        out.push_str(&rest[..n]);
        s = &rest[n + 2..];
    }
    out
}

pub fn http(port: u16, method: &str, path: &str, body: Option<&str>) -> Reply {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(60))).expect("timeout");
    let body = body.unwrap_or("");
    let request = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    // The server may answer and close before reading a large body.
    let _ = stream.write_all(request.as_bytes());
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, rest) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut lines = head.lines();
    let status = lines.next().and_then(|l| l.split(' ').nth(1)).and_then(|s| s.parse().ok()).unwrap_or(0);
    let headers: Vec<(String, String)> = lines.filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned())).collect();
    let chunked = headers.iter().any(|(k, v)| k == "transfer-encoding" && v.contains("chunked"));
    Reply { status, headers, body: if chunked { dechunk(rest) } else { rest.to_owned() } }
}

/// Runs a snippet on the server listening at `port`.
pub fn execute_on(port: u16, language: &str, code: &str) -> Reply {
    let body = json!({"language": language, "files": [{"content": code}]});
    http(port, "POST", "/api/v2/execute", Some(&body.to_string()))
}

pub struct Server {
    child: Child,
    pub port: u16,
    pub dir: PathBuf,
    // Declared last, so the directory goes only after the child has been stopped.
    _tmp: TempDir,
}

impl Server {
    pub fn start(settings: Settings, manifests: &[(&str, String)]) -> Self {
        Self::try_start(settings, manifests).unwrap_or_else(|e| panic!("server did not start: {e}"))
    }

    pub fn try_start(settings: Settings, manifests: &[(&str, String)]) -> Result<Self, String> {
        // Another process may still grab the port between the probe and the bind; then try again.
        let mut last = String::new();
        for _ in 0..5 {
            match Self::spawn(&settings, manifests) {
                Err(e) if e.contains("in use") => last = e,
                other => return other,
            }
        }
        Err(last)
    }

    fn spawn(settings: &Settings, manifests: &[(&str, String)]) -> Result<Self, String> {
        let tmp = TempDir::new("wasabi-it");
        let dir = tmp.path().to_path_buf();
        let state = dir.join("state");
        fs::create_dir_all(dir.join("languages")).expect("languages dir");
        fs::create_dir_all(&state).expect("state dir");
        for (name, text) in manifests {
            fs::write(dir.join("languages").join(name), text).expect("manifest");
        }
        let port = next_port();
        let engine = format!("{ROOT}/tests/fixtures/fake-engine.sh");
        let config = dir.join("config.toml");
        fs::write(&config, config_text(settings, port, &dir, &engine)).expect("config");
        let log = fs::File::create(dir.join("server.log")).expect("log file");
        let path = format!("{ROOT}/tests/fixtures/bin:{}", std::env::var("PATH").unwrap_or_default());
        let child = Command::new(WASABI)
            .args(["serve", "-c"]).arg(&config)
            .env("PATH", path).env("FAKE_STATE", &state)
            .stdout(Stdio::from(log.try_clone().expect("clone"))).stderr(Stdio::from(log))
            .spawn().expect("spawn wasabi");
        let mut server = Self { child, port, dir, _tmp: tmp };
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = server.child.try_wait().expect("wait") {
                return Err(format!("exited with {status}:\n{}", server.server_log()));
            }
            // Ready means: our own process logged that it is listening, and the port answers. When the
            // log level hides that line, settle for the port answering while the process is still alive.
            let logs_listening = matches!(settings.log_level.as_str(), "info" | "debug" | "trace");
            let answering = TcpStream::connect(("127.0.0.1", port)).is_ok();
            if answering && (logs_listening && server.server_log().contains("listening") || !logs_listening) {
                return Ok(server);
            }
            if Instant::now() > deadline { return Err("timed out waiting for the server".into()); }
            thread::sleep(Duration::from_millis(25));
        }
    }

    pub fn get(&self, path: &str) -> Reply { http(self.port, "GET", path, None) }
    pub fn post(&self, path: &str, body: &str) -> Reply { http(self.port, "POST", path, Some(body)) }
    pub fn execute(&self, language: &str, code: &str) -> Reply { execute_on(self.port, language, code) }

    /// `name@version` of every language the service lists.
    pub fn runtimes(&self) -> Vec<String> {
        let list = self.get("/api/v2/runtimes").json();
        let mut v: Vec<String> = list.as_array().expect("array").iter()
            .map(|r| format!("{}@{}", r["language"].as_str().unwrap_or(""), r["version"].as_str().unwrap_or(""))).collect();
        v.sort();
        v
    }

    /// Every JSON line of the server log, parsed.
    pub fn log_events(&self) -> Vec<Value> {
        self.server_log().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    /// The log event that ends the request with this id (finished, failed or rejected).
    pub fn event_for(&self, id: &str) -> Value {
        let ends = ["request finished", "request failed", "request rejected"];
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let found = self.log_events().into_iter()
                .find(|e| e["request_id"] == id && e["message"].as_str().is_some_and(|m| ends.contains(&m)));
            if let Some(event) = found { return event; }
            assert!(Instant::now() < deadline, "no closing log event for request {id}\n{}", self.server_log());
            thread::sleep(Duration::from_millis(25));
        }
    }

    pub fn server_log(&self) -> String { fs::read_to_string(self.dir.join("server.log")).unwrap_or_default() }
    pub fn container_log(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("state/log")).unwrap_or_default().lines().map(str::to_owned).collect()
    }
    pub fn scopes(&self) -> String { fs::read_to_string(self.dir.join("state/scopes")).unwrap_or_default() }

    pub fn write_manifest(&self, name: &str, text: &str) { fs::write(self.dir.join("languages").join(name), text).expect("manifest"); }
    pub fn remove_manifest(&self, name: &str) { fs::remove_file(self.dir.join("languages").join(name)).expect("remove manifest"); }
    /// Images listed here stop existing for the fake engine (like `wasabi prune`).
    pub fn set_uninstalled(&self, images: &[&str]) { fs::write(self.dir.join("state/uninstalled"), images.join("\n")).expect("state"); }

    /// Sends SIGHUP, like `wasabi reload`.
    pub fn hup(&self) {
        let ok = Command::new("kill").args(["-HUP", &self.child.id().to_string()]).status().expect("kill").success();
        assert!(ok, "could not signal the server");
    }

    /// Polls until `condition` holds, or panics after `seconds`.
    pub fn wait_for(&self, seconds: u64, what: &str, condition: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        while !condition(self) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}\nserver log:\n{}", self.server_log());
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Every container that was started must have been removed.
    pub fn assert_no_leftovers(&self) {
        let log = self.container_log();
        for line in &log {
            if let Some(name) = line.strip_prefix("start ") {
                assert!(log.iter().any(|l| l == &format!("rm {name}")), "container {name} was never removed\n{log:#?}");
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
