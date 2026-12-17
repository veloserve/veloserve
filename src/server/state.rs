//! What the server runs on, and how a configuration reload replaces it.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use parking_lot::RwLock;
use tokio::sync::Semaphore;
use tokio_rustls::TlsAcceptor;
use tracing::{error, warn};

use super::{tls, CacheWarmer};
use crate::cache::{build_page_cache_key, CacheManager};
use crate::config::{Config, VirtualHostConfig};
use crate::php::PhpPool;

/// Everything derived from one load of the configuration.
pub(super) struct State {
    pub config: Arc<Config>,
    pub cache: Arc<CacheManager>,
    pub warmer: Arc<CacheWarmer>,
    pub php_pool: Arc<PhpPool>,
    /// Present when HTTPS is configured and at least one certificate loaded.
    pub tls: Option<TlsAcceptor>,
    /// One budget shared by all listeners: `max_connections` is a limit on the
    /// server, not on a single listener.
    pub limiter: Arc<Semaphore>,
}

impl State {
    pub fn new(config: Config) -> Self {
        let config = Arc::new(config);
        Self {
            cache: Arc::new(CacheManager::new(&config.cache)),
            warmer: CacheWarmer::new(config.clone()),
            php_pool: Arc::new(PhpPool::new(&config.php)),
            tls: Self::load_tls(&config),
            limiter: Arc::new(Semaphore::new(config.server.max_connections)),
            config,
        }
    }

    /// The HTTPS setup for `config`, or `None` when HTTPS is off.
    fn load_tls(config: &Config) -> Option<TlsAcceptor> {
        if !tls::can_enable_tls(config) {
            return None;
        }
        match tls::build_tls_config(config) {
            Ok(tls_config) => Some(TlsAcceptor::from(Arc::new(tls_config))),
            Err(e) => {
                error!("Failed to configure TLS, HTTPS disabled: {}", e);
                None
            }
        }
    }

    /// Build the state for a new configuration, keeping every part whose
    /// settings did not change. `self` is untouched, so an error leaves the
    /// server exactly as it was.
    pub async fn reloaded(&self, config: Config) -> Result<Self> {
        let old = &self.config;
        let config = Arc::new(config);

        // Certificates are renewed in place, so they are read again even when
        // the configuration names the same files.
        let tls = Self::load_tls(&config);
        if tls.is_none() && self.tls.is_some() && tls::is_configured(&config) {
            bail!("no configured certificate could be loaded, HTTPS would stop working");
        }

        let php_pool = self.reloaded_php(&config).await?;

        let (cache, warmer) = if config.cache == old.cache {
            (self.cache.clone(), self.warmer.clone())
        } else {
            (
                Arc::new(CacheManager::new(&config.cache)),
                CacheWarmer::new(config.clone()),
            )
        };

        // Connections keep the permit of the budget they were accepted under,
        // so for a while after a change the two budgets add up.
        let limiter = if config.server.max_connections == old.server.max_connections {
            self.limiter.clone()
        } else {
            Arc::new(Semaphore::new(config.server.max_connections))
        };

        Ok(Self {
            config,
            cache,
            warmer,
            php_pool,
            tls,
            limiter,
        })
    }

    async fn reloaded_php(&self, config: &Config) -> Result<Arc<PhpPool>> {
        let unchanged = config.php == self.config.php;

        // Embedded PHP lives inside this process and cannot be started twice.
        if self.php_pool.is_embed_mode() {
            if !unchanged {
                warn!("Changes to [php] need a restart when PHP runs in embed mode");
            }
            return Ok(self.php_pool.clone());
        }
        // PHP that was missing at startup is looked for again.
        if unchanged && (self.php_pool.is_available() || !config.php.enable) {
            return Ok(self.php_pool.clone());
        }

        let pool = PhpPool::new(&config.php);
        pool.start().await.context("cannot start PHP")?;
        if config.php.enable && self.php_pool.is_available() && !pool.is_available() {
            bail!("PHP does not work with the new [php] settings");
        }
        Ok(Arc::new(pool))
    }

    /// Undo a [`State::reloaded`] that is not going to be used.
    pub fn discard(&self, current: &State) {
        if !Arc::ptr_eq(&self.warmer, &current.warmer) {
            self.warmer.stop();
        }
    }

    /// Take over from `old`, which no longer receives new requests.
    pub async fn replace(&self, old: &State) {
        if Arc::ptr_eq(&self.warmer, &old.warmer) {
            self.warmer.set_config(self.config.clone());
        } else {
            old.warmer.stop();
            self.warmer.start();
        }

        match changed_sites(&old.config, &self.config) {
            Changed::All => self.cache.purge_all().await,
            Changed::Hosts(hosts) => {
                for host in hosts {
                    let prefix = build_page_cache_key(host, "/");
                    self.cache.purge_by_prefix(&prefix).await;
                }
            }
        }
    }
}

#[derive(Debug, PartialEq)]
enum Changed<'a> {
    All,
    Hosts(BTreeSet<&'a str>),
}

/// Hosts whose cached pages may differ under the new configuration.
///
/// Compares what each host resolves to rather than the list entries, so a new
/// site that used to fall through to the `*` site counts as changed.
fn changed_sites<'a>(old: &'a Config, new: &'a Config) -> Changed<'a> {
    let changed = |host: &str| match (old.find_vhost(host), new.find_vhost(host)) {
        (Some(old), Some(new)) => !same_content(old, new),
        (None, None) => false,
        _ => true,
    };

    // "*" resolves like any host that has no entry of its own.
    if changed("*") {
        return Changed::All;
    }
    let hosts = old.virtualhost.iter().chain(&new.virtualhost);
    Changed::Hosts(
        hosts
            .map(|vhost| vhost.domain.as_str())
            .filter(|domain| changed(domain))
            .collect(),
    )
}

/// Whether two sites serve the same pages. A renewed certificate does not
/// change them, so it must not empty the cache.
fn same_content(a: &VirtualHostConfig, b: &VirtualHostConfig) -> bool {
    let without_tls = |vhost: &VirtualHostConfig| VirtualHostConfig {
        domain: String::new(),
        ssl_certificate: None,
        ssl_certificate_key: None,
        ..vhost.clone()
    };
    without_tls(a) == without_tls(b)
}

/// The current [`State`], read again for every connection and request.
pub(super) struct SharedState(RwLock<Arc<State>>);

impl SharedState {
    pub fn new(state: Arc<State>) -> Self {
        Self(RwLock::new(state))
    }

    pub fn load(&self) -> Arc<State> {
        self.0.read().clone()
    }

    pub fn store(&self, state: Arc<State>) {
        *self.0.write() = state;
    }
}

/// Asks a running server to load its configuration file again, on SIGHUP.
pub struct ReloadTrigger {
    config_path: PathBuf,
    #[cfg(unix)]
    signal: tokio::signal::unix::Signal,
}

impl ReloadTrigger {
    /// Start listening for SIGHUP. Until then the signal ends the process, so
    /// install this before reading the configuration for the first time.
    pub fn install(config_path: PathBuf) -> std::io::Result<Self> {
        Ok(Self {
            config_path,
            #[cfg(unix)]
            signal: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?,
        })
    }

    /// Wait for the next request to reload and load the configuration.
    pub(super) async fn next(&mut self) -> Result<Config> {
        #[cfg(unix)]
        self.signal.recv().await;
        #[cfg(not(unix))]
        std::future::pending::<()>().await;

        Config::load(&self.config_path)
            .with_context(|| format!("cannot load {}", self.config_path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(vhosts: &[(&str, &str)]) -> Config {
        let toml: String = vhosts
            .iter()
            .map(|(domain, root)| {
                format!("[[virtualhost]]\ndomain = \"{domain}\"\nroot = \"{root}\"\n")
            })
            .collect();
        Config::from_toml(&toml).unwrap()
    }

    fn hosts(expected: &[&'static str]) -> Changed<'static> {
        Changed::Hosts(expected.iter().copied().collect())
    }

    #[test]
    fn only_sites_that_resolve_differently_are_changed() {
        let old = config(&[("a", "/a"), ("b", "/b")]);
        assert_eq!(changed_sites(&old, &old), hosts(&[]));

        let moved = config(&[("a", "/a"), ("b", "/b2")]);
        assert_eq!(changed_sites(&old, &moved), hosts(&["b"]));

        let removed = config(&[("a", "/a")]);
        assert_eq!(changed_sites(&old, &removed), hosts(&["b"]));
        assert_eq!(changed_sites(&removed, &old), hosts(&["b"]));
    }

    #[test]
    fn the_catch_all_site_affects_every_host() {
        let old = config(&[("a", "/a"), ("*", "/default")]);
        let moved = config(&[("a", "/a"), ("*", "/other")]);
        assert_eq!(changed_sites(&old, &moved), Changed::All);

        // Entries are matched in order, so moving `*` first hides `a`.
        let reordered = config(&[("*", "/default"), ("a", "/a")]);
        assert_eq!(changed_sites(&old, &reordered), hosts(&["a"]));
    }

    #[test]
    fn a_new_certificate_does_not_change_a_site() {
        let old = config(&[("a", "/a")]);
        let mut renewed = old.clone();
        renewed.virtualhost[0].ssl_certificate = Some("/new.crt".to_string());
        assert_eq!(changed_sites(&old, &renewed), hosts(&[]));
    }
}
