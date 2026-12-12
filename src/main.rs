//! VeloServe - High-performance web server
//!
//! Entry point for the VeloServe server binary.

use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};
use tracing::{info, warn};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

use veloserve::cli::{self, CacheCommand, ConfigCommand};
use veloserve::config::Config;
use veloserve::pid_file::{self, PidFile};
use veloserve::server::{ReloadTrigger, Server};

/// VeloServe - High-performance web server with integrated PHP support
#[derive(Parser)]
#[command(name = "veloserve")]
#[command(author = "VeloServe Team")]
#[command(version = veloserve::VERSION)]
#[command(about = "High-performance web server with integrated PHP support", long_about = None)]
struct Cli {
    /// Configuration file path
    #[arg(short, long, default_value = "/etc/veloserve/veloserve.toml")]
    config: PathBuf,

    /// Enable verbose logging
    #[arg(short, long)]
    verbose: bool,

    /// File holding the PID of the running server
    #[arg(long, global = true, value_name = "PATH", default_value = pid_file::DEFAULT_PATH)]
    pid_file: PathBuf,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the server
    Start {
        /// Run in foreground (don't daemonize)
        #[arg(short, long)]
        foreground: bool,
    },
    /// Stop the server
    Stop,
    /// Restart the server
    Restart,
    /// Show server status
    Status,
    /// Cache management commands
    Cache {
        #[command(subcommand)]
        command: CacheCommand,
    },
    /// Configuration commands
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // Initialize logging
    let log_level = if cli.verbose { "debug" } else { "info" };
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| format!("veloserve={},tower_http=debug", log_level).into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    // Handle commands
    match cli.command {
        Some(Commands::Start { foreground }) => {
            start_server(&cli.config, &cli.pid_file, foreground).await?;
        }
        Some(Commands::Stop) => {
            cli::stop_server(&cli.pid_file)?;
        }
        Some(Commands::Restart) => {
            cli::stop_server(&cli.pid_file)?;
            cli::wait_until_stopped(&cli.pid_file)?;
            start_server(&cli.config, &cli.pid_file, false).await?;
        }
        Some(Commands::Status) => {
            cli::show_status(&cli.pid_file)?;
        }
        Some(Commands::Cache { command }) => {
            cli::handle_cache_command(command).await?;
        }
        Some(Commands::Config { command }) => {
            cli::handle_config_command(&cli.config, &cli.pid_file, command)?;
        }
        None => {
            // Default: start server in foreground
            start_server(&cli.config, &cli.pid_file, true).await?;
        }
    }

    Ok(())
}

async fn start_server(config_path: &Path, pid_file: &Path, foreground: bool) -> anyhow::Result<()> {
    info!("VeloServe v{} starting...", veloserve::VERSION);

    // Before anything else: SIGHUP ends a process that does not handle it.
    let reload = ReloadTrigger::install(config_path.to_path_buf())?;

    // Load configuration
    let config = if config_path.exists() {
        info!("Loading configuration from {:?}", config_path);
        Config::load(config_path)?
    } else {
        info!("Using default configuration");
        Config::default()
    };

    info!(
        "Server configured to listen on {} (HTTP) and {} (HTTPS)",
        config.server.listen_display(),
        config.server.listen_ssl.as_deref().unwrap_or("disabled")
    );

    if !foreground {
        info!("Daemonizing...");
        // In production, we'd fork here
        // For now, just continue running
    }

    // Serving does not depend on the PID file, so a server that may not write
    // it, such as one started by an unprivileged user, runs without.
    let _pid_file = PidFile::create(pid_file)
        .map_err(|e| {
            warn!(
                "No PID file, so `veloserve stop`, `status` and `config reload` \
                 will not find this server: {}: {}",
                pid_file.display(),
                e
            )
        })
        .ok();

    // Create and run server
    let server = Server::new(config);

    info!("Starting HTTP server...");
    server.run_with_reload(reload).await?;

    Ok(())
}
