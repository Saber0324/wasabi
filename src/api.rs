use crate::{backend::{Failed, Gvisor, Job, SandboxBackend, Timings, since}, config::{Config, Language, load_languages, mark_installed}};
use arc_swap::ArcSwap;
use axum::{Json, Router, extract::{DefaultBodyLimit, State, rejection::JsonRejection}, http::StatusCode,
    response::{IntoResponse, Response}, routing::{get, post}};
use serde::Deserialize;
use serde_json::json;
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

#[derive(Deserialize)]
struct Source { content: String }
#[derive(Deserialize)]
struct Request { language: String, version: Option<String>, files: Vec<Source>, stdin: Option<String>, args: Option<Vec<String>> }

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

/// Picks the language a request asks for: an exact version, or the highest installed one.
fn select_language<'a>(languages: &'a [Language], name: &str, version: Option<&str>) -> Option<&'a Language> {
    let wanted = version.filter(|v| *v != "*");
    languages.iter()
        .filter(|l| l.enabled && (l.name == name || l.aliases.iter().any(|a| a == name)))
        .filter(|l| wanted.is_none_or(|v| v == l.version))
        .max_by_key(|l| (l.installed, l.version.split('.').map(|p| p.parse().unwrap_or(0)).collect::<Vec<u64>>()))
}

async fn execute(State(app): State<Arc<App>>, body: Result<Json<Request>, JsonRejection>) -> Response {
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
    let [file] = req.files.as_slice() else {
        return reject(&app, StatusCode::BAD_REQUEST, "one_file_required", "exactly one file is supported", &id, asked);
    };
    let args = req.args.as_deref().unwrap_or_default();
    let languages = app.languages.load_full();
    let Some(lang) = select_language(&languages, &req.language, req.version.as_deref()) else {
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

    let job = Job { id: &id, code: &file.content, stdin: req.stdin.as_deref().unwrap_or_default(), args };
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
            tracing::info!(
                request_id = %id, language = %lang.name, version = %lang.version, status = 200u16, outcome = done.outcome(),
                total_ms = since(total), queue_ms, start_ms = t.start_ms, copy_ms = t.copy_ms, compile_ms = t.compile_ms,
                run_ms = t.run_ms, cleanup_ms = t.cleanup_ms,
                compile_code = done.compile.as_ref().and_then(|c| c.code), run_code = done.run.code, signal = done.run.signal,
                stdout_bytes = done.run.stdout.len(), stderr_bytes = done.run.stderr.len(),
                source_bytes = file.content.len(), stdin_bytes = req.stdin.as_deref().map_or(0, str::len),
                running = app.running(), in_flight = app.in_flight(),
                "request finished");
            ([("x-request-id", id)], Json(json!({ "language": lang.name, "version": lang.version,
                "compile": done.compile, "run": done.run }))).into_response()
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

async fn runtimes(State(app): State<Arc<App>>) -> Response {
    let list: Vec<_> = app.languages.load().iter().filter(|l| l.enabled && l.installed)
        .map(|l| json!({ "language": l.name, "version": l.version, "aliases": l.aliases })).collect();
    Json(list).into_response()
}

pub fn public(app: Arc<App>) -> Router {
    let limit = app.cfg.server.max_body_bytes;
    Router::new().route("/healthz", get(|| async { "ok" }))
        .route("/api/v2/runtimes", get(runtimes)).route("/api/v2/execute", post(execute))
        .layer(DefaultBodyLimit::max(limit)).with_state(app)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lang(name: &str, version: &str, extra: &str, installed: bool) -> Language {
        let text = format!("name = {name:?}\nversion = {version:?}\nimage = \"i\"\nfilename = \"f\"\nrun = [\"r\"]\n{extra}");
        let mut l: Language = toml::from_str(&text).expect("manifest");
        l.installed = installed;
        l
    }

    fn pick<'a>(set: &'a [Language], name: &str, version: Option<&str>) -> Option<&'a str> {
        select_language(set, name, version).map(|l| l.version.as_str())
    }

    #[test]
    fn highest_version_wins_numerically_not_alphabetically() {
        let set = [lang("py", "3.9", "", true), lang("py", "3.12", "", true), lang("py", "3.10", "", true)];
        assert_eq!(pick(&set, "py", None), Some("3.12"));
        assert_eq!(pick(&set, "py", Some("*")), Some("3.12"));
        let set = [lang("rust", "1.99.0", "", true), lang("rust", "1.100.1", "", true)];
        assert_eq!(pick(&set, "rust", None), Some("1.100.1"));
    }

    #[test]
    fn exact_version_is_exact() {
        let set = [lang("py", "3.9", "", true), lang("py", "3.12", "", true)];
        assert_eq!(pick(&set, "py", Some("3.9")), Some("3.9"));
        assert_eq!(pick(&set, "py", Some("3")), None);
        assert_eq!(pick(&set, "py", Some("3.9.1")), None);
    }

    #[test]
    fn aliases_work_and_unknown_names_do_not() {
        let set = [lang("python", "3.12", "aliases = [\"py\", \"python3\"]\n", true)];
        assert_eq!(pick(&set, "py", None), Some("3.12"));
        assert_eq!(pick(&set, "python3", None), Some("3.12"));
        assert_eq!(pick(&set, "ruby", None), None);
    }

    #[test]
    fn disabled_languages_are_invisible() {
        let set = [lang("py", "1", "enabled = false\n", true)];
        assert_eq!(pick(&set, "py", None), None);
    }

    #[test]
    fn installed_beats_higher_but_missing() {
        let set = [lang("py", "1", "", true), lang("py", "2", "", false)];
        assert_eq!(pick(&set, "py", None), Some("1"));
    }

    #[test]
    fn a_missing_language_is_still_found_so_the_caller_can_explain() {
        let set = [lang("py", "1", "", false)];
        assert_eq!(pick(&set, "py", None), Some("1"));
        assert!(!select_language(&set, "py", None).expect("found").installed);
    }

    #[test]
    fn request_accepts_minimal_full_and_null_forms() {
        let r: Request = serde_json::from_str(r#"{"language":"py","files":[{"content":"x"}]}"#).expect("minimal");
        assert!(r.stdin.is_none() && r.args.is_none() && r.version.is_none());
        let r: Request = serde_json::from_str(r#"{"language":"py","version":"*","files":[{"content":"x"}],"stdin":"in","args":["a"]}"#).expect("full");
        assert_eq!((r.stdin.as_deref(), r.args.as_deref().map(<[String]>::len)), (Some("in"), Some(1)));
        let r: Request = serde_json::from_str(r#"{"language":"py","files":[{"content":"x"}],"stdin":null,"args":null}"#).expect("nulls");
        assert!(r.stdin.is_none() && r.args.is_none());
    }

    #[test]
    fn request_ignores_extra_file_fields() {
        let r: Request = serde_json::from_str(r#"{"language":"py","files":[{"name":"main.py","content":"x","encoding":"utf8"}]}"#).expect("valid");
        assert_eq!(r.files[0].content, "x");
    }

    #[test]
    fn request_rejects_bad_shapes() {
        for bad in [r#"{"files":[{"content":"x"}]}"#, r#"{"language":"py"}"#, r#"{"language":"py","files":"x"}"#,
            r#"{"language":"py","files":[{}]}"#, r#"{"language":1,"files":[]}"#, "not json"] {
            assert!(serde_json::from_str::<Request>(bad).is_err(), "{bad}");
        }
    }
}
