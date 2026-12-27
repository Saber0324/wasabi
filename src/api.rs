use crate::{backend::{Execution, Failed, Gvisor, Job, SandboxBackend, Stage, Timings, since}, config::{Config, Language, load_languages, mark_installed}};
use arc_swap::ArcSwap;
use axum::{Json, Router, extract::{DefaultBodyLimit, State, rejection::JsonRejection}, http::StatusCode,
    response::{IntoResponse, Response}, routing::{get, post}};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::{Duration, Instant}};
use tokio::sync::Semaphore;

pub struct App { cfg: Config, languages: ArcSwap<Vec<Language>>, admitted: Semaphore, active: Semaphore }
impl App {
    pub fn new(cfg: Config, languages: Vec<Language>) -> Self {
        let admitted = Semaphore::new(cfg.pool.max_concurrent + cfg.pool.queue_capacity);
        let active = Semaphore::new(cfg.pool.max_concurrent);
        Self { cfg, languages: ArcSwap::from_pointee(languages), admitted, active }
    }

    /// Sandboxes running right now.
    fn running(&self) -> usize { self.cfg.pool.max_concurrent - self.active.available_permits() }

    /// Requests running or waiting for a slot.
    fn in_flight(&self) -> usize {
        self.cfg.pool.max_concurrent + self.cfg.pool.queue_capacity - self.admitted.available_permits()
    }
}

impl App {
    /// Re-reads the language manifests; a bad set leaves the current one in place.
    pub async fn reload(&self) {
        let mut new = match load_languages(&self.cfg.runtime.languages_dir) {
            Ok(new) => new,
            Err(error) => {
                tracing::warn!(%error, "reload rejected; keeping the current languages");
                return;
            }
        };
        mark_installed(&self.cfg.runtime.engine, &mut new).await;
        let old = self.languages.load_full();
        let key = |l: &Language| format!("{}@{}", l.name, l.version);
        let find = |set: &[Language], l: &Language| set.iter().find(|o| key(o) == key(l)).cloned();
        let added: Vec<_> = new.iter().filter(|l| find(&old, l).is_none()).map(key).collect();
        let updated: Vec<_> = new.iter().filter(|l| find(&old, l).is_some_and(|o| o != **l)).map(key).collect();
        let removed: Vec<_> = old.iter().filter(|l| find(&new, l).is_none()).map(key).collect();
        let missing: Vec<_> = new.iter().filter(|l| l.enabled && !l.installed).map(key).collect();
        self.languages.store(Arc::new(new));
        tracing::info!(?added, ?updated, ?removed, ?missing, "languages reloaded");
    }
}

/// What a client sends to run a snippet. Unknown fields are rejected, so a request written for some
/// other API fails with a clear message instead of being half understood.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    language: String,
    code: String,
    stdin: Option<String>,
}

/// The JSON error every failure returns. `error_code` is stable and meant for programs; `message` for people.
fn respond(status: StatusCode, code: &'static str, message: &str, id: &str) -> Response {
    (status, [("x-request-id", id.to_owned())], Json(json!({ "message": message, "request_id": id, "error_code": code }))).into_response()
}

/// Refuses a request before any sandbox is started, and logs why.
fn reject(app: &App, status: StatusCode, code: &'static str, message: &str, id: &str, language: Option<&str>) -> Response {
    // The language name comes from the client: bound its length in the log.
    let language = language.map(|l| l.chars().take(64).collect::<String>());
    let status_code = status.as_u16();
    if status == StatusCode::SERVICE_UNAVAILABLE {
        let (running, in_flight) = (app.running(), app.in_flight());
        tracing::warn!(request_id = %id, status = status_code, error_code = code, language, running, in_flight, "request rejected");
    } else {
        tracing::info!(request_id = %id, status = status_code, error_code = code, language, "request rejected");
    }
    respond(status, code, message, id)
}

/// Picks the language a request asks for, by name or alias and ignoring case. When several versions
/// are configured, the highest installed one is used.
fn select_language<'a>(languages: &'a [Language], name: &str) -> Option<&'a Language> {
    languages.iter()
        .filter(|l| l.enabled && (l.name.eq_ignore_ascii_case(name) || l.aliases.iter().any(|a| a.eq_ignore_ascii_case(name))))
        .max_by_key(|l| (l.installed, l.version.split('.').map(|p| p.parse().unwrap_or(0)).collect::<Vec<u64>>()))
}

fn stage_json(stage: &Stage) -> Value {
    json!({ "exit_code": stage.code, "signal": stage.signal, "stdout": stage.stdout, "stderr": stage.stderr })
}

/// The answer to a run. The stage that decided the outcome is at the top level, so a client that
/// only reads `stdout`, `stderr` and `exit_code` always shows the right thing. `compile` holds the
/// compiler's own output when a compile step ran and succeeded (warnings, for instance).
fn response_body(id: &str, lang: &Language, done: &Execution, queue_ms: u64, total_ms: u64) -> Value {
    let (stage, last) = match done.compile.as_ref().filter(|c| c.code != Some(0)) {
        Some(failed) => ("compile", failed),
        None => ("run", &done.run),
    };
    let compile = done.compile.as_ref().filter(|c| c.code == Some(0)).map(stage_json);
    let t = done.timings;
    json!({
        "request_id": id, "language": lang.name, "version": lang.version,
        "stage": stage, "outcome": done.outcome(),
        "exit_code": last.code, "signal": last.signal, "stdout": last.stdout, "stderr": last.stderr,
        "compile": compile,
        "timings_ms": { "total": total_ms, "queue": queue_ms, "start": t.start_ms, "copy": t.copy_ms,
            "compile": t.compile_ms, "run": t.run_ms, "cleanup": t.cleanup_ms },
    })
}

async fn run(State(app): State<Arc<App>>, body: Result<Json<Request>, JsonRejection>) -> Response {
    let total = Instant::now();
    let id = uuid::Uuid::new_v4().to_string();
    let req = match body {
        Ok(Json(req)) => req,
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            let message = format!("request body is larger than {} bytes", app.cfg.server.max_body_bytes);
            return reject(&app, StatusCode::PAYLOAD_TOO_LARGE, "body_too_large", &message, &id, None);
        }
        // The parser's text goes to the client, not the log: it can quote what was submitted.
        Err(e) => return reject(&app, StatusCode::BAD_REQUEST, "bad_request", &e.body_text(), &id, None),
    };
    let asked = Some(req.language.as_str());
    let languages = app.languages.load_full();
    let Some(lang) = select_language(&languages, &req.language) else {
        return reject(&app, StatusCode::BAD_REQUEST, "unknown_runtime", "unknown runtime", &id, asked);
    };
    if !lang.installed {
        let message = "language detected but not installed: ask the administrator to install it";
        return reject(&app, StatusCode::BAD_REQUEST, "not_installed", message, &id, asked);
    }

    let queued = Instant::now();
    let Ok(_slot) = app.admitted.try_acquire() else {
        return reject(&app, StatusCode::SERVICE_UNAVAILABLE, "queue_full", "queue full", &id, asked);
    };
    let wait = Duration::from_millis(app.cfg.pool.acquire_timeout_ms);
    let Ok(Ok(_permit)) = tokio::time::timeout(wait, app.active.acquire()).await else {
        return reject(&app, StatusCode::SERVICE_UNAVAILABLE, "server_busy", "server busy", &id, asked);
    };
    let queue_ms = since(queued);

    let job = Job { id: &id, code: &req.code, stdin: req.stdin.as_deref().unwrap_or_default(), args: &[] };
    let limits = &app.cfg.limits;
    let budget = lang.compile_timeout_ms.unwrap_or(limits.default_compile_timeout_ms)
        + lang.run_timeout_ms.unwrap_or(limits.default_run_timeout_ms) + limits.deadline_slack_ms;
    let result = match tokio::time::timeout(Duration::from_millis(budget), Gvisor.execute(&app.cfg, lang, job)).await {
        Ok(result) => result,
        Err(_) => Err(Failed { stage: "deadline", message: "request exceeded its overall deadline".into(), timings: Timings::default() }),
    };
    match result {
        Ok(done) => {
            let t = done.timings;
            let total_ms = since(total);
            tracing::info!(
                request_id = %id, language = %lang.name, version = %lang.version, status = 200u16, outcome = done.outcome(),
                total_ms, queue_ms, start_ms = t.start_ms, copy_ms = t.copy_ms, compile_ms = t.compile_ms,
                run_ms = t.run_ms, cleanup_ms = t.cleanup_ms,
                compile_code = done.compile.as_ref().and_then(|c| c.code), run_code = done.run.code, signal = done.run.signal,
                stdout_bytes = done.run.stdout.len(), stderr_bytes = done.run.stderr.len(),
                source_bytes = req.code.len(), stdin_bytes = req.stdin.as_deref().map_or(0, str::len),
                running = app.running(), in_flight = app.in_flight(),
                "request finished");
            ([("x-request-id", id.clone())], Json(response_body(&id, lang, &done, queue_ms, total_ms))).into_response()
        }
        Err(failed) => {
            let t = failed.timings;
            let (status, code, message) = if failed.stage == "deadline" {
                (StatusCode::GATEWAY_TIMEOUT, "deadline_exceeded", "request exceeded its overall time limit")
            } else {
                (StatusCode::BAD_GATEWAY, "sandbox_failed", "sandbox failure")
            };
            // The internal reason is logged, never returned to the client.
            tracing::error!(
                request_id = %id, language = %lang.name, version = %lang.version, status = status.as_u16(), error_code = code,
                stage = failed.stage, reason = %failed.message,
                total_ms = since(total), queue_ms, start_ms = t.start_ms, copy_ms = t.copy_ms, compile_ms = t.compile_ms,
                run_ms = t.run_ms, cleanup_ms = t.cleanup_ms, running = app.running(), in_flight = app.in_flight(),
                "request failed");
            respond(status, code, message, &id)
        }
    }
}

/// The languages that can run right now, with the file extension each one expects (what
/// `wasabi exec FILE` uses to choose a language).
async fn languages(State(app): State<Arc<App>>) -> Response {
    let all = app.languages.load();
    let mut ready: Vec<&Language> = all.iter().filter(|l| l.enabled && l.installed).collect();
    ready.sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));
    let list: Vec<Value> = ready.iter()
        .map(|l| json!({ "name": l.name, "version": l.version, "aliases": l.aliases, "extension": l.extension() })).collect();
    Json(list).into_response()
}

pub fn public(app: Arc<App>) -> Router {
    let limit = app.cfg.server.max_body_bytes;
    Router::new().route("/healthz", get(|| async { "ok" }))
        .route("/v1/languages", get(languages)).route("/v1/run", post(run))
        .layer(DefaultBodyLimit::max(limit)).with_state(app)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lang(name: &str, version: &str, extra: &str, installed: bool) -> Language {
        let text = format!("name = {name:?}\nversion = {version:?}\nimage = \"i\"\nfilename = \"main.x\"\nrun = [\"r\"]\n{extra}");
        let mut l: Language = toml::from_str(&text).expect("manifest");
        l.installed = installed;
        l
    }

    fn pick<'a>(set: &'a [Language], name: &str) -> Option<&'a str> {
        select_language(set, name).map(|l| l.version.as_str())
    }

    #[test]
    fn highest_version_wins_numerically_not_alphabetically() {
        let set = [lang("py", "3.9", "", true), lang("py", "3.12", "", true), lang("py", "3.10", "", true)];
        assert_eq!(pick(&set, "py"), Some("3.12"));
        let set = [lang("rust", "1.99.0", "", true), lang("rust", "1.100.1", "", true)];
        assert_eq!(pick(&set, "rust"), Some("1.100.1"));
    }

    #[test]
    fn names_and_aliases_ignore_case() {
        let set = [lang("python", "3.12", "aliases = [\"py\", \"Python3\"]\n", true)];
        for name in ["python", "Python", "PYTHON", "py", "PY", "python3"] {
            assert_eq!(pick(&set, name), Some("3.12"), "{name}");
        }
        assert_eq!(pick(&set, "ruby"), None);
        assert_eq!(pick(&set, ""), None);
    }

    #[test]
    fn disabled_languages_are_invisible() {
        assert_eq!(pick(&[lang("py", "1", "enabled = false\n", true)], "py"), None);
    }

    #[test]
    fn installed_beats_higher_but_missing() {
        let set = [lang("py", "1", "", true), lang("py", "2", "", false)];
        assert_eq!(pick(&set, "py"), Some("1"));
    }

    #[test]
    fn a_missing_language_is_still_found_so_the_caller_can_explain() {
        let set = [lang("py", "1", "", false)];
        assert!(!select_language(&set, "py").expect("found").installed);
    }

    #[test]
    fn request_needs_language_and_code_and_stdin_is_optional() {
        let r: Request = serde_json::from_str(r#"{"language":"py","code":"x"}"#).expect("minimal");
        assert_eq!((r.language.as_str(), r.code.as_str(), r.stdin), ("py", "x", None));
        let r: Request = serde_json::from_str(r#"{"language":"py","code":"x","stdin":"in"}"#).expect("with stdin");
        assert_eq!(r.stdin.as_deref(), Some("in"));
        let r: Request = serde_json::from_str(r#"{"language":"py","code":"x","stdin":null}"#).expect("null stdin");
        assert!(r.stdin.is_none());
    }

    #[test]
    fn request_rejects_bad_shapes_and_unknown_fields() {
        for bad in [r#"{"code":"x"}"#, r#"{"language":"py"}"#, r#"{"language":"py","code":5}"#, r#"{"language":1,"code":"x"}"#,
            r#"{"language":"py","code":"x","stdin":["a"]}"#, "not json", "[]"] {
            assert!(serde_json::from_str::<Request>(bad).is_err(), "{bad}");
        }
        for extra in ["files", "version", "args", "filename"] {
            let text = format!(r#"{{"language":"py","code":"x","{extra}":1}}"#);
            let err = serde_json::from_str::<Request>(&text).err().expect("rejected").to_string();
            assert!(err.contains("unknown field") && err.contains(extra), "{err}");
        }
    }

    fn stage(code: Option<i32>, stdout: &str, stderr: &str) -> Stage {
        Stage { stdout: stdout.into(), stderr: stderr.into(), code, signal: None, output: String::new() }
    }

    fn body(compile: Option<Stage>, run: Stage) -> Value {
        let done = Execution { compile, run, timings: Timings { start_ms: 3, copy_ms: Some(2), compile_ms: None, run_ms: Some(7), cleanup_ms: 4 } };
        response_body("id-1", &lang("py", "3.12", "", true), &done, 1, 20)
    }

    #[test]
    fn a_plain_run_puts_its_result_at_the_top_level() {
        let b = body(None, stage(Some(0), "out", "err"));
        assert_eq!((b["language"].as_str(), b["version"].as_str(), b["request_id"].as_str()), (Some("py"), Some("3.12"), Some("id-1")));
        assert_eq!((b["stage"].as_str(), b["outcome"].as_str(), b["exit_code"].as_i64()), (Some("run"), Some("ok"), Some(0)));
        assert_eq!((b["stdout"].as_str(), b["stderr"].as_str()), (Some("out"), Some("err")));
        assert!(b["signal"].is_null() && b["compile"].is_null());
        assert!(b.get("output").is_none() && b.get("run").is_none(), "no nested or combined fields");
    }

    #[test]
    fn timings_are_included() {
        let t = &body(None, stage(Some(0), "", ""))["timings_ms"];
        assert_eq!((t["total"].as_u64(), t["queue"].as_u64(), t["start"].as_u64()), (Some(20), Some(1), Some(3)));
        assert_eq!((t["copy"].as_u64(), t["run"].as_u64(), t["cleanup"].as_u64()), (Some(2), Some(7), Some(4)));
        assert!(t["compile"].is_null(), "a stage that did not run is null");
    }

    #[test]
    fn a_successful_compile_is_kept_for_its_warnings() {
        let b = body(Some(stage(Some(0), "", "warning: unused")), stage(Some(0), "hi", ""));
        assert_eq!((b["stage"].as_str(), b["stdout"].as_str()), (Some("run"), Some("hi")));
        assert_eq!(b["compile"]["stderr"], "warning: unused");
    }

    #[test]
    fn a_failed_compile_is_the_result() {
        let failed = stage(Some(1), "", "syntax error");
        let b = body(Some(failed.clone()), failed);
        assert_eq!((b["stage"].as_str(), b["outcome"].as_str(), b["exit_code"].as_i64()), (Some("compile"), Some("compile_failed"), Some(1)));
        assert_eq!(b["stderr"], "syntax error");
        assert!(b["compile"].is_null(), "not repeated: the top level already is the compiler's result");
    }
}
