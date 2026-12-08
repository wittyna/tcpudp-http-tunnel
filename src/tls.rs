use std::{fs::File, io::Read, path::Path, sync::Arc};

use anyhow::{Context, Result, anyhow, ensure};
use rustls::{ClientConfig, RootCertStore, ServerConfig, pki_types::CertificateDer};

use crate::Protocol;

const MAX_PEM_BYTES: usize = 1024 * 1024;

/// Read one bounded snapshot. Callers can fingerprint and parse these same bytes.
pub(crate) fn read_pem_file(path: &Path) -> Result<Vec<u8>> {
    let file = File::open(path).context("cannot open PEM file")?;
    let mut bytes = Vec::new();
    file.take(MAX_PEM_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .context("cannot read PEM file")?;
    ensure!(bytes.len() <= MAX_PEM_BYTES, "PEM file exceeds 1 MiB");
    Ok(bytes)
}

fn certificates(mut pem: &[u8]) -> Result<Vec<CertificateDer<'static>>> {
    ensure!(pem.len() <= MAX_PEM_BYTES, "PEM data exceeds 1 MiB");
    let certs = rustls_pemfile::certs(&mut pem)
        .collect::<std::io::Result<Vec<_>>>()
        // PEM parser errors can include malformed input. Never retain their
        // source text in a diagnostic that may reach service logs.
        .map_err(|_| anyhow!("invalid PEM certificate data"))?;
    ensure!(!certs.is_empty(), "no certificates in PEM data");
    Ok(certs)
}

pub fn client_config(ca_cert: Option<&Path>, protocol: Protocol) -> Result<Arc<ClientConfig>> {
    let ca_pem = ca_cert.map(read_pem_file).transpose()?;
    client_config_from_pem(ca_pem.as_deref(), protocol)
}

pub(crate) fn client_config_from_pem(
    ca_cert: Option<&[u8]>,
    protocol: Protocol,
) -> Result<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(pem) = ca_cert {
        for certificate in certificates(pem)? {
            roots
                .add(certificate)
                .map_err(|_| anyhow!("invalid CA certificate"))?;
        }
    }
    let mut config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = protocol.alpn();
    Ok(Arc::new(config))
}

pub fn server_config(cert: &Path, key: &Path, protocol: Protocol) -> Result<Arc<ServerConfig>> {
    let certificate = read_pem_file(cert)?;
    let key = read_pem_file(key)?;
    server_config_from_pem(&certificate, &key, protocol)
}

pub(crate) fn server_config_from_pem(
    cert: &[u8],
    mut key: &[u8],
    protocol: Protocol,
) -> Result<Arc<ServerConfig>> {
    let certificates = certificates(cert)?;
    ensure!(key.len() <= MAX_PEM_BYTES, "PEM data exceeds 1 MiB");
    let private_key = rustls_pemfile::private_key(&mut key)
        .map_err(|_| anyhow!("invalid PEM private key data"))?
        .context("no private key found in PEM data")?;
    let mut config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certificates, private_key)
        .map_err(|_| anyhow!("invalid TLS certificate/private key pair"))?;
    config.alpn_protocols = protocol.alpn();
    Ok(Arc::new(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_pem_paths_do_not_echo_misplaced_secret_values() {
        let files = tempfile::tempdir().unwrap();
        let secret = "misplaced-secret-0123456789abcdef";
        let path = files.path().join(secret);
        let error = read_pem_file(&path).unwrap_err();
        assert!(!format!("{error:#}").contains(secret));
        std::fs::write(&path, vec![b'x'; MAX_PEM_BYTES + 1]).unwrap();
        let error = read_pem_file(&path).unwrap_err();
        assert!(!format!("{error:#}").contains(secret));
    }

    #[test]
    fn pem_file_limit_accepts_boundary_and_rejects_larger_files() {
        let files = tempfile::tempdir().unwrap();
        let path = files.path().join("certificate.pem");
        let bytes = vec![b'x'; MAX_PEM_BYTES];
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(read_pem_file(&path).unwrap(), bytes);
        std::fs::write(&path, vec![b'x'; MAX_PEM_BYTES + 1]).unwrap();
        let error = read_pem_file(&path).unwrap_err();
        assert!(format!("{error:#}").contains("exceeds 1 MiB"));
        assert!(client_config(Some(&path), Protocol::Auto).is_err());
        assert!(server_config(&path, &path, Protocol::Auto).is_err());
    }

    #[test]
    fn snapshot_configs_preserve_alpn_and_reject_mismatched_keys() {
        let first = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let second = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert = first.cert.pem();
        let key = first.signing_key.serialize_pem();
        for protocol in [Protocol::Auto, Protocol::Http1, Protocol::Http2] {
            let server = server_config_from_pem(cert.as_bytes(), key.as_bytes(), protocol).unwrap();
            let client = client_config_from_pem(Some(cert.as_bytes()), protocol).unwrap();
            assert_eq!(server.alpn_protocols, protocol.alpn());
            assert_eq!(client.alpn_protocols, protocol.alpn());
        }
        assert!(
            server_config_from_pem(
                cert.as_bytes(),
                second.signing_key.serialize_pem().as_bytes(),
                Protocol::Auto,
            )
            .is_err()
        );
    }

    #[test]
    fn malformed_pem_errors_do_not_include_certificate_or_key_contents() {
        let secret = "secret-authentication-material-must-not-reach-logs";
        let valid = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        for malformed in [
            format!("-----BEGIN CERTIFICATE-----\n{secret}\n"),
            format!("-----BEGIN CERTIFICATE-----\n{secret}\n-----END CERTIFICATE-----\n"),
            secret.to_string(),
        ] {
            let error = client_config_from_pem(Some(malformed.as_bytes()), Protocol::Auto)
                .err()
                .unwrap();
            assert!(!format!("{error:#}").contains(secret));
        }
        for malformed in [
            format!("-----BEGIN PRIVATE KEY-----\n{secret}\n"),
            format!("-----BEGIN PRIVATE KEY-----\n{secret}\n-----END PRIVATE KEY-----\n"),
            secret.to_string(),
        ] {
            let error = server_config_from_pem(
                valid.cert.pem().as_bytes(),
                malformed.as_bytes(),
                Protocol::Auto,
            )
            .err()
            .unwrap();
            assert!(!format!("{error:#}").contains(secret));
        }
    }
}
