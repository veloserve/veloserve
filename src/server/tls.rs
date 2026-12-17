//! TLS support for VeloServe
//!
//! Loads certificates from config (global [ssl] + per-vhost ssl_certificate/ssl_certificate_key)
//! and builds a rustls ServerConfig with SNI-based certificate resolution.

use std::path::Path;
use std::sync::Arc;

use rustls::pki_types::pem::{self, PemObject};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{ServerConfig, SupportedProtocolVersion};
use tracing::{info, warn};

use crate::config::{Config, TlsVersion};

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

/// ALPN protocols offered on the TLS listener, most preferred first.
///
/// A client only speaks HTTP/2 if the server offers `h2` here.
pub const ALPN_PROTOCOLS: [&[u8]; 2] = [b"h2", b"http/1.1"];

/// rustls has deprecated ring in favour of aws-lc-rs, which needs a C compiler
/// for every platform we release for. Until that move, ring stays supported.
#[allow(deprecated)]
fn crypto_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

pub fn build_tls_config(config: &Config) -> Result<ServerConfig, Box<dyn std::error::Error>> {
    let resolver = VeloServeCertResolver::from_config(config)?;

    let provider = Arc::new(crypto_provider());

    // Without an [ssl] section there is nowhere to configure protocols — the
    // certs came from the vhosts — so fall back to rustls' safe defaults.
    let builder = match config.ssl.as_ref() {
        Some(ssl) => {
            let versions = rustls_versions(&ssl.protocol_versions()?);
            // Log what rustls was actually given, not what the file said, so
            // the log is evidence the setting took effect rather than an echo.
            info!(
                "TLS protocol versions enabled: {}",
                versions
                    .iter()
                    .map(|v| format!("{:?}", v.version))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            ServerConfig::builder_with_provider(provider).with_protocol_versions(&versions)?
        }
        None => {
            ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions()?
        }
    };

    let mut tls_config = builder
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(resolver));
    tls_config.alpn_protocols = ALPN_PROTOCOLS.iter().map(|p| p.to_vec()).collect();

    Ok(tls_config)
}

/// Translate configured versions into the rustls constants.
fn rustls_versions(versions: &[TlsVersion]) -> Vec<&'static SupportedProtocolVersion> {
    versions
        .iter()
        .map(|v| match v {
            TlsVersion::Tls12 => &rustls::version::TLS12,
            TlsVersion::Tls13 => &rustls::version::TLS13,
        })
        .collect()
}

fn load_certified_key(
    cert_path: &str,
    key_path: &str,
) -> Result<CertifiedKey, Box<dyn std::error::Error>> {
    let certs: Vec<_> = CertificateDer::pem_file_iter(cert_path)
        .map_err(|e| format!("Cannot read {}: {}", cert_path, e))?
        .filter_map(|c| c.ok())
        .collect();

    if certs.is_empty() {
        return Err(format!("No certificates found in {}", cert_path).into());
    }

    let private_key = PrivateKeyDer::from_pem_file(key_path).map_err(|e| match e {
        pem::Error::NoItemsFound => format!("No private key found in {}", key_path),
        e => format!("Cannot read {}: {}", key_path, e),
    })?;

    let signing_key = rustls::crypto::ring::sign::any_supported_type(&private_key)?;

    Ok(CertifiedKey::new(certs, signing_key))
}

/// Whether the configuration asks for HTTPS, working certificates or not.
pub fn is_configured(config: &Config) -> bool {
    let vhost_cert = |v: &crate::config::VirtualHostConfig| {
        v.ssl_certificate.is_some() && v.ssl_certificate_key.is_some()
    };
    config.server.listen_ssl.is_some()
        && (config.ssl.is_some() || config.virtualhost.iter().any(vhost_cert))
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
            .is_some_and(|p| Path::new(p).exists())
            && v.ssl_certificate_key
                .as_ref()
                .is_some_and(|p| Path::new(p).exists())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::ProtocolVersion;

    fn enabled(versions: &[TlsVersion]) -> Vec<ProtocolVersion> {
        rustls_versions(versions)
            .iter()
            .map(|v| v.version)
            .collect()
    }

    #[test]
    fn test_maps_versions_onto_rustls_constants() {
        assert_eq!(
            enabled(&[TlsVersion::Tls12]),
            vec![ProtocolVersion::TLSv1_2]
        );
        assert_eq!(
            enabled(&[TlsVersion::Tls13]),
            vec![ProtocolVersion::TLSv1_3]
        );
    }

    #[test]
    fn test_restricting_to_tls13_drops_tls12() {
        let versions = enabled(&[TlsVersion::Tls13]);
        assert!(
            !versions.contains(&ProtocolVersion::TLSv1_2),
            "a TLSv1.3-only config must not leave TLS 1.2 enabled"
        );
    }

    #[test]
    fn test_rustls_accepts_a_restricted_version_list() {
        // This is the list `build_tls_config` hands to rustls; a version the
        // provider cannot serve would fail here rather than at handshake time.
        let provider = Arc::new(crypto_provider());
        assert!(ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&rustls_versions(&[TlsVersion::Tls13]))
            .is_ok());
    }
}
