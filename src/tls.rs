use crate::config::TlsConfig;
use acme_lib::{Directory, DirectoryUrl};
use acme_lib::persist::FilePersist;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use std::sync::Arc;
use std::path::Path;
use std::sync::Mutex;
use tokio_rustls::TlsAcceptor;
use std::collections::HashMap;
use std::time::Duration;

#[derive(Clone)]
pub struct ChallengeStore {
    challenges: Arc<Mutex<HashMap<String, String>>>,
}

impl ChallengeStore {
    pub fn new() -> Self {
        Self {
            challenges: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn set(&self, token: String, proof: String) {
        self.challenges.lock().unwrap().insert(token, proof);
    }

    pub fn get(&self, token: &str) -> Option<String> {
        self.challenges.lock().unwrap().get(token).cloned()
    }

    #[allow(dead_code)]
    pub fn remove(&self, token: &str) {
        self.challenges.lock().unwrap().remove(token);
    }

    #[allow(dead_code)]
    pub fn clear(&self) {
        self.challenges.lock().unwrap().clear();
    }
}

fn load_certs(path: &Path) -> anyhow::Result<Vec<CertificateDer<'static>>> {
    let file = std::fs::File::open(path)?;
    let mut reader = std::io::BufReader::new(file);
    let certs = rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()?;
    if certs.is_empty() {
        anyhow::bail!("No certificates found in {}", path.display());
    }
    Ok(certs)
}

fn load_private_key(path: &Path) -> anyhow::Result<PrivateKeyDer<'static>> {
    let file = std::fs::File::open(path)?;
    let mut reader = std::io::BufReader::new(file);
    let key = rustls_pemfile::private_key(&mut reader)?
        .ok_or_else(|| anyhow::anyhow!("No private key found in {}", path.display()))?;
    Ok(key)
}

fn make_acceptor(certs: Vec<CertificateDer<'static>>, key: PrivateKeyDer<'static>) -> anyhow::Result<TlsAcceptor> {
    let mut config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}

pub fn make_self_signed_acceptor(domain: &str) -> anyhow::Result<TlsAcceptor> {
    let key_pair = rcgen::KeyPair::generate()?;
    let params = rcgen::CertificateParams::new(vec![domain.to_string()])?;
    let cert = params.self_signed(&key_pair)?;

    let pem_cert = cert.pem();
    let pem_key = key_pair.serialize_pem();

    let certs = rustls_pemfile::certs(&mut pem_cert.as_bytes())
        .collect::<Result<Vec<_>, _>>()?;
    let key = rustls_pemfile::private_key(&mut pem_key.as_bytes())?
        .ok_or_else(|| anyhow::anyhow!("Failed to parse self-signed key"))?;

    make_acceptor(certs, key)
}

fn acme_order_cert(
    domain: &str,
    email: &str,
    cache_dir: &Path,
    staging: bool,
    challenge_store: &ChallengeStore,
) -> anyhow::Result<(String, String)> {
    let url = if staging {
        DirectoryUrl::LetsEncryptStaging
    } else {
        DirectoryUrl::LetsEncrypt
    };

    std::fs::create_dir_all(cache_dir)?;
    let persist = FilePersist::new(cache_dir);
    let dir = Directory::from_url(persist, url)?;

    let account = dir.account(email)?;
    let mut order = account.new_order(domain, &[])?;

    let auths = order.authorizations()?;
    for auth in &auths {
        if !auth.need_challenge() {
            continue;
        }
        let http_challenge = auth.http_challenge();
        if http_challenge.need_validate() {
            let token = http_challenge.http_token().to_string();
            let proof = http_challenge.http_proof();
            challenge_store.set(token, proof);
            http_challenge.validate(5000)?;
        }
    }

    order.refresh()?;
    let csr = order.confirm_validations()
        .ok_or_else(|| anyhow::anyhow!("Order not ready after validation"))?;

    let pkey = acme_lib::create_rsa_key(2048);
    let cert_order = csr.finalize_pkey(pkey, 5000)?;
    let certificate = cert_order.download_and_save_cert()?;

    let cert_chain = certificate.certificate().to_string();
    let private_key = certificate.private_key().to_string();

    Ok((cert_chain, private_key))
}

pub enum CertificateSource {
    Acme,
    Custom,
    SelfSigned,
}

fn check_cert_expiry(path: &Path) -> bool {
    let certs = match load_certs(path) {
        Ok(c) => c,
        Err(_) => return true,
    };

    let Some(cert_der) = certs.first() else {
        return true;
    };

    let (_, parsed) = match x509_parser::parse_x509_certificate(cert_der.as_ref()) {
        Ok(p) => p,
        Err(_) => return true,
    };

    match parsed.validity().time_to_expiration() {
        Some(remaining) => {
            let thirty_days = time::Duration::days(30);
            remaining < thirty_days
        }
        None => true,
    }
}

pub async fn setup_tls(
    tls_config: &Option<TlsConfig>,
    challenge_store: &ChallengeStore,
) -> anyhow::Result<(TlsAcceptor, CertificateSource)> {
    let Some(config) = tls_config else {
        tracing::warn!("No TLS config found; using self-signed certificate");
        let acceptor = make_self_signed_acceptor("localhost")?;
        return Ok((acceptor, CertificateSource::SelfSigned));
    };

    if let (Some(cert_path), Some(key_path)) = (&config.cert_path, &config.key_path) {
        tracing::info!("Loading TLS certificates from {} and {}", cert_path.display(), key_path.display());
        let certs = load_certs(cert_path)?;
        let key = load_private_key(key_path)?;
        let acceptor = make_acceptor(certs, key)?;
        return Ok((acceptor, CertificateSource::Custom));
    }

    let domain = config.domain.as_ref()
        .ok_or_else(|| anyhow::anyhow!("TLS config requires domain or cert_path/key_path"))?;
    let email = config.email.as_ref()
        .ok_or_else(|| anyhow::anyhow!("TLS config requires email for Let's Encrypt"))?;

    let cache_dir = &config.cache_dir;
    let cert_path = cache_dir.join("cert.pem");
    let key_path = cache_dir.join("key.pem");

    if cert_path.exists() && key_path.exists() {
        tracing::info!("Loading cached TLS certificates for {}", domain);
        let certs = load_certs(&cert_path)?;
        let key = load_private_key(&key_path)?;
        let acceptor = make_acceptor(certs, key)?;

        tokio::spawn(renewal_task(
            domain.clone(),
            email.clone(),
            config.staging,
            cache_dir.clone(),
            challenge_store.clone(),
        ));

        return Ok((acceptor, CertificateSource::Acme));
    }

    tracing::info!("Obtaining TLS certificate from Let's Encrypt for {}", domain);

    let domain_c = domain.clone();
    let email_c = email.clone();
    let cache_dir_c = cache_dir.clone();
    let staging = config.staging;
    let store = challenge_store.clone();

    let (cert_pem, key_pem) = tokio::task::spawn_blocking(move || {
        acme_order_cert(&domain_c, &email_c, &cache_dir_c, staging, &store)
    })
    .await
    .map_err(|e| anyhow::anyhow!("ACME task join failed: {}", e))??;

    tokio::fs::write(&cert_path, &cert_pem).await?;
    tokio::fs::write(&key_path, &key_pem).await?;

    let certs = load_certs(&cert_path)?;
    let key = load_private_key(&key_path)?;
    let acceptor = make_acceptor(certs, key)?;

    tokio::spawn(renewal_task(
        domain.clone(),
        email.clone(),
        config.staging,
        cache_dir.clone(),
        challenge_store.clone(),
    ));

    Ok((acceptor, CertificateSource::Acme))
}

async fn renewal_task(
    domain: String,
    email: String,
    staging: bool,
    cache_dir: std::path::PathBuf,
    challenge_store: ChallengeStore,
) {
    let mut interval = tokio::time::interval(Duration::from_secs(86400));
    interval.tick().await;

    loop {
        interval.tick().await;

        let cert_path = cache_dir.join("cert.pem");
        if !check_cert_expiry(&cert_path) {
            continue;
        }

        tracing::info!("Renewing Let's Encrypt certificate for {}", domain);
        let store = challenge_store.clone();
        let domain_c = domain.clone();
        let email_c = email.clone();
        let cache_dir_c = cache_dir.clone();

        match tokio::task::spawn_blocking(move || {
            acme_order_cert(&domain_c, &email_c, &cache_dir_c, staging, &store)
        }).await {
            Ok(Ok((ref cert_pem, ref key_pem))) => {
                let _ = std::fs::write(cache_dir.join("cert.pem"), cert_pem);
                let _ = std::fs::write(cache_dir.join("key.pem"), key_pem);
                tracing::info!("Certificate renewed for {}", domain);
            }
            Ok(Err(e)) => tracing::error!("Failed to renew certificate for {}: {}", domain, e),
            Err(e) => tracing::error!("Renewal task panicked for {}: {}", domain, e),
        }
    }
}
