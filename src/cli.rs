use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

/// A code runner that sandboxes every request with gVisor.
#[derive(Parser)]
#[command(version, about)]
pub struct Cli {
    /// Config file used by serve, doctor and setup (add, reload and list use /etc/wasabi).
    #[arg(short, long, global = true, env = "WASABI_CONFIG", default_value = "config.toml")]
    pub config: PathBuf,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run the service.
    Serve,
    /// Check this machine, the config and every language image.
    Doctor {
        /// Run the checks as the service user (wasabi) against /etc/wasabi.
        /// Images are per user, so a plain `doctor` only sees your own.
        #[arg(long)]
        as_service: bool,
    },
    /// Install wasabi, asking before each privileged step.
    #[command(alias = "set-up")]
    Setup(Steps),
    /// Remove everything setup installed (podman, runsc and your project stay).
    Uninstall(Steps),
    /// Install languages: pull or build each image, test it, then activate it.
    Add {
        /// One or more language manifests, for example languages/lua.toml languages/zig.toml.
        #[arg(required = true)]
        manifests: Vec<PathBuf>,
    },
    /// Tell the running service to re-read its language manifests.
    Reload,
    /// Show the installed languages and whether their images exist.
    List,
    /// Run code on the service: `exec script.py`, or `exec -l python -e "print(1)"`.
    Exec(RunArgs),
    /// Like exec, but print a full report: request id, timings, stages and log hint.
    Test(RunArgs),
    /// Show how much disk and memory wasabi is using, and any leftovers.
    Report {
        /// What to show; with none given, everything.
        #[arg(value_enum)]
        sections: Vec<Section>,
    },
    /// Delete every unused image and stopped container.
    Prune {
        /// Skip the confirmation prompt.
        #[arg(short, long)]
        yes: bool,
    },
    /// Prints the languages as the service user sees them; used by list and add.
    #[command(hide = true)]
    Inventory,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Section {
    /// Everything (the default).
    All,
    /// Storage summary, images by size and folder sizes.
    Disk,
    /// Podman's storage summary (images, containers, reclaimable space).
    Storage,
    /// Every image with its size, smallest first.
    Images,
    /// Containers left behind (should be none when idle).
    Containers,
    /// Size of wasabi's folders and free space on the disk.
    Folders,
    /// Memory used by the service and the number of running sandboxes.
    Memory,
    /// Installed languages and whether their images exist.
    Languages,
}

/// What `exec` and `test` run, and where.
#[derive(Args)]
pub struct RunArgs {
    /// Source file to run, or - to read the code from standard input. The language is taken from
    /// the file extension unless -l says otherwise.
    #[arg(value_name = "FILE", conflicts_with = "code", required_unless_present = "code")]
    pub file: Option<PathBuf>,
    /// Code to run, given on the command line instead of a file (needs -l).
    #[arg(short = 'e', long, requires = "language")]
    pub code: Option<String>,
    /// Language name or alias, such as python or py; not case sensitive.
    #[arg(short, long)]
    pub language: Option<String>,
    /// Text for the program's standard input.
    #[arg(long, conflicts_with = "stdin_file")]
    pub stdin: Option<String>,
    /// File whose contents become the program's standard input.
    #[arg(long, value_name = "FILE")]
    pub stdin_file: Option<PathBuf>,
    /// Address of the service.
    #[arg(long, env = "WASABI_URL", default_value = "http://127.0.0.1:2000", value_name = "URL")]
    pub url: String,
}

#[derive(Args)]
pub struct Steps {
    /// Print the plan without changing anything.
    #[arg(long)]
    pub dry_run: bool,
    /// Do not ask before each step.
    #[arg(short, long)]
    pub yes: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("wasabi").chain(args.iter().copied()))
    }

    #[test]
    fn definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn add_needs_at_least_one_manifest() {
        assert!(parse(&["add"]).is_err());
        let Command::Add { manifests } = parse(&["add", "a.toml", "b.toml", "c.toml"]).expect("valid").command else { panic!("not add") };
        assert_eq!(manifests.len(), 3);
    }

    #[test]
    fn setup_accepts_its_old_spelling_and_flags() {
        for name in ["setup", "set-up"] {
            let Command::Setup(s) = parse(&[name, "--dry-run", "-y"]).expect("valid").command else { panic!("not setup") };
            assert!(s.dry_run && s.yes);
        }
        let Command::Uninstall(s) = parse(&["uninstall"]).expect("valid").command else { panic!("not uninstall") };
        assert!(!s.dry_run && !s.yes);
    }

    #[test]
    fn report_takes_any_number_of_sections() {
        let Command::Report { sections } = parse(&["report"]).expect("valid").command else { panic!("not report") };
        assert!(sections.is_empty());
        let Command::Report { sections } = parse(&["report", "images", "memory"]).expect("valid").command else { panic!("not report") };
        assert!(sections == [Section::Images, Section::Memory]);
        assert!(parse(&["report", "nonsense"]).is_err());
    }

    #[test]
    fn doctor_can_run_as_the_service_user() {
        let Command::Doctor { as_service } = parse(&["doctor"]).expect("valid").command else { panic!("not doctor") };
        assert!(!as_service);
        let Command::Doctor { as_service } = parse(&["doctor", "--as-service"]).expect("valid").command else { panic!("not doctor") };
        assert!(as_service);
    }

    #[test]
    fn prune_has_a_yes_flag() {
        let Command::Prune { yes } = parse(&["prune", "--yes"]).expect("valid").command else { panic!("not prune") };
        assert!(yes);
    }

    #[test]
    fn config_option_works_after_the_command() {
        assert_eq!(parse(&["serve", "-c", "x.toml"]).expect("valid").config.to_str(), Some("x.toml"));
        assert_eq!(parse(&["serve"]).expect("valid").config.to_str(), Some("config.toml"));
    }

    #[test]
    fn unknown_commands_and_missing_commands_are_errors() {
        assert!(parse(&["frobnicate"]).is_err());
        assert!(parse(&[]).is_err());
    }
}
