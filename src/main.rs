mod admin;
mod api;
mod backend;
mod cli;
mod config;
mod doctor;
mod setup;

use clap::Parser;
use cli::{Cli, Command};
use std::{error::Error, sync::Arc};
use tokio::signal::unix::{SignalKind, signal};

async fn serve(path: &str) -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt().json().init();
    let cfg: config::Config = toml::from_str(&std::fs::read_to_string(path)?)?;
    let mut languages = config::load_languages(&cfg.runtime.languages_dir)?;
    config::mark_installed(&cfg.runtime.engine, &mut languages).await;
    let listener = tokio::net::TcpListener::bind(cfg.server.bind).await?;
    let app = Arc::new(api::App::new(cfg, languages));
    // SIGHUP re-reads the manifests; `wasabi reload` sends it.
    let mut hangup = signal(SignalKind::hangup())?;
    let reloader = app.clone();
    tokio::spawn(async move {
        while hangup.recv().await.is_some() {
            reloader.reload().await;
        }
    });
    tracing::info!("listening");
    axum::serve(listener, api::public(app)).await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let cli = Cli::parse();
    let path = cli.config.to_string_lossy().into_owned();
    match cli.command {
        Command::Serve => serve(&path).await,
        Command::Doctor => {
            if !doctor::run(&path).await {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Setup(steps) => setup::run(&path, steps.into()),
        Command::Uninstall(steps) => setup::uninstall(steps.into()),
        Command::Add { manifests } => admin::add(&manifests),
        Command::Reload => admin::reload(),
        Command::List => admin::list(),
        Command::Report => admin::report(),
        Command::Prune { yes } => admin::prune(yes),
        Command::Inventory => admin::inventory(&path).await,
    }
}
