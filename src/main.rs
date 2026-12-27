mod admin;
mod api;
mod backend;
mod cli;
mod client;
mod config;
mod doctor;
mod setup;

use clap::Parser;
use cli::{Cli, Command};
use std::{error::Error, sync::Arc};
use tokio::signal::unix::{SignalKind, signal};
use tracing_subscriber::EnvFilter;

fn init_logging(cfg: &config::Logging) -> Result<(), Box<dyn Error>> {
    if !["json", "pretty"].contains(&cfg.format.as_str()) {
        return Err(format!("logging.format must be \"json\" or \"pretty\", not {:?}", cfg.format).into());
    }
    // RUST_LOG wins over the config file, handy for one-off debugging.
    let filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(&cfg.level))
        .map_err(|e| format!("logging.level is not a valid filter: {e}"))?;
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    if cfg.format == "json" { builder.json().flatten_event(true).init() } else { builder.init() }
    Ok(())
}

async fn serve(path: &str) -> Result<(), Box<dyn Error>> {
    let cfg: config::Config = toml::from_str(&std::fs::read_to_string(path)?)?;
    init_logging(&cfg.logging)?;
    let mut languages = config::load_languages(&cfg.runtime.languages_dir)?;
    config::mark_installed(&cfg.runtime.engine, &mut languages).await;
    let listener = tokio::net::TcpListener::bind(cfg.server.bind).await?;
    let installed = languages.iter().filter(|l| l.enabled && l.installed).count();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"), bind = %cfg.server.bind, languages = languages.len(), installed,
        max_concurrent = cfg.pool.max_concurrent, queue_capacity = cfg.pool.queue_capacity, "listening");
    let app = Arc::new(api::App::new(cfg, languages));
    // SIGHUP re-reads the manifests; `wasabi reload` sends it.
    let mut hangup = signal(SignalKind::hangup())?;
    let reloader = app.clone();
    tokio::spawn(async move { while hangup.recv().await.is_some() { reloader.reload().await; } });
    axum::serve(listener, api::public(app)).await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let cli = Cli::parse();
    let path = cli.config.to_string_lossy().into_owned();
    match cli.command {
        Command::Serve => serve(&path).await,
        Command::Doctor { as_service: true } => {
            // The doctor's own output has already said what is wrong.
            if admin::doctor_as_service().is_err() { std::process::exit(1); }
            Ok(())
        }
        Command::Doctor { as_service: false } => {
            if !doctor::run(&path).await { std::process::exit(1); }
            Ok(())
        }
        Command::Setup(steps) => setup::run(&path, steps.into()),
        Command::Uninstall(steps) => setup::uninstall(steps.into()),
        Command::Add { manifests } => admin::add(&manifests),
        Command::Reload => admin::reload(),
        Command::List => admin::list(),
        Command::Exec(args) => std::process::exit(client::exec(&args)),
        Command::Test(args) => std::process::exit(client::test(&args)),
        Command::Report { sections } => admin::report(&sections),
        Command::Prune { yes } => admin::prune(yes),
        Command::Inventory => admin::inventory(&path).await,
    }
}
