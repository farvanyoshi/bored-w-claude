//! TLS client configuration (rustls + ring). Root certificates are read
//! from the system's PEM bundle with our own PEM/base64 parser.

use std::sync::{Arc, OnceLock};

/// Extract DER certificates from PEM text.
pub fn pem_certificates(pem: &str) -> Vec<Vec<u8>> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let mut out = Vec::new();
    let mut rest = pem;
    while let Some(b) = rest.find(BEGIN) {
        let after = &rest[b + BEGIN.len()..];
        let Some(e) = after.find(END) else { break };
        if let Some(der) = cs_codec::base64::decode(&after.as_bytes()[..e]) {
            out.push(der);
        }
        rest = &after[e + END.len()..];
    }
    out
}

/// Candidate CA bundle locations (SSL_CERT_FILE first).
pub fn bundle_paths() -> Vec<String> {
    let mut v = Vec::new();
    if let Ok(p) = std::env::var("SSL_CERT_FILE") {
        v.push(p);
    }
    for p in [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/ca-bundle.pem",
        "/etc/ssl/cert.pem",
        "/usr/local/etc/openssl/cert.pem",
        "/opt/homebrew/etc/openssl@3/cert.pem",
        "/usr/local/etc/openssl@3/cert.pem",
    ] {
        v.push(p.to_string());
    }
    v
}

/// The shared client configuration (built once).
pub fn client_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            for path in bundle_paths() {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    for der in pem_certificates(&text) {
                        let _ = roots.add(rustls::pki_types::CertificateDer::from(der));
                    }
                    if !roots.is_empty() {
                        break;
                    }
                }
            }
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("TLS protocol versions")
                .with_root_certificates(roots)
                .with_no_client_auth();
            cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
            Arc::new(cfg)
        })
        .clone()
}
