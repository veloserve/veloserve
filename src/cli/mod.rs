//! CLI Module
//!
//! Command-line interface tools for VeloServe management.

use crate::local_client;
use crate::pid_file;
use anyhow::{anyhow, Context, Result};
use bytes::Bytes;
use clap::{ArgGroup, Args, Subcommand};
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::time::Duration;

// Unix-specific imports for signal handling
#[cfg(unix)]
use nix::sys::signal::Signal;
#[cfg(unix)]
use nix::unistd::Pid;

/// How to reach the control API of the running server
#[derive(Args)]
pub struct ApiArgs {
    /// Server to contact: an http:// URL or unix:/path/to.sock
    #[arg(long, default_value = "http://127.0.0.1:8080")]
    api: String,

    /// Control API bearer token (defaults to $VELOSERVE_API_TOKEN)
    #[arg(long)]
    api_token: Option<String>,
}

/// Cache management subcommands
#[derive(Subcommand)]
pub enum CacheCommand {
    /// Purge cache entries
    #[command(group(ArgGroup::new("target").required(true).args(["all", "domain", "tag"])))]
    Purge {
        /// Purge all cache entries
        #[arg(long)]
        all: bool,

        /// Purge entries for a specific domain
        #[arg(long)]
        domain: Option<String>,

        /// Purge entries with a specific tag
        #[arg(long)]
        tag: Option<String>,

        #[command(flatten)]
        api: ApiArgs,
    },
    /// Show cache statistics
    Stats {
        #[command(flatten)]
        api: ApiArgs,
    },
    /// Warm up cache
    Warm {
        /// URL list file
        #[arg(long)]
        urls: Option<String>,

        /// Individual URL to warm (can be repeated)
        #[arg(long)]
        url: Vec<String>,

        /// Domain override for relative URLs
        #[arg(long)]
        domain: Option<String>,

        /// Trigger deterministic warm strategy
        #[arg(long)]
        deterministic: bool,

        #[command(flatten)]
        api: ApiArgs,
    },
}

/// Configuration subcommands
#[derive(Subcommand)]
pub enum ConfigCommand {
    /// Validate configuration file
    Validate,
    /// Reload configuration (sends SIGHUP to running server)
    Reload {
        /// Signal this process instead of the one in the PID file
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=i32::MAX as i64))]
        pid: Option<u32>,
    },
    /// Test configuration and show parsed result
    Test,
    /// Show default configuration
    ShowDefault,
    /// Convert Apache httpd.conf to VeloServe TOML
    ConvertApache {
        /// Path to Apache httpd.conf or vhost file
        #[arg(short, long)]
        input: String,
        /// Output file path (default: stdout)
        #[arg(short, long)]
        output: Option<String>,
        /// Strict mode: fail on unsupported directives
        #[arg(long)]
        strict: bool,
        /// Only output [[virtualhost]] blocks (for appending to existing config)
        #[arg(long)]
        vhosts_only: bool,
    },
}

/// Handle cache commands
pub async fn handle_cache_command(cmd: CacheCommand) -> Result<()> {
    match cmd {
        CacheCommand::Purge {
            all: _,
            domain,
            tag,
            api,
        } => {
            let response = api
                .call(Method::POST, &purge_path(domain, tag), None)
                .await
                .context("the cache was not purged")?;
            println!("{}", response["message"].as_str().unwrap_or("Cache purged"));
        }
        CacheCommand::Stats { api } => {
            let stats = api.call(Method::GET, "/api/v1/cache/stats", None).await?;
            print!("{}", format_cache_stats(&stats["cache"]));
        }
        CacheCommand::Warm {
            urls,
            url,
            domain,
            deterministic,
            api,
        } => {
            let mut targets = url;
            if let Some(file) = urls {
                println!("Loading warm targets from file: {}", file);
                targets.extend(read_warm_urls_from_file(&file)?);
            }

            if !deterministic && targets.is_empty() {
                println!("Please provide --url, --urls, or --deterministic");
                return Ok(());
            }

            let strategy = if deterministic {
                Some("deterministic")
            } else {
                None
            };
            let payload = json!({
                "urls": targets,
                "domain": domain,
                "trigger": "manual",
                "strategy": strategy
            });
            let response = api
                .call(Method::POST, "/api/v1/cache/warm", Some(payload))
                .await?;
            println!("Warm request accepted:");
            println!("{}", serde_json::to_string_pretty(&response)?);
        }
    }
    Ok(())
}

/// Handle configuration commands
pub fn handle_config_command(
    config_path: &Path,
    pid_file: &Path,
    cmd: ConfigCommand,
) -> Result<()> {
    match cmd {
        ConfigCommand::Validate => {
            println!("Validating configuration: {:?}", config_path);
            if !config_path.exists() {
                println!("Configuration file not found, using defaults.");
                println!("Configuration is valid.");
                return Ok(());
            }

            match crate::config::Config::load(config_path) {
                Ok(_) => {
                    println!("✓ Configuration is valid.");
                }
                Err(e) => {
                    println!("✗ Configuration error: {}", e);
                    return Err(anyhow!("Invalid configuration"));
                }
            }
        }
        ConfigCommand::Reload { pid } => {
            #[cfg(unix)]
            {
                // The server would refuse a broken file too, but only its log
                // would say so.
                if config_path.exists() {
                    crate::config::Config::load(config_path)
                        .context("not reloading, the configuration is invalid")?;
                }
                let pid = match pid {
                    Some(pid) => pid as i32,
                    None => find_server(pid_file)?,
                };
                send_signal(pid, Signal::SIGHUP)?;
                println!("Reload requested; the server log shows the result.");
            }
            #[cfg(windows)]
            {
                let _ = (pid, pid_file);
                return Err(anyhow!(
                    "reloading is not supported on Windows, restart the server instead"
                ));
            }
        }
        ConfigCommand::Test => {
            println!("Testing configuration: {:?}", config_path);
            let config = if config_path.exists() {
                crate::config::Config::load(config_path)?
            } else {
                println!("(Using default configuration)");
                crate::config::Config::default()
            };

            println!("\n=== Parsed Configuration ===\n");
            println!("[server]");
            println!("  listen: {}", config.server.listen_display());
            println!(
                "  listen_ssl: {}",
                config.server.listen_ssl.as_deref().unwrap_or("disabled")
            );
            println!("  workers: {}", config.server.workers);
            println!("  max_connections: {}", config.server.max_connections);

            println!("\n[api]");
            // Count only — the tokens themselves must not reach a terminal or log.
            let token_count = config.api.accepted_tokens().count();
            if token_count == 0 {
                println!("  control API: disabled (no tokens configured)");
            } else {
                println!("  control API: enabled ({} token(s) accepted)", token_count);
            }

            println!("\n[php]");
            println!("  enabled: {}", config.php.enable);
            println!("  version: {}", config.php.version);
            println!("  workers: {}", config.php.workers);
            println!("  memory_limit: {}", config.php.memory_limit);

            println!("\n[cache]");
            println!("  enabled: {}", config.cache.enable);
            println!("  l1_enabled: {}", config.cache.l1_enabled);
            println!("  l2_enabled: {}", config.cache.l2_enabled);
            println!("  storage: {:?}", config.cache.storage);
            println!("  memory_limit: {}", config.cache.memory_limit);
            println!("  default_ttl: {}s", config.cache.default_ttl);
            println!("  warm_enabled: {}", config.cache.warm_enabled);
            println!("  warm_schedule_secs: {}", config.cache.warm_schedule_secs);
            println!(
                "  warm_max_concurrency: {}",
                config.cache.warm_max_concurrency
            );

            if !config.virtualhost.is_empty() {
                println!("\n[[virtualhost]]");
                for vhost in &config.virtualhost {
                    println!("  domain: {}", vhost.domain);
                    println!("  root: {}", vhost.root);
                    if let Some(ref platform) = vhost.platform {
                        println!("  platform: {}", platform);
                    }
                    println!();
                }
            }

            println!("\n✓ Configuration test passed.");
        }
        ConfigCommand::ShowDefault => {
            let default_config = r#"# VeloServe Configuration
# See https://docs.veloserve.io for full documentation

[server]
listen = "0.0.0.0:8080"
# listen_ssl = "0.0.0.0:443"
workers = "auto"
max_connections = 10000
keepalive_timeout = 75
request_timeout = 60

# Bearer tokens for the /api/v1/* control API. Without at least one the control
# API refuses every request. On cPanel the WHM plugin manages this list; prefer
# exporting VELOSERVE_API_TOKEN over writing the secret into this file.
# [api]
# tokens = ["replace-with-a-generated-secret"]

[php]
enable = true
version = "8.2"
workers = 16
memory_limit = "256M"
max_execution_time = 30

[cache]
enable = true
l1_enabled = true
l2_enabled = true
storage = "memory"
memory_limit = "512M"
default_ttl = 3600
warm_enabled = true
warm_schedule_secs = 0
warm_max_queue_size = 2048
warm_max_concurrency = 4
warm_request_timeout_ms = 5000
warm_max_retries = 2
warm_retry_backoff_ms = 250
warm_dedupe_window_secs = 120
warm_batch_size = 64

# [ssl]
# cert = "/etc/veloserve/ssl/cert.pem"
# key = "/etc/veloserve/ssl/key.pem"
# # Only "TLSv1.2" and "TLSv1.3" are supported; anything else fails at startup.
# protocols = ["TLSv1.2", "TLSv1.3"]

# [[virtualhost]]
# domain = "example.com"
# root = "/var/www/example.com"
# platform = "wordpress"
# index = ["index.php", "index.html"]
#
# [virtualhost.cache]
# enable = true
# ttl = 7200
# vary = ["Accept-Encoding"]
"#;
            println!("{}", default_config);
        }
        ConfigCommand::ConvertApache {
            input,
            output,
            strict,
            vhosts_only,
        } => {
            use crate::apache_compat::{ApacheConfig, ApacheToVeloServeConverter};

            println!("Converting Apache configuration: {}", input);

            // Parse Apache config
            let apache_config = ApacheConfig::from_file(&input)
                .map_err(|e| anyhow!("Failed to parse Apache config: {}", e))?;

            println!(
                "✓ Parsed {} virtual hosts",
                apache_config.virtual_hosts.len()
            );

            // Convert to VeloServe
            let converter = ApacheToVeloServeConverter::new().strict(strict);

            let toml_output = if vhosts_only {
                converter.to_toml_vhosts_only(&apache_config)
            } else {
                converter.to_toml(&apache_config)
            };

            // Write output
            if let Some(output_path) = output {
                fs::write(&output_path, &toml_output)?;
                println!("✓ Converted configuration written to: {}", output_path);
            } else {
                println!("\n=== Converted Configuration ===\n");
                println!("{}", toml_output);
            }

            // Summary
            println!("\n=== Summary ===");
            println!("Virtual Hosts: {}", apache_config.virtual_hosts.len());
            for vhost in &apache_config.virtual_hosts {
                if let Some(domain) = vhost.server_names.first() {
                    println!("  - {} (port {})", domain, vhost.port);
                }
            }
        }
    }
    Ok(())
}

/// Stop the running server
pub fn stop_server(pid_file: &Path) -> Result<()> {
    println!("Stopping VeloServe...");
    let pid = find_server(pid_file)?;
    #[cfg(unix)]
    send_signal(pid, Signal::SIGTERM)?;
    #[cfg(windows)]
    {
        let killed = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .status()?;
        if !killed.success() {
            return Err(anyhow!("taskkill could not stop process {}", pid));
        }
        std::fs::remove_file(pid_file)?;
    }
    println!("Stop signal sent.");
    Ok(())
}

/// Wait for a server that was told to stop to release its ports
pub fn wait_until_stopped(pid_file: &Path) -> Result<()> {
    for _ in 0..100 {
        if running_pid(pid_file)?.is_none() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(anyhow!("the server did not stop within 10 seconds"))
}

/// Show server status
pub fn show_status(pid_file: &Path) -> Result<()> {
    println!("VeloServe Status");
    println!("================");

    match running_pid(pid_file)? {
        Some(pid) => {
            println!("Status: Running");
            println!("PID: {}", pid);
        }
        None => println!("Status: Not running"),
    }

    Ok(())
}

fn running_pid(pid_file: &Path) -> Result<Option<i32>> {
    pid_file::running_pid(pid_file).with_context(|| format!("cannot use {}", pid_file.display()))
}

fn find_server(pid_file: &Path) -> Result<i32> {
    running_pid(pid_file)?.ok_or_else(|| {
        anyhow!(
            "no running server found through {} (see --pid-file)",
            pid_file.display()
        )
    })
}

#[cfg(unix)]
fn send_signal(pid: i32, signal: Signal) -> Result<()> {
    nix::sys::signal::kill(Pid::from_raw(pid), signal)
        .with_context(|| format!("cannot signal process {}", pid))
}

fn read_warm_urls_from_file(file_path: &str) -> Result<Vec<String>> {
    let contents = fs::read_to_string(file_path)?;
    Ok(contents
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|line| line.trim().to_string())
        .collect())
}

/// Control API token for a CLI call: the flag wins, then the environment
fn resolve_cli_api_token(flag: Option<String>) -> Option<String> {
    flag.or_else(|| std::env::var(crate::config::API_TOKEN_ENV_VAR).ok())
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
}

impl ApiArgs {
    /// Send a request to the control API and return its JSON answer.
    async fn call(self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        let mut builder = Request::builder().method(method).uri(path);
        match resolve_cli_api_token(self.api_token) {
            Some(token) => {
                builder = builder.header("Authorization", format!("Bearer {}", token));
            }
            None => eprintln!(
                "No API token provided; pass --api-token or export {}.",
                crate::config::API_TOKEN_ENV_VAR
            ),
        }
        if body.is_some() {
            builder = builder.header("Content-Type", "application/json");
        }
        if self.api.starts_with("unix:") {
            builder = builder.header("Host", "localhost");
        }
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        let request = builder.body(Full::new(Bytes::from(body)))?;

        let response = if self.api.starts_with("unix:") {
            let addr = self.api.parse().map_err(|e: String| anyhow!(e))?;
            local_client::send(&addr, request).await
        } else {
            local_client::send_tcp(self.api.trim_end_matches('/'), request).await
        }
        .with_context(|| format!("cannot reach VeloServe at {} (see --api)", self.api))?;

        let status = response.status();
        let bytes = response.into_body().collect().await?.to_bytes();
        if !status.is_success() {
            let text = String::from_utf8_lossy(&bytes);
            return Err(anyhow!("API request failed ({}): {}", status, text));
        }
        Ok(serde_json::from_slice(&bytes)?)
    }
}

/// API path that purges a domain, a tag, or everything when neither is given.
fn purge_path(domain: Option<String>, tag: Option<String>) -> String {
    let query = match (domain, tag) {
        (Some(domain), _) => format!("?domain={}", percent_encode(&domain)),
        (None, Some(tag)) => format!("?tag={}", percent_encode(&tag)),
        (None, None) => String::new(),
    };
    format!("/api/v1/cache/purge{}", query)
}

fn percent_encode(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// Render the `cache` part of `/api/v1/cache/stats` for people.
fn format_cache_stats(stats: &Value) -> String {
    let megabytes = |value: &Value| value.as_u64().unwrap_or(0) as f64 / (1024.0 * 1024.0);
    let layer = |stats: &Value| match stats["enabled"].as_bool() {
        Some(true) => format!("{} hits, {} misses", stats["hits"], stats["misses"]),
        _ => "off".to_string(),
    };
    let enabled = stats["enabled"].as_bool().unwrap_or(false);

    format!(
        "Cache Statistics\n\
         ================\n\
         Cache:        {}\n\
         Entries:      {} in memory\n\
         Memory:       {:.1} of {:.1} MB\n\
         Memory layer: {}\n\
         Disk/Redis:   {}\n\
         Hit rate:     {:.1}%\n",
        if enabled { "on" } else { "off" },
        stats["entries"],
        megabytes(&stats["size_bytes"]),
        megabytes(&stats["max_memory"]),
        layer(&stats["l1"]),
        layer(&stats["l2"]),
        stats["hit_rate"].as_f64().unwrap_or(0.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purge_values_cannot_change_the_request() {
        assert_eq!(purge_path(None, None), "/api/v1/cache/purge");
        assert_eq!(
            purge_path(Some("example.com".to_string()), None),
            "/api/v1/cache/purge?domain=example%2Ecom"
        );
        assert_eq!(
            purge_path(None, Some("a&key=b c".to_string())),
            "/api/v1/cache/purge?tag=a%26key%3Db%20c"
        );
    }
}
