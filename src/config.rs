use serde::Deserialize;
use std::{
    collections::HashSet,
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
pub struct Config {
    pub server: Server,
    pub pool: Pool,
    pub runtime: Runtime,
    pub limits: Limits,
}
#[derive(Deserialize)]
pub struct Server {
    pub bind: SocketAddr,
    pub max_body_bytes: usize,
}
#[derive(Deserialize)]
pub struct Pool {
    pub max_concurrent: usize,
    pub queue_capacity: usize,
    pub acquire_timeout_ms: u64,
}
#[derive(Deserialize)]
pub struct Runtime {
    pub engine: String,
    pub oci_runtime: String,
    pub runtime_flags: Vec<String>,
    pub languages_dir: PathBuf,
    pub scratch_tmpfs_mib: u64,
}
#[derive(Deserialize)]
pub struct Limits {
    pub default_compile_timeout_ms: u64,
    pub default_run_timeout_ms: u64,
    pub max_output_bytes: u64,
    pub memory_mib: u64,
    pub cpus: String,
    pub pids_limit: u64,
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Language {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    pub image: String,
    pub filename: String,
    #[serde(default)]
    pub compile: Vec<String>,
    pub run: Vec<String>,
    pub memory_mib: Option<u64>,
    pub cpus: Option<String>,
    pub compile_timeout_ms: Option<u64>,
    pub run_timeout_ms: Option<u64>,
    #[serde(skip)]
    pub installed: bool,
}

pub async fn mark_installed(engine: &str, languages: &mut [Language]) {
    for lang in languages {
        let found = tokio::process::Command::new(engine)
            .args(["image", "exists", &lang.image])
            .status()
            .await;
        lang.installed = found.is_ok_and(|s| s.success());
        if lang.enabled && !lang.installed {
            tracing::warn!(language = %lang.name, image = %lang.image, "image missing: language not installed");
        }
    }
}
fn yes() -> bool {
    true
}

/// Loads every manifest; any invalid file rejects the whole set.
pub fn load_languages(dir: &Path) -> Result<Vec<Language>, String> {
    let mut seen = HashSet::new();
    let mut all = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().is_none_or(|x| x != "toml") {
            continue;
        }
        let at = |e: String| format!("{}: {e}", path.display());
        let text = fs::read_to_string(&path).map_err(|e| at(e.to_string()))?;
        let lang: Language = toml::from_str(&text).map_err(|e| at(e.to_string()))?;
        if lang.run.is_empty() {
            return Err(at("run must not be empty".into()));
        }
        if lang
            .cpus
            .as_deref()
            .is_some_and(|c| c.parse::<f64>().is_err())
        {
            return Err(at("cpus must be a number".into()));
        }
        if lang.image.starts_with('-') {
            return Err(at("invalid image".into()));
        }
        let plain = !lang.filename.is_empty()
            && !lang.filename.starts_with(['.', '-'])
            && lang
                .filename
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
        if !plain {
            return Err(at("invalid filename".into()));
        }
        for name in std::iter::once(&lang.name).chain(&lang.aliases) {
            if !seen.insert((name.clone(), lang.version.clone())) {
                return Err(at(format!(
                    "duplicate name or alias {name} {}",
                    lang.version
                )));
            }
        }
        all.push(lang);
    }
    Ok(all)
}
