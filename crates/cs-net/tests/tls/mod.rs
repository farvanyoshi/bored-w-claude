//! TLS for servers at `localhost`, with a certificate made by `openssl`.

use std::sync::Arc;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ClientConfig, ServerConfig};

pub struct Local {
    cert: CertificateDer<'static>,
    key: Vec<u8>,
    /// Trusts that certificate alone.
    pub client: Arc<ClientConfig>,
}

impl Local {
    /// None without `openssl`. `name` keeps tests out of each other's way.
    pub fn new(name: &str) -> Option<Local> {
        let dir = std::env::temp_dir().join(format!("cs-net-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let made = std::process::Command::new("openssl")
            .args("req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes".split(' '))
            .args("-days 2 -subj /CN=localhost -keyout key.pem -out cert.pem".split(' '))
            .args(["-addext", "subjectAltName=DNS:localhost"])
            .args(["-addext", "basicConstraints=critical,CA:FALSE"])
            .current_dir(&dir)
            .output();
        if !made.is_ok_and(|o| o.status.success()) {
            return None;
        }
        let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
        let cert = cs_net::tls::pem_certificates(&read("cert.pem")).remove(0);
        let key: String = read("key.pem")
            .lines()
            .filter(|l| !l.starts_with('-'))
            .collect();
        let key = cs_codec::base64::decode(key.as_bytes()).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let cert = CertificateDer::from(cert);

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.clone()).unwrap();
        let mut client = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        client.alpn_protocols = cs_net::tls::client_config().alpn_protocols.clone();
        let client = Arc::new(client);
        Some(Local { cert, key, client })
    }

    /// A server that speaks the protocols in `offers` (ALPN).
    pub fn server(&self, offers: &[Vec<u8>]) -> Arc<ServerConfig> {
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(self.key.clone()));
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut server = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![self.cert.clone()], key)
            .unwrap();
        server.alpn_protocols = offers.to_vec();
        Arc::new(server)
    }
}
