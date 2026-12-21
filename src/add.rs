//! `wasabi add <manifest>`: pull or build the image, test it, then activate.
//! Run as an admin user; privileged steps go through sudo.
use crate::config::{Config, Language};
use std::{error::Error, fs, path::Path, process::Command};

type Res<T> = Result<T, Box<dyn Error>>;

fn sudo(args: &[&str]) -> Res<Vec<u8>> {
    let out = Command::new("sudo")
        .args(args)
        .stderr(std::process::Stdio::inherit())
        .output()?;
    if !out.status.success() {
        return Err(format!("`sudo {}` failed", args.join(" ")).into());
    }
    Ok(out.stdout)
}

/// Runs a command inside wasabi's own systemd session, showing its output.
fn as_wasabi(args: &[&str]) -> Res<()> {
    let status = Command::new("sudo")
        .args([
            "systemd-run",
            "--quiet",
            "--wait",
            "--pipe",
            "--user",
            "--machine=wasabi@.host",
            "--property=Delegate=yes",
            "--",
        ])
        .args(args)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`{}` failed as wasabi", args.join(" ")).into())
    }
}

pub fn run(manifest: &Path) -> Res<()> {
    let lang: Language = toml::from_str(&fs::read_to_string(manifest)?)?;
    let file = manifest
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("bad manifest path")?;
    let source = manifest.to_str().ok_or("bad manifest path")?;
    let safe = |s: &str| {
        !s.starts_with(['.', '-'])
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-+".contains(c))
    };
    if !safe(&lang.name) || !safe(file) || !file.ends_with(".toml") || lang.image.starts_with('-') {
        return Err("invalid name, file name or image".into());
    }
    let tool = lang
        .compile
        .first()
        .or_else(|| lang.run.first())
        .ok_or("run must not be empty")?;
    let cfg: Config = toml::from_str(&String::from_utf8(sudo(&[
        "cat",
        "/etc/wasabi/config.toml",
    ])?)?)?;

    if lang.image.starts_with("localhost/") {
        // Convention: images/<name>/Containerfile next to the languages directory.
        let recipe = fs::canonicalize(manifest)?
            .parent()
            .and_then(Path::parent)
            .ok_or("bad manifest path")?
            .join("images")
            .join(&lang.name)
            .join("Containerfile");
        let dir = format!("/etc/wasabi/images/{}", lang.name);
        let target = format!("{dir}/Containerfile");
        sudo(&[
            "install",
            "-d",
            "-m",
            "0750",
            "-g",
            "wasabi",
            "/etc/wasabi/images",
            &dir,
        ])?;
        sudo(&[
            "install",
            "-m",
            "0640",
            "-g",
            "wasabi",
            recipe.to_str().ok_or("bad recipe path")?,
            &target,
        ])?;
        as_wasabi(&["podman", "build", "-t", &lang.image, &dir])?;
    } else {
        as_wasabi(&["podman", "pull", &lang.image])?;
    }

    let runtime = format!("--runtime={}", cfg.runtime.oci_runtime);
    let flags: Vec<String> = cfg
        .runtime
        .runtime_flags
        .iter()
        .map(|f| format!("--runtime-flag={f}"))
        .collect();
    let mut test = vec![
        "podman",
        "--cgroup-manager=cgroupfs",
        "run",
        "--rm",
        "--network=none",
        &runtime,
    ];
    test.extend(flags.iter().map(String::as_str));
    test.extend([
        "--user=65534:65534",
        "--entrypoint=sh",
        &lang.image,
        "-c",
        "command -v cat && command -v sleep && command -v \"$1\"",
        "sh",
        tool,
    ]);
    as_wasabi(&test)?;

    let target = format!("{}/{file}", cfg.runtime.languages_dir.display());
    let backup = format!("{target}.bak");
    let existed = Command::new("sudo")
        .args(["test", "-e", &target])
        .status()?
        .success();
    if existed {
        sudo(&["cp", "-p", &target, &backup])?;
    }
    sudo(&["install", "-m", "0640", "-g", "wasabi", source, &target])?;

    let url = format!("http://{}/admin/languages/reload", cfg.server.admin_bind);
    let reload = Command::new("curl")
        .args(["-sS", "--fail-with-body", "-X", "POST", &url])
        .status()?;
    if !reload.success() {
        // Put things back so a bad manifest cannot block later reloads or restarts.
        if existed {
            sudo(&["mv", &backup, &target])?;
        } else {
            sudo(&["rm", &target])?;
        }
        return Err("reload failed; the manifest change was undone".into());
    }
    if existed {
        sudo(&["rm", &backup])?;
    }
    Ok(())
}
