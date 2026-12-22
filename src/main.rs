// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 juzorei

//! `pulsedock` command-line entry point.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand};
use pulsedock::config::Config;
use pulsedock::db::{Database, Site};
use pulsedock::web::{router, AppState};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "pulsedock",
    version,
    about = "Cookieless web analytics in a single self-hosted binary",
    disable_help_subcommand = true
)]
struct Cli {
    /// Path to a TOML config file. When omitted, ./pulsedock.toml is loaded if present.
    #[arg(long, global = true, value_name = "PATH", env = "PULSEDOCK_CONFIG")]
    config: Option<PathBuf>,

    /// Override the database path from the config (or the default data/pulsedock.db).
    #[arg(long, global = true, value_name = "PATH", env = "PULSEDOCK_DB")]
    db: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the HTTP server (API, tracker and web UI)
    Serve,
    /// Manage sites (add, list)
    Site(SiteArgs),
    /// Apply pending database migrations and exit
    Migrate,
    /// Print the PulseDock version
    Version,
}

#[derive(Debug, Args)]
struct SiteArgs {
    #[command(subcommand)]
    command: SiteCommand,
}

#[derive(Debug, Subcommand)]
enum SiteCommand {
    /// Create a site and print its new site_id to stdout
    Add(SiteAddArgs),
    /// List registered sites
    List,
}

#[derive(Debug, Args)]
struct SiteAddArgs {
    /// Human-readable site name
    #[arg(long, value_name = "NAME")]
    name: String,

    /// Site domain or URL, stored as a normalized host
    #[arg(long, value_name = "DOMAIN")]
    domain: String,
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();

    match &cli.command {
        Command::Version => {
            println!("pulsedock {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Serve => {
            let config = effective_config(&cli)?;
            serve(config).await
        }
        Command::Migrate => {
            let config = effective_config(&cli)?;
            let database = Database::open(&config.database).with_context(|| {
                format!("failed to open database {}", config.database.display())
            })?;
            database.migrate()?;
            println!(
                "migrations applied (schema v{}) at {}",
                pulsedock::db::SCHEMA_VERSION,
                config.database.display()
            );
            Ok(())
        }
        Command::Site(site) => {
            let config = effective_config(&cli)?;
            let database = Database::open(&config.database).with_context(|| {
                format!("failed to open database {}", config.database.display())
            })?;
            match &site.command {
                SiteCommand::Add(args) => {
                    let created = database.create_site(&args.name, &args.domain)?;
                    println!("{}", created.site_id);
                    Ok(())
                }
                SiteCommand::List => {
                    let sites = database.list_sites()?;
                    print_sites(&sites);
                    Ok(())
                }
            }
        }
    }
}

fn effective_config(cli: &Cli) -> Result<Config> {
    let mut config = Config::load_effective(cli.config.as_deref())?;
    if let Some(database) = &cli.db {
        config.database = database.clone();
    }
    config.validate()?;
    Ok(config)
}

async fn serve(config: Config) -> Result<()> {
    init_tracing();

    let listen = config.listen.trim().to_string();
    let database = Database::open(&config.database)
        .with_context(|| format!("failed to open database {}", config.database.display()))?;

    let state = AppState::new(database, config);
    if state.admin_token.is_none() {
        tracing::warn!("{}", state.config.admin_token_disabled_reason());
    } else {
        tracing::info!("admin API token is enabled (Authorization: Bearer <token> or X-API-Token)");
    }
    if state.config.cors_origins.is_empty() {
        tracing::info!("CORS for /api/*: any origin (set cors_origins to restrict)");
    } else {
        tracing::info!(
            origins = ?state.config.cors_origins,
            "CORS for /api/*: allowlist enabled"
        );
    }

    let app = router(state)?;
    let listener = TcpListener::bind(&listen)
        .await
        .with_context(|| format!("failed to bind {listen}"))?;
    let local_addr = listener
        .local_addr()
        .context("failed to read bound address")?;
    tracing::info!("PulseDock listening on http://{local_addr}");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .context("HTTP server failed")?;

    Ok(())
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("pulsedock=info,tower_http=info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

async fn shutdown_signal() {
    if let Err(err) = tokio::signal::ctrl_c().await {
        tracing::warn!(error = %err, "failed to install Ctrl+C handler");
    }
    tracing::info!("shutdown signal received, stopping server");
}

fn print_sites(sites: &[Site]) {
    println!("site_id\tname\tdomain\tcreated_at");
    for site in sites {
        println!(
            "{}\t{}\t{}\t{}",
            site.site_id, site.name, site.domain, site.created_at
        );
    }
}
