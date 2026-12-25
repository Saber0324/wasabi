//! Read-only environment checks. The smoke test starts short-lived containers.
use crate::config::{Config, load_languages};
use std::{fs, io::Write, path::Path, time::Duration};
use tokio::process::Command;

/// Runs a command and returns trimmed stdout, or why it failed.
async fn sh(program: &str, args: &[&str]) -> Result<String, String> {
    let child = Command::new(program).args(args).kill_on_drop(true).output();
    let out = tokio::time::timeout(Duration::from_secs(30), child).await
        .map_err(|_| format!("{program} timed out"))?
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

/// The single explanation printed after a list of missing images.
fn missing_hint(user: &str, missing: usize) -> String {
    let images = if missing == 1 { "1 image".to_owned() } else { format!("{missing} images") };
    if user == "wasabi" {
        format!("{images} not installed. Install languages with `wasabi add <manifest>...`.")
    } else {
        format!("{images} not found for user {user}. Images are stored per user, and the service's are under the \
wasabi user: run `wasabi doctor --as-service` to check those.")
    }
}

#[derive(Default)]
struct Report { failed: bool }
impl Report {
    fn check(&mut self, ok: bool, what: &str, fix: &str) {
        let line = if ok { format!("[ ok ] {what}") } else { format!("[FAIL] {what}\n       fix: {fix}") };
        self.failed |= !ok;
        // Nothing useful can be done if stdout is closed.
        let _ = writeln!(std::io::stdout(), "{line}");
    }
}

/// Returns `true` when every check passes.
pub async fn run(config_path: &str) -> bool {
    let mut r = Report::default();
    let parsed = fs::read_to_string(config_path).map_err(|e| e.to_string())
        .and_then(|t| toml::from_str::<Config>(&t).map_err(|e| e.to_string()));
    let cfg = match parsed {
        Ok(cfg) => cfg,
        Err(e) => { r.check(false, &format!("config {config_path}"), &e); return false; }
    };
    r.check(true, "config parses", "");
    let engine = cfg.runtime.engine.as_str();

    let uid = sh("id", &["-u"]).await.unwrap_or_default();
    let user = sh("id", &["-un"]).await.unwrap_or_default();
    r.check(!uid.is_empty() && uid != "0", "running as a non-root user", "run as the service user, without sudo");
    r.check(Path::new("/sys/fs/cgroup/cgroup.controllers").exists(), "cgroup v2", "boot with the unified cgroup hierarchy");

    let rootless = sh(engine, &["info", "--format", "{{.Host.Security.Rootless}}"]).await;
    r.check(rootless.as_deref() == Ok("true"), "rootless Podman", "install Podman and set engine = \"podman\"");
    for file in ["/etc/subuid", "/etc/subgid"] {
        let found = fs::read_to_string(file).is_ok_and(|t| t.lines()
            .any(|l| l.split(':').next().is_some_and(|n| n == user || n == uid)));
        r.check(found, &format!("{file} has an entry for {user}"), "add a range with usermod --add-subuids / --add-subgids");
    }

    let runsc = cfg.runtime.oci_runtime.as_str();
    let version = sh(runsc, &["--version"]).await;
    r.check(Path::new(runsc).is_absolute() && version.is_ok(), "runsc is an absolute, working path",
        "install gVisor and set oci_runtime to the output of `command -v runsc`");
    r.check(cfg.runtime.runtime_flags.iter().any(|f| f == "ignore-cgroups"), "ignore-cgroups is set",
        "set runtime_flags = [\"ignore-cgroups\"]");

    let session = sh("systemd-run", &["--user", "--scope", "--quiet", "--collect", "--", "true"]).await;
    r.check(session.is_ok(), "can create systemd user scopes", "log in through systemd, or check XDG_RUNTIME_DIR");
    let linger = sh("loginctl", &["show-user", &user, "--property=Linger", "--value"]).await;
    // Only the unattended service account needs lingering.
    if user == "wasabi" || linger.as_deref() == Ok("yes") {
        r.check(linger.as_deref() == Ok("yes"), "lingering enabled", "sudo loginctl enable-linger wasabi");
    } else {
        let _ = writeln!(std::io::stdout(), "[warn] lingering is off (only the wasabi service account needs it)");
    }
    let path = format!("/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/cgroup.controllers");
    let controllers = fs::read_to_string(path).unwrap_or_default();
    for wanted in ["cpu", "memory", "pids"] {
        r.check(controllers.split_whitespace().any(|c| c == wanted), &format!("{wanted} controller delegated"),
            "add Delegate=cpu memory pids in a user@.service drop-in, then log in again");
    }

    let languages = match load_languages(&cfg.runtime.languages_dir) {
        Ok(list) => list,
        Err(e) => { r.check(false, "language manifests", &e); return false; }
    };
    r.check(true, "language manifests are valid", "");
    let runtime = format!("--runtime={runsc}");
    let flags: Vec<String> = cfg.runtime.runtime_flags.iter().map(|f| format!("--runtime-flag={f}")).collect();
    let mut missing = 0;
    for lang in languages.iter().filter(|l| l.enabled) {
        let label = format!("{} {}", lang.name, lang.version);
        if sh(engine, &["image", "exists", &lang.image]).await.is_err() {
            let _ = writeln!(std::io::stdout(), "[warn] {label}: image not found");
            missing += 1;
            continue;
        }
        let mut args = vec!["--user", "--scope", "--quiet", "--collect", "--", engine,
            "--cgroup-manager=cgroupfs", "run", "--rm", "--network=none", &runtime];
        args.extend(flags.iter().map(String::as_str));
        args.extend(["--entrypoint=sh", &lang.image, "-c", "command -v cat sleep >/dev/null"]);
        let smoke = sh("systemd-run", &args).await;
        let why = smoke.as_ref().err().map_or("", String::as_str);
        r.check(smoke.is_ok(), &format!("{label}: starts under gVisor"), why);
    }
    if missing > 0 {
        let _ = writeln!(std::io::stdout(), "\n[note] {}", missing_hint(&user, missing));
    }
    !r.failed
}

#[cfg(test)]
mod tests {
    use super::missing_hint;

    #[test]
    fn the_hint_names_the_count_and_the_right_remedy() {
        let mine = missing_hint("saber", 8);
        assert!(mine.starts_with("8 images not found for user saber"), "{mine}");
        assert!(mine.contains("wasabi doctor --as-service"));
        assert!(missing_hint("saber", 1).starts_with("1 image not found"));
        let service = missing_hint("wasabi", 2);
        assert!(service.starts_with("2 images not installed") && service.contains("wasabi add"), "{service}");
    }
}
