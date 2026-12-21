use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

/// Code runner that sandboxes requests with gVisor.
#[derive(Parser)]
#[command(version, about)]
pub struct Cli {
    /// Config file used by serve, doctor and setup (add, reload and list use /etc/wasabi).
    #[arg(
        short,
        long,
        global = true,
        env = "WASABI_CONFIG",
        default_value = "config.toml"
    )]
    pub config: PathBuf,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run the service.
    Serve,
    /// Check this machine, the config and every language image.
    Doctor,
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
    /// Show how much disk and memory wasabi is using, and any leftovers.
    Report,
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

#[derive(Args)]
pub struct Steps {
    /// Print the plan without changing anything.
    #[arg(long)]
    pub dry_run: bool,
    /// Do not ask before each step.
    #[arg(short, long)]
    pub yes: bool,
}
