use crate::{
    backend::{Gvisor, Job, SandboxBackend},
    config::{Config, Language, load_languages, mark_installed},
};
use arc_swap::ArcSwap;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

pub struct App {
    cfg: Config,
    languages: ArcSwap<Vec<Language>>,
    admitted: Semaphore,
    active: Semaphore,
}
impl App {
    pub fn new(cfg: Config, languages: Vec<Language>) -> Self {
        let admitted = Semaphore::new(cfg.pool.max_concurrent + cfg.pool.queue_capacity);
        let active = Semaphore::new(cfg.pool.max_concurrent);
        Self {
            cfg,
            languages: ArcSwap::from_pointee(languages),
            admitted,
            active,
        }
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
        let added: Vec<_> = new
            .iter()
            .filter(|l| find(&old, l).is_none())
            .map(key)
            .collect();
        let updated: Vec<_> = new
            .iter()
            .filter(|l| find(&old, l).is_some_and(|o| o != **l))
            .map(key)
            .collect();
        let removed: Vec<_> = old
            .iter()
            .filter(|l| find(&new, l).is_none())
            .map(key)
            .collect();
        let missing: Vec<_> = new
            .iter()
            .filter(|l| l.enabled && !l.installed)
            .map(key)
            .collect();
        self.languages.store(Arc::new(new));
        tracing::info!(?added, ?updated, ?removed, ?missing, "languages reloaded");
    }
}

#[derive(Deserialize)]
struct Source {
    content: String,
}
#[derive(Deserialize)]
struct Request {
    language: String,
    version: Option<String>,
    files: Vec<Source>,
    stdin: Option<String>,
    args: Option<Vec<String>>,
}

fn fail(status: StatusCode, message: &str, id: &str) -> Response {
    (
        status,
        [("x-request-id", id.to_owned())],
        Json(json!({ "message": message, "request_id": id })),
    )
        .into_response()
}

async fn execute(
    State(app): State<Arc<App>>,
    body: Result<Json<Request>, JsonRejection>,
) -> Response {
    let id = uuid::Uuid::new_v4().to_string();
    let req = match body {
        Ok(Json(req)) => req,
        Err(e) => {
            tracing::warn!(request_id = %id, error = %e.body_text(), "rejected request");
            return fail(StatusCode::BAD_REQUEST, &e.body_text(), &id);
        }
    };
    let [file] = req.files.as_slice() else {
        return fail(
            StatusCode::BAD_REQUEST,
            "exactly one file is supported",
            &id,
        );
    };
    let args = req.args.as_deref().unwrap_or_default();
    let wanted = req.version.as_deref().filter(|v| *v != "*");
    let languages = app.languages.load_full();
    // Versions are exact, or the latest when omitted.
    let lang = languages
        .iter()
        .filter(|l| l.enabled && (l.name == req.language || l.aliases.contains(&req.language)))
        .filter(|l| wanted.is_none_or(|v| v == l.version))
        .max_by_key(|l| {
            (
                l.installed,
                l.version
                    .split('.')
                    .map(|p| p.parse().unwrap_or(0))
                    .collect::<Vec<u64>>(),
            )
        });
    let Some(lang) = lang else {
        return fail(StatusCode::BAD_REQUEST, "unknown runtime", &id);
    };
    if !lang.installed {
        return fail(
            StatusCode::BAD_REQUEST,
            "language detected but not installed: ask the administrator to install it",
            &id,
        );
    }

    let Ok(_slot) = app.admitted.try_acquire() else {
        return fail(StatusCode::SERVICE_UNAVAILABLE, "queue full", &id);
    };
    let wait = Duration::from_millis(app.cfg.pool.acquire_timeout_ms);
    let Ok(Ok(_permit)) = tokio::time::timeout(wait, app.active.acquire()).await else {
        return fail(StatusCode::SERVICE_UNAVAILABLE, "server busy", &id);
    };
    let began = Instant::now();
    let job = Job {
        id: &id,
        code: &file.content,
        stdin: req.stdin.as_deref().unwrap_or_default(),
        args,
    };
    let result = Gvisor.execute(&app.cfg, lang, job).await;
    let duration_ms = began.elapsed().as_millis();
    match result {
        Ok(done) => {
            tracing::info!(request_id = %id, language = %lang.name, version = %lang.version, %duration_ms, "executed");
            (
                [("x-request-id", id)],
                Json(json!({ "language": lang.name, "version": lang.version,
                "compile": done.compile, "run": done.run })),
            )
                .into_response()
        }
        Err(error) => {
            tracing::error!(request_id = %id, language = %lang.name, %duration_ms, %error, "sandbox failed");
            fail(StatusCode::BAD_GATEWAY, "sandbox failure", &id)
        }
    }
}

async fn runtimes(State(app): State<Arc<App>>) -> Response {
    let list: Vec<_> = app
        .languages
        .load()
        .iter()
        .filter(|l| l.enabled && l.installed)
        .map(|l| json!({ "language": l.name, "version": l.version, "aliases": l.aliases }))
        .collect();
    Json(list).into_response()
}

pub fn public(app: Arc<App>) -> Router {
    let limit = app.cfg.server.max_body_bytes;
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/api/v2/runtimes", get(runtimes))
        .route("/api/v2/execute", post(execute))
        .layer(DefaultBodyLimit::max(limit))
        .with_state(app)
}
