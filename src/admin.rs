//! Administration commands. Run as an admin user; privileged steps go through sudo.
use crate::cli::Section;
use crate::config::{Config, Language, load_languages, mark_installed};
use std::{error::Error, fs, path::{Path, PathBuf}, process::Command};

type Res<T> = Result<T, Box<dyn Error>>;
/// Where the binary lives: the package puts it in /usr/bin, a manual install in /usr/local/bin.
pub fn installed_binary() -> &'static str {
    if Path::new("/usr/bin/wasabi").exists() { "/usr/bin/wasabi" } else { "/usr/local/bin/wasabi" }
}
const CONFIG: &str = "/etc/wasabi/config.toml";

fn sudo(args: &[&str]) -> Res<Vec<u8>> {
    let out = Command::new("sudo").args(args).stderr(std::process::Stdio::inherit()).output()?;
    if !out.status.success() { return Err(format!("`sudo {}` failed", args.join(" ")).into()); }
    Ok(out.stdout)
}

/// Runs a command inside wasabi's own systemd session, showing its output.
fn as_wasabi(args: &[&str]) -> Res<()> {
    let status = Command::new("sudo")
        .args(["systemd-run", "--quiet", "--wait", "--pipe", "--user", "--machine=wasabi@.host", "--property=Delegate=yes", "--"])
        .args(args).status()?;
    if status.success() { Ok(()) } else { Err(format!("`{}` failed as wasabi", args.join(" ")).into()) }
}

fn section(title: &str, body: impl FnOnce() -> Res<()>) {
    println!("\n== {title} ==");
    if let Err(error) = body() { println!("(unavailable: {error})"); }
}

/// Runs a command and prints its output as is.
fn show(program: &str, args: &[&str]) -> Res<()> {
    if Command::new(program).args(args).status()?.success() { Ok(()) } else { Err(format!("{program} failed").into()) }
}

fn mib(bytes: &str) -> String {
    bytes.trim().parse::<u64>().ok().filter(|b| *b < u64::MAX / 2)
        .map_or_else(|| "unknown".into(), |b| format!("{} MiB", b / 1_048_576))
}

fn memory_of(unit: &str) -> Res<String> {
    let out = sudo(&["systemctl", "--user", "--machine=wasabi@.host", "show", unit, "-p", "MemoryCurrent", "--value"])?;
    Ok(mib(&String::from_utf8_lossy(&out)))
}

fn wants(asked: &[Section], section: Section) -> bool {
    let disk = matches!(section, Section::Storage | Section::Images | Section::Folders);
    asked.is_empty() || asked.contains(&Section::All) || asked.contains(&section) || (disk && asked.contains(&Section::Disk))
}

pub fn report(asked: &[Section]) -> Res<()> {
    if wants(asked, Section::Storage) {
        section("Container storage (images, containers, cache)", || as_wasabi(&["podman", "system", "df"]));
    }
    if wants(asked, Section::Images) {
        section("Images by size", || {
            as_wasabi(&["podman", "images", "--sort", "size", "--format", "table {{.Repository}}:{{.Tag}}\t{{.Size}}"])
        });
    }
    if wants(asked, Section::Containers) {
        section("Leftover containers (should be empty when idle)", || {
            as_wasabi(&["podman", "ps", "-a", "--format", "{{.Names}}  {{.Status}}"])
        });
    }
    if wants(asked, Section::Folders) {
        section("Folders", || {
            show("sudo", &["du", "-sh", "/var/lib/wasabi", "/etc/wasabi"])?;
            show("df", &["-h", "/var/lib"])
        });
    }
    if wants(asked, Section::Memory) {
        section("Memory", || {
            println!("service: {}", memory_of("wasabi.service")?);
            let out = sudo(&["systemctl", "--user", "--machine=wasabi@.host", "list-units", "wasabi-*.scope", "--no-legend", "--plain"])?;
            println!("running sandboxes: {}", String::from_utf8_lossy(&out).lines().filter(|l| !l.trim().is_empty()).count());
            Ok(())
        });
    }
    if wants(asked, Section::Languages) {
        section("Languages", list);
    }
    Ok(())
}

pub fn prune(yes: bool) -> Res<()> {
    as_wasabi(&["podman", "system", "df"])?;
    println!("\nThis deletes every image that no running sandbox uses, plus stopped containers.");
    println!("Languages will show NOT INSTALLED until you run `wasabi add` for them again.");
    if !yes {
        print!("Continue? [y/N] ");
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            println!("nothing changed");
            return Ok(());
        }
    }
    as_wasabi(&["podman", "system", "prune", "--all", "--force"])?;
    as_wasabi(&["podman", "system", "df"])?;
    // The service decided which images exist when it last loaded; tell it they are gone.
    if let Err(error) = reload() {
        println!("images deleted, but the service was not told to reload ({error})");
    }
    Ok(())
}

/// Runs `doctor` as the service user against the installed config, where the service's images live.
pub fn doctor_as_service() -> Res<()> {
    as_wasabi(&[installed_binary(), "doctor", "--config", CONFIG])
}

pub fn list() -> Res<()> { as_wasabi(&[installed_binary(), "inventory", "-c", CONFIG]) }

pub fn reload() -> Res<()> {
    sudo(&["systemctl", "--user", "--machine=wasabi@.host", "kill", "--kill-whom=main", "--signal=HUP", "wasabi.service"])?;
    println!("reload requested; the result is in the service log (journalctl, unit wasabi.service)");
    Ok(())
}

/// Loads the manifests like the service does, and prints them.
pub async fn inventory(config: &str) -> Res<()> {
    let cfg: Config = toml::from_str(&fs::read_to_string(config)?)?;
    let mut languages: Vec<Language> = load_languages(&cfg.runtime.languages_dir)?;
    mark_installed(&cfg.runtime.engine, &mut languages).await;
    languages.sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));
    for l in &languages {
        let state = if !l.enabled { "disabled" } else if l.installed { "installed" } else { "NOT INSTALLED" };
        println!("{:<12} {:<10} {:<14} {}", l.name, l.version, state, l.image);
    }
    Ok(())
}

pub fn add(manifests: &[PathBuf]) -> Res<()> {
    let cfg: Config = toml::from_str(&String::from_utf8(sudo(&["cat", CONFIG])?)?)?;
    let mut installed = Vec::new();
    let mut failed = Vec::new();
    for (n, manifest) in manifests.iter().enumerate() {
        println!("\n[{}/{}] {}", n + 1, manifests.len(), manifest.display());
        match install(manifest, &cfg) {
            Ok(()) => installed.push(manifest),
            Err(error) => {
                println!("failed: {error}");
                failed.push((manifest, error));
            }
        }
    }
    if !installed.is_empty() {
        if let Err(error) = reload() {
            println!("installed, but the service was not told to reload ({error}); it will load them when it starts");
        }
    }
    println!("\ninstalled: {}, failed: {}", installed.len(), failed.len());
    for (manifest, error) in &failed {
        println!("  {}: {error}", manifest.display());
    }
    if failed.is_empty() { Ok(()) } else { Err("some languages were not installed".into()) }
}

fn install(manifest: &Path, cfg: &Config) -> Res<()> {
    let lang: Language = toml::from_str(&fs::read_to_string(manifest)?)?;
    let file = manifest.file_name().and_then(|n| n.to_str()).ok_or("bad manifest path")?;
    let source = manifest.to_str().ok_or("bad manifest path")?;
    let safe = |s: &str| !s.starts_with(['.', '-']) && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-+".contains(c));
    if !safe(&lang.name) || !safe(file) || !file.ends_with(".toml") || lang.image.starts_with('-') {
        return Err("invalid name, file name or image".into());
    }
    let tool = lang.compile.first().or_else(|| lang.run.first()).ok_or("run must not be empty")?;

    if lang.image.starts_with("localhost/") {
        // Convention: images/<name>/Containerfile next to the languages directory.
        let recipe = fs::canonicalize(manifest)?.parent().and_then(Path::parent).ok_or("bad manifest path")?
            .join("images").join(&lang.name).join("Containerfile");
        let dir = format!("/etc/wasabi/images/{}", lang.name);
        let target = format!("{dir}/Containerfile");
        sudo(&["install", "-d", "-m", "0750", "-g", "wasabi", "/etc/wasabi/images", &dir])?;
        sudo(&["install", "-m", "0640", "-g", "wasabi", recipe.to_str().ok_or("bad recipe path")?, &target])?;
        as_wasabi(&["podman", "build", "-t", &lang.image, &dir])?;
    } else {
        as_wasabi(&["podman", "pull", &lang.image])?;
    }

    let runtime = format!("--runtime={}", cfg.runtime.oci_runtime);
    let flags: Vec<String> = cfg.runtime.runtime_flags.iter().map(|f| format!("--runtime-flag={f}")).collect();
    let mut test = vec!["podman", "--cgroup-manager=cgroupfs", "run", "--rm", "--network=none", &runtime];
    test.extend(flags.iter().map(String::as_str));
    test.extend(["--user=65534:65534", "--entrypoint=sh", &lang.image, "-c",
        "command -v cat && command -v sleep && command -v \"$1\"", "sh", tool]);
    as_wasabi(&test)?;

    let target = format!("{}/{file}", cfg.runtime.languages_dir.display());
    let backup = format!("{target}.bak");
    let existed = Command::new("sudo").args(["test", "-e", &target]).status()?.success();
    if existed { sudo(&["cp", "-p", &target, &backup])?; }
    sudo(&["install", "-m", "0640", "-g", "wasabi", source, &target])?;

    // Validate the whole set as the service user, so a bad manifest cannot block later reloads.
    if let Err(error) = list() {
        if existed { sudo(&["mv", &backup, &target])?; } else { sudo(&["rm", &target])?; }
        return Err(format!("{error}; the manifest change was undone").into());
    }
    if existed { sudo(&["rm", &backup])?; }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_shown_in_mib_or_unknown() {
        assert_eq!(mib("1048576"), "1 MiB");
        assert_eq!(mib(" 5242880\n"), "5 MiB");
        assert_eq!(mib("18446744073709551615"), "unknown");
        assert_eq!(mib("[not set]"), "unknown");
    }

    #[test]
    fn report_shows_everything_by_default() {
        for s in [Section::Storage, Section::Images, Section::Containers, Section::Folders, Section::Memory, Section::Languages] {
            assert!(wants(&[], s));
            assert!(wants(&[Section::All], s));
        }
    }

    #[test]
    fn report_shows_only_what_was_asked() {
        assert!(wants(&[Section::Memory], Section::Memory));
        assert!(!wants(&[Section::Memory], Section::Images));
        assert!(wants(&[Section::Images, Section::Memory], Section::Images));
    }

    #[test]
    fn disk_means_storage_images_and_folders() {
        let disk = [Section::Disk];
        assert!(wants(&disk, Section::Storage) && wants(&disk, Section::Images) && wants(&disk, Section::Folders));
        assert!(!wants(&disk, Section::Memory) && !wants(&disk, Section::Containers) && !wants(&disk, Section::Languages));
    }
}
