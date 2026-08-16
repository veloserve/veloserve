//! TLS support for VeloServe
//!
//! Loads certificates from config (global [ssl] + per-vhost ssl_certificate/ssl_certificate_key)
//! and builds a rustls ServerConfig with SNI-based certificate resolution.

use std::io::BufReader;
use std::path::Path;
use std::sync::Arc;

use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::ServerConfig;
use tracing::{info, warn};

use crate::config::Config;

/// SNI-aware certificate resolver that picks the right cert per domain.
#[derive(Debug)]
pub struct VeloServeCertResolver {
    default: Option<Arc<CertifiedKey>>,
    certs: std::collections::HashMap<String, Arc<CertifiedKey>>,
}

impl VeloServeCertResolver {
    pub fn from_config(config: &Config) -> Result<Self, Box<dyn std::error::Error>> {
        let mut resolver = Self {
            default: None,
            certs: std::collections::HashMap::new(),
        };

        if let Some(ref ssl) = config.ssl {
            match load_certified_key(&ssl.cert, &ssl.key) {
                Ok(ck) => {
                    info!("Loaded global SSL cert from {}", ssl.cert);
                    resolver.default = Some(Arc::new(ck));
                }
                Err(e) => warn!("Failed to load global SSL cert: {}", e),
            }
        }

        for vhost in &config.virtualhost {
            if let (Some(ref cert_path), Some(ref key_path)) =
                (&vhost.ssl_certificate, &vhost.ssl_certificate_key)
            {
                match load_certified_key(cert_path, key_path) {
                    Ok(ck) => {
                        info!("Loaded SSL cert for {} from {}", vhost.domain, cert_path);
                        resolver.certs.insert(vhost.domain.clone(), Arc::new(ck));
                    }
                    Err(e) => warn!("Failed to load SSL cert for {}: {}", vhost.domain, e),
                }
            }
        }

        if resolver.default.is_none() && resolver.certs.is_empty() {
            return Err("No SSL certificates loaded".into());
        }

        Ok(resolver)
    }
}

impl ResolvesServerCert for VeloServeCertResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        if let Some(sni) = client_hello.server_name() {
            if let Some(ck) = self.certs.get(sni) {
                return Some(ck.clone());
            }
        }
        self.default.clone()
    }
}

/// ALPN protocols advertised on the TLS listener, most preferred first.
///
/// A client only asks for HTTP/2 if the server offers `h2` in ALPN. With no
/// advertisement rustls negotiates nothing, every HTTPS connection falls back
/// to HTTP/1.1, and the HTTP/2 code path is unreachable no matter what the
/// server can do.
pub const ALPN_PROTOCOLS: [&[u8]; 2] = [b"h2", b"http/1.1"];

/// Advertise the protocols in [`ALPN_PROTOCOLS`] on a rustls server config.
fn apply_alpn(tls_config: &mut ServerConfig) {
    tls_config.alpn_protocols = ALPN_PROTOCOLS.iter().map(|p| p.to_vec()).collect();
}

pub fn build_tls_config(config: &Config) -> Result<ServerConfig, Box<dyn std::error::Error>> {
    let resolver = VeloServeCertResolver::from_config(config)?;

    let mut tls_config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(resolver));

    apply_alpn(&mut tls_config);

    Ok(tls_config)
}

fn load_certified_key(
    cert_path: &str,
    key_path: &str,
) -> Result<CertifiedKey, Box<dyn std::error::Error>> {
    let cert_file = std::fs::File::open(cert_path)?;
    let mut cert_reader = BufReader::new(cert_file);
    let certs: Vec<_> = rustls_pemfile::certs(&mut cert_reader)
        .filter_map(|c| c.ok())
        .collect();

    if certs.is_empty() {
        return Err(format!("No certificates found in {}", cert_path).into());
    }

    let key_file = std::fs::File::open(key_path)?;
    let mut key_reader = BufReader::new(key_file);
    let private_key = rustls_pemfile::private_key(&mut key_reader)?
        .ok_or_else(|| format!("No private key found in {}", key_path))?;

    let signing_key = rustls::crypto::ring::sign::any_supported_type(&private_key)?;

    Ok(CertifiedKey::new(certs, signing_key))
}

pub fn can_enable_tls(config: &Config) -> bool {
    if config.server.listen_ssl.is_none() {
        return false;
    }
    if let Some(ref ssl) = config.ssl {
        if Path::new(&ssl.cert).exists() && Path::new(&ssl.key).exists() {
            return true;
        }
    }
    config.virtualhost.iter().any(|v| {
        v.ssl_certificate
            .as_ref()
            .map_or(false, |p| Path::new(p).exists())
            && v.ssl_certificate_key
                .as_ref()
                .map_or(false, |p| Path::new(p).exists())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A resolver that never produces a certificate, so a `ServerConfig` can be
    /// built in a test without any cert or key on disk.
    #[derive(Debug)]
    struct NoCerts;

    impl ResolvesServerCert for NoCerts {
        fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
            None
        }
    }

    fn test_config() -> ServerConfig {
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("default protocol versions are supported")
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(NoCerts))
    }

    #[test]
    fn rustls_advertises_nothing_by_default() {
        // The reason HTTP/2 was never negotiated: rustls does not offer ALPN
        // unless it is told to. If this ever stops holding, `apply_alpn` is
        // no longer load-bearing and the test below should say why.
        assert!(test_config().alpn_protocols.is_empty());
    }

    #[test]
    fn apply_alpn_offers_h2_before_http11() {
        let mut tls_config = test_config();
        apply_alpn(&mut tls_config);

        assert_eq!(
            tls_config.alpn_protocols,
            vec![b"h2".to_vec(), b"http/1.1".to_vec()],
            "h2 must come first: rustls picks the server's most preferred match"
        );
    }

    #[test]
    fn advertised_protocols_are_the_ones_the_server_can_serve() {
        // Advertising a protocol the accept loop cannot dispatch would leave the
        // client speaking something the server does not answer.
        for proto in ALPN_PROTOCOLS {
            assert!(
                proto == b"h2" || proto == b"http/1.1",
                "unhandled ALPN protocol advertised: {:?}",
                std::str::from_utf8(proto)
            );
        }
    }
}
