use serde::Deserialize;
use std::{collections::HashSet, fs, net::SocketAddr, path::{Path, PathBuf}};

#[derive(Deserialize)]
pub struct Config { pub server: Server, pub pool: Pool, pub runtime: Runtime, pub limits: Limits, #[serde(default)] pub logging: Logging }
#[derive(Deserialize)]
pub struct Server { pub bind: SocketAddr, pub max_body_bytes: usize }
#[derive(Deserialize)]
pub struct Pool { pub max_concurrent: usize, pub queue_capacity: usize, pub acquire_timeout_ms: u64 }
#[derive(Deserialize)]
pub struct Runtime { pub engine: String, pub oci_runtime: String, pub runtime_flags: Vec<String>, pub languages_dir: PathBuf, pub scratch_tmpfs_mib: u64 }
#[derive(Deserialize)]
pub struct Logging {
    /// A level (`error`, `warn`, `info`, `debug`) or a full filter such as `wasabi=debug`. `RUST_LOG` overrides it.
    #[serde(default = "info")]
    pub level: String,
    /// `json` (one object per line) or `pretty` (for reading in a terminal).
    #[serde(default = "json")]
    pub format: String,
}
impl Default for Logging {
    fn default() -> Self { Self { level: info(), format: json() } }
}
fn info() -> String { "info".into() }
fn json() -> String { "json".into() }
fn slack() -> u64 { 60_000 }

#[derive(Deserialize)]
pub struct Limits { pub default_compile_timeout_ms: u64, pub default_run_timeout_ms: u64, pub max_output_bytes: u64, pub memory_mib: u64, pub cpus: String, pub pids_limit: u64,
    /// Extra time, on top of the compile and run timeouts, before a whole request is abandoned.
    #[serde(default = "slack")]
    pub deadline_slack_ms: u64 }

#[derive(Deserialize, Clone, PartialEq, Debug)]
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
    /// Whether the engine has the image; never read from the manifest.
    #[serde(skip)]
    pub installed: bool,
}

impl Language {
    /// The extension of the source file name (`py` for `main.py`), lowercase, if it has one.
    pub fn extension(&self) -> Option<String> {
        std::path::Path::new(&self.filename).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase)
    }
}

pub async fn mark_installed(engine: &str, languages: &mut [Language]) {
    for lang in languages {
        let found = tokio::process::Command::new(engine).args(["image", "exists", &lang.image]).status().await;
        lang.installed = found.is_ok_and(|s| s.success());
        if lang.enabled && !lang.installed {
            tracing::warn!(language = %lang.name, image = %lang.image, "image missing: language not installed");
        }
    }
}
fn yes() -> bool { true }

/// Loads every manifest; any invalid file rejects the whole set.
pub fn load_languages(dir: &Path) -> Result<Vec<Language>, String> {
    let mut seen = HashSet::new();
    let mut all = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().is_none_or(|x| x != "toml") { continue; }
        let at = |e: String| format!("{}: {e}", path.display());
        let text = fs::read_to_string(&path).map_err(|e| at(e.to_string()))?;
        let lang: Language = toml::from_str(&text).map_err(|e| at(e.to_string()))?;
        if lang.run.is_empty() { return Err(at("run must not be empty".into())); }
        if lang.cpus.as_deref().is_some_and(|c| c.parse::<f64>().is_err()) {
            return Err(at("cpus must be a number".into()));
        }
        if lang.image.starts_with('-') { return Err(at("invalid image".into())); }
        let plain = !lang.filename.is_empty() && !lang.filename.starts_with(['.', '-'])
            && lang.filename.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
        if !plain { return Err(at("invalid filename".into())); }
        for name in std::iter::once(&lang.name).chain(&lang.aliases) {
            if !seen.insert((name.to_ascii_lowercase(), lang.version.clone())) {
                return Err(at(format!("duplicate name or alias {name} {}", lang.version)));
            }
        }
        all.push(lang);
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    const OK: &str = "name = \"py\"\nversion = \"1\"\nimage = \"img\"\nfilename = \"main.py\"\nrun = [\"python3\", \"/work/main.py\"]\n";

    /// Writes the given files to a fresh directory and loads them like the service does.
    fn load(files: &[(&str, &str)]) -> Result<Vec<Language>, String> {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("wasabi-unit-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        for (name, text) in files {
            fs::write(dir.join(name), text).expect("write manifest");
        }
        let result = load_languages(&dir);
        let _ = fs::remove_dir_all(&dir);
        result
    }

    fn one(text: &str) -> Result<Language, String> {
        load(&[("a.toml", text)]).map(|mut v| v.remove(0))
    }

    #[test]
    fn minimal_manifest_gets_defaults() {
        let l = one(OK).expect("valid");
        assert!(l.enabled && l.aliases.is_empty() && l.compile.is_empty());
        assert!(!l.installed);
        assert!(l.memory_mib.is_none() && l.cpus.is_none() && l.run_timeout_ms.is_none() && l.compile_timeout_ms.is_none());
    }

    #[test]
    fn every_field_parses() {
        let text = format!("{OK}aliases = [\"p\", \"python\"]\nenabled = false\ncompile = [\"cc\"]\nmemory_mib = 512\ncpus = \"2.5\"\ncompile_timeout_ms = 9000\nrun_timeout_ms = 1500\n");
        let l = one(&text).expect("valid");
        assert_eq!(l.aliases, ["p", "python"]);
        assert!(!l.enabled);
        assert_eq!((l.memory_mib, l.compile_timeout_ms, l.run_timeout_ms), (Some(512), Some(9000), Some(1500)));
        assert_eq!(l.cpus.as_deref(), Some("2.5"));
    }

    #[test]
    fn empty_directory_is_fine() {
        assert!(load(&[]).expect("valid").is_empty());
    }

    #[test]
    fn non_toml_files_are_ignored() {
        let v = load(&[("notes.txt", "garbage {"), ("a.toml", OK), ("a.toml.bak", "garbage")]).expect("valid");
        assert_eq!(v.len(), 1);
    }

    #[test]
    fn missing_directory_is_an_error() {
        assert!(load_languages(Path::new("/definitely/not/here")).is_err());
    }

    #[test]
    fn rejects_empty_run() {
        let text = OK.replace("run = [\"python3\", \"/work/main.py\"]", "run = []");
        assert!(one(&text).expect_err("rejected").contains("run must not be empty"));
    }

    #[test]
    fn rejects_unknown_and_missing_fields() {
        assert!(one(&format!("{OK}bogus = 1\n")).is_err());
        assert!(one(&OK.replace("image = \"img\"\n", "")).is_err());
        assert!(one("not toml at all {").is_err());
    }

    #[test]
    fn cpus_must_be_a_number() {
        assert!(one(&format!("{OK}cpus = \"lots\"\n")).is_err());
        assert!(one(&format!("{OK}cpus = \"0.5\"\n")).is_ok());
    }

    #[test]
    fn image_cannot_look_like_an_option() {
        assert!(one(&OK.replace("img", "--privileged")).is_err());
    }

    #[test]
    fn filename_must_be_a_plain_name() {
        for bad in ["", ".", ".hidden", "-x", "a/b", "../x", "a b", "é.py", "a;b"] {
            let text = OK.replace("filename = \"main.py\"", &format!("filename = {bad:?}"));
            assert!(one(&text).is_err(), "{bad:?} should be rejected");
        }
        for good in ["main.py", "Main.java", "a-b_c.1"] {
            let text = OK.replace("filename = \"main.py\"", &format!("filename = {good:?}"));
            assert!(one(&text).is_ok(), "{good:?} should be accepted");
        }
    }

    #[test]
    fn duplicate_name_and_version_is_rejected() {
        let err = load(&[("a.toml", OK), ("b.toml", OK)]).expect_err("rejected");
        assert!(err.contains("duplicate"), "{err}");
    }

    #[test]
    fn names_collide_regardless_of_case() {
        let upper = OK.replace("name = \"py\"", "name = \"PY\"");
        assert!(load(&[("a.toml", OK), ("b.toml", &upper)]).is_err());
        let alias = OK.replace("name = \"py\"", "name = \"other\"") + "aliases = [\"Py\"]\n";
        assert!(load(&[("a.toml", OK), ("b.toml", &alias)]).is_err());
    }

    #[test]
    fn the_extension_comes_from_the_file_name() {
        for (filename, expected) in [("main.py", Some("py")), ("Main.JAVA", Some("java")), ("main.test.rs", Some("rs")), ("Makefile", None)] {
            let l = one(&OK.replace("main.py", filename)).expect("valid");
            assert_eq!(l.extension().as_deref(), expected, "{filename}");
        }
    }

    #[test]
    fn same_name_with_different_versions_is_fine() {
        let v2 = OK.replace("version = \"1\"", "version = \"2\"");
        assert_eq!(load(&[("a.toml", OK), ("b.toml", &v2)]).expect("valid").len(), 2);
    }

    #[test]
    fn alias_may_not_collide_with_another_language() {
        let other = OK.replace("name = \"py\"", "name = \"snake\"") + "aliases = [\"py\"]\n";
        assert!(load(&[("a.toml", OK), ("b.toml", &other)]).is_err());
    }

    #[test]
    fn one_bad_file_rejects_the_whole_set_and_names_it() {
        let err = load(&[("good.toml", OK), ("bad.toml", "name = 1")]).expect_err("rejected");
        assert!(err.contains("bad.toml"), "{err}");
    }

    #[test]
    fn shipped_config_parses() {
        let cfg: Config = toml::from_str(include_str!("../config.toml")).expect("config.toml is valid");
        assert!(cfg.server.bind.ip().is_loopback(), "the example config must not listen publicly");
        assert!(cfg.pool.max_concurrent > 0 && cfg.limits.memory_mib > 0);
    }

    #[test]
    fn logging_and_deadline_have_defaults_and_can_be_set() {
        let base = include_str!("../config.toml").replace("[logging]", "[ignored]");
        let cfg: Config = toml::from_str(&base).expect("valid");
        assert_eq!((cfg.logging.level.as_str(), cfg.logging.format.as_str()), ("info", "json"));
        assert_eq!(cfg.limits.deadline_slack_ms, 60_000);
        let custom = include_str!("../config.toml").replace("level = \"info\"\nformat = \"json\"", "level = \"debug\"\nformat = \"pretty\"");
        let cfg: Config = toml::from_str(&custom).expect("valid");
        assert_eq!((cfg.logging.level.as_str(), cfg.logging.format.as_str()), ("debug", "pretty"));
    }

    #[test]
    fn shipped_manifests_are_valid() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("languages");
        assert!(!load_languages(&dir).expect("shipped manifests are valid").is_empty());
    }

    #[tokio::test]
    async fn installed_follows_the_engine_answer() {
        let mut langs = load(&[("a.toml", OK)]).expect("valid");
        mark_installed("true", &mut langs).await;
        assert!(langs[0].installed);
        mark_installed("false", &mut langs).await;
        assert!(!langs[0].installed);
        mark_installed("/no/such/engine", &mut langs).await;
        assert!(!langs[0].installed);
    }
}
