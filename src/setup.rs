//! Installer. A dry run only prints the plan; a real run asks before each step.
use std::{
    fs,
    io::{self, Write},
    path::Path,
    process::Command,
};

const USER: &str = "wasabi";
const UNIT: &str = "[Unit]
Description=Wasabi code runner

[Service]
ExecStart=/usr/local/bin/wasabi serve --config /etc/wasabi/config.toml
Restart=on-failure

[Install]
WantedBy=default.target
";

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn has_entry(file: &str) -> bool {
    fs::read_to_string(file).is_ok_and(|t| t.lines().any(|l| l.split(':').next() == Some(USER)))
}

/// First ID above every range already assigned in `file`.
fn next_free(file: &str) -> u64 {
    fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut parts = l.split(':').skip(1);
            Some(parts.next()?.parse::<u64>().ok()? + parts.next()?.parse::<u64>().ok()?)
        })
        .fold(100_000, u64::max)
}

impl From<crate::cli::Steps> for Options {
    fn from(s: crate::cli::Steps) -> Self {
        Self {
            dry_run: s.dry_run,
            yes: s.yes,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Options {
    pub dry_run: bool,
    pub yes: bool,
}

impl Options {
    fn step(self, done: bool, what: &str, command: &str) -> io::Result<()> {
        self.step_with(done, "already present", what, command)
    }

    /// Like `step`, but declining it skips it instead of stopping the install.
    fn step_skippable(self, done: bool, what: &str, command: &str) -> io::Result<()> {
        self.run_step(done, "already present", true, what, command)
    }

    fn step_with(self, done: bool, note: &str, what: &str, command: &str) -> io::Result<()> {
        self.run_step(done, note, false, what, command)
    }

    fn run_step(
        self,
        done: bool,
        note: &str,
        skippable: bool,
        what: &str,
        command: &str,
    ) -> io::Result<()> {
        let out = &mut io::stdout();
        if done {
            return writeln!(out, "\n[skip] {what} ({note})");
        }
        writeln!(out, "\n[todo] {what}\n  {command}")?;
        if self.dry_run {
            return Ok(());
        }
        if !self.yes {
            write!(out, "Run this? [y/N] ")?;
            out.flush()?;
            let mut answer = String::new();
            io::stdin().read_line(&mut answer)?;
            if !matches!(answer.trim(), "y" | "Y" | "yes") {
                if skippable {
                    return writeln!(out, "[skip] declined: {what}");
                }
                return Err(io::Error::other(format!("stopped: declined to {what}")));
            }
        }
        // pipefail: a failed `sed` must not leave an empty file looking like success.
        let status = Command::new("bash")
            .args(["-o", "pipefail", "-c", command])
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("failed to {what} ({status})")))
        }
    }

    /// wasabi's directories are private, so a real run has to look with sudo.
    fn present(self, path: &str) -> io::Result<bool> {
        if self.dry_run {
            return Ok(Path::new(path).try_exists().unwrap_or(false));
        }
        match Command::new("sudo")
            .args(["test", "-e", path])
            .status()?
            .code()
        {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(io::Error::other(format!("could not check {path}"))),
        }
    }
}

pub fn run(config_path: &str, opts: Options) -> Result<(), Box<dyn std::error::Error>> {
    let binary = std::env::current_exe()?;
    if opts.dry_run {
        writeln!(io::stdout(), "Dry run: nothing will be changed.")?;
    }

    opts.step(has_entry("/etc/passwd"), "create the wasabi system user",
        "sudo useradd --system --user-group --create-home --home-dir /var/lib/wasabi --shell /usr/sbin/nologin wasabi")?;
    for (file, flag) in [
        ("/etc/subuid", "--add-subuids"),
        ("/etc/subgid", "--add-subgids"),
    ] {
        let start = next_free(file);
        opts.step(
            has_entry(file),
            &format!("give wasabi a range in {file}"),
            &format!("sudo usermod {flag} {start}-{} wasabi", start + 65_535),
        )?;
    }
    opts.step(
        opts.present("/var/lib/systemd/linger/wasabi")?,
        "keep wasabi's user services running without a login",
        "sudo loginctl enable-linger wasabi",
    )?;
    opts.step(
        false,
        "wait for wasabi's systemd session",
        "sudo timeout 30 sh -c 'until test -S /run/user/$(id -u wasabi)/bus; do sleep 1; done'",
    )?;
    opts.step(
        false,
        "install the binary (replaces an older one)",
        &format!(
            "sudo install -m 0755 {} /usr/local/bin/wasabi",
            quote(&binary.to_string_lossy())
        ),
    )?;
    opts.step(
        opts.present("/etc/wasabi/languages")?,
        "create the config directories",
        "sudo install -d -m 0750 -g wasabi /etc/wasabi /etc/wasabi/languages",
    )?;
    opts.step(opts.present("/etc/wasabi/config.toml")?, "write the config",
        &format!("sed 's|^languages_dir = .*|languages_dir = \"/etc/wasabi/languages\"|' {} | sudo install -m 0640 -g wasabi /dev/stdin /etc/wasabi/config.toml", quote(config_path)))?;
    let unit = "/var/lib/wasabi/.config/systemd/user/wasabi.service";
    opts.step(opts.present(unit)?, "install the user service",
        &format!("sudo install -d -o wasabi -g wasabi /var/lib/wasabi/.config /var/lib/wasabi/.config/systemd /var/lib/wasabi/.config/systemd/user\n  printf '%s' {} | sudo install -m 0644 -o wasabi -g wasabi /dev/stdin {unit}", quote(UNIT)))?;

    let as_wasabi = "sudo systemd-run --quiet --wait --pipe --user --machine=wasabi@.host";
    opts.step_skippable(
        false,
        "check the setup as wasabi",
        &format!("{as_wasabi} /usr/local/bin/wasabi doctor --config /etc/wasabi/config.toml"),
    )?;
    opts.step_skippable(false, "start the service",
        "sudo systemctl --user --machine=wasabi@.host daemon-reload &&\n  sudo systemctl --user --machine=wasabi@.host enable wasabi.service &&\n  sudo systemctl --user --machine=wasabi@.host restart wasabi.service")?;
    writeln!(
        io::stdout(),
        "\nNo languages are installed yet. Add them with: wasabi add languages/<name>.toml ..."
    )?;
    Ok(())
}

/// Removes everything `run` installed. Keeps podman, runsc and the project folder.
pub fn uninstall(opts: Options) -> Result<(), Box<dyn std::error::Error>> {
    if opts.dry_run {
        writeln!(io::stdout(), "Dry run: nothing will be changed.")?;
    }
    let user = has_entry("/etc/passwd");
    let gone = "already gone";
    let session = "sudo systemd-run --quiet --wait --pipe --user --machine=wasabi@.host";
    opts.step_with(
        !user,
        gone,
        "stop and disable the service",
        "sudo systemctl --user --machine=wasabi@.host disable --now wasabi.service || true",
    )?;
    opts.step_with(
        !user,
        gone,
        "delete wasabi's containers and images",
        &format!("{session} podman system reset --force"),
    )?;
    let linger = opts.present("/var/lib/systemd/linger/wasabi")?;
    opts.step_with(
        !linger,
        gone,
        "turn off lingering",
        "sudo loginctl disable-linger wasabi",
    )?;
    opts.step_with(
        !user,
        gone,
        "end wasabi's session",
        "sudo loginctl terminate-user wasabi; sleep 3",
    )?;
    opts.step_with(
        !user,
        gone,
        "delete the wasabi user and its home (/var/lib/wasabi)",
        "sudo userdel -r wasabi",
    )?;
    for file in ["/etc/subuid", "/etc/subgid"] {
        opts.step_with(
            !has_entry(file),
            gone,
            &format!("remove wasabi's range from {file}"),
            &format!("sudo sed -i '/^wasabi:/d' {file}"),
        )?;
    }
    let config = opts.present("/etc/wasabi")?;
    opts.step_with(
        !config,
        gone,
        "delete /etc/wasabi (config, manifests and image recipes)",
        "sudo rm -rf /etc/wasabi",
    )?;
    for bin in ["/usr/local/bin/wasabi", "/usr/local/bin/wasabi-lite"] {
        let found = opts.present(bin)?;
        opts.step_with(
            !found,
            gone,
            &format!("delete {bin}"),
            &format!("sudo rm -f {bin}"),
        )?;
    }
    if !opts.dry_run {
        let mut left = Vec::new();
        for (what, found) in [
            ("user", has_entry("/etc/passwd")),
            ("subuid range", has_entry("/etc/subuid")),
            ("subgid range", has_entry("/etc/subgid")),
            ("/etc/wasabi", opts.present("/etc/wasabi")?),
            (
                "/usr/local/bin/wasabi",
                opts.present("/usr/local/bin/wasabi")?,
            ),
        ] {
            if found {
                left.push(what);
            }
        }
        if !left.is_empty() {
            return Err(format!("still present: {}", left.join(", ")).into());
        }
        writeln!(
            io::stdout(),
            "\nUninstalled. podman, runsc and your project folder were left alone."
        )?;
    }
    Ok(())
}
