//! The FTPS certificate and the SFTP host key. Both are made automatically the first time the
//! server starts and kept in the data folder, so clients see the same identity every time.

use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::{HashAlg, PrivateKey, ssh_key::LineEnding};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const CERT_FILE: &str = "ftps-certificate.pem";
pub const KEY_FILE: &str = "ftps-private-key.pem";
pub const HOST_KEY_FILE: &str = "sftp-host-key-ed25519";

/// Paths of the FTPS certificate and key, and the certificate's SHA-256 fingerprint.
#[derive(Debug, Clone)]
pub struct TlsFiles {
    pub cert: PathBuf,
    pub key: PathBuf,
    pub fingerprint: String,
    pub created: bool,
}

/// Loads the FTPS certificate, creating a self-signed one (valid for 20 years) if needed.
pub fn tls_files(dir: &Path) -> io::Result<TlsFiles> {
    let cert = dir.join(CERT_FILE);
    let key = dir.join(KEY_FILE);
    let mut created = false;
    if !(cert.is_file() && key.is_file()) {
        make_certificate(&cert, &key)?;
        created = true;
    }
    let pem = fs::read_to_string(&cert)?;
    let der = pem_to_der(&pem).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the FTPS certificate file is damaged"))?;
    Ok(TlsFiles { cert, key, fingerprint: sha256_colon(&der), created })
}

/// Replaces the FTPS certificate with a new one.
pub fn regenerate_certificate(dir: &Path) -> io::Result<TlsFiles> {
    let _ = fs::remove_file(dir.join(CERT_FILE));
    let _ = fs::remove_file(dir.join(KEY_FILE));
    tls_files(dir)
}

fn make_certificate(cert_path: &Path, key_path: &Path) -> io::Result<()> {
    let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "ferry".into());
    let mut params = rcgen::CertificateParams::new(vec![host.to_lowercase(), "localhost".into()]).map_err(io::Error::other)?;
    let mut dn = rcgen::DistinguishedName::new();
    dn.push(rcgen::DnType::CommonName, format!("Ferry FTPS server ({host})"));
    dn.push(rcgen::DnType::OrganizationName, "Ferry");
    params.distinguished_name = dn;
    let year = chrono::Datelike::year(&chrono::Local::now());
    params.not_before = rcgen::date_time_ymd(year - 1, 1, 1);
    params.not_after = rcgen::date_time_ymd(year + 20, 1, 1);
    let key_pair = rcgen::KeyPair::generate().map_err(io::Error::other)?;
    let cert = params.self_signed(&key_pair).map_err(io::Error::other)?;
    fs::write(key_path, key_pair.serialize_pem())?;
    fs::write(cert_path, cert.pem())?;
    Ok(())
}

fn pem_to_der(pem: &str) -> Option<Vec<u8>> {
    let body: String = pem
        .lines()
        .skip_while(|l| !l.starts_with("-----BEGIN CERTIFICATE"))
        .skip(1)
        .take_while(|l| !l.starts_with("-----END"))
        .collect();
    base64_decode(&body)
}

fn sha256_colon(data: &[u8]) -> String {
    let d = ring::digest::digest(&ring::digest::SHA256, data);
    d.as_ref().iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// Loads the SFTP host key, creating an Ed25519 key if needed. Returns the key, its
/// `SHA256:...` fingerprint and whether it was just created.
pub fn host_key(dir: &Path) -> io::Result<(PrivateKey, String, bool)> {
    let path = dir.join(HOST_KEY_FILE);
    let (key, created) = match fs::read_to_string(&path) {
        Ok(text) => (
            PrivateKey::from_openssh(text.as_bytes()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("the SFTP host key file is damaged: {e}")))?,
            false,
        ),
        Err(_) => {
            use ring::rand::SecureRandom;
            let mut seed = [0u8; 32];
            ring::rand::SystemRandom::new().fill(&mut seed).map_err(|_| io::Error::other("no random numbers"))?;
            let mut key = PrivateKey::from(Ed25519Keypair::from_seed(&seed));
            key.set_comment("ferry host key");
            let text = key.to_openssh(LineEnding::default()).map_err(io::Error::other)?;
            fs::write(&path, text.as_bytes())?;
            (key, true)
        }
    };
    let fp = key.public_key().fingerprint(HashAlg::Sha256).to_string();
    Ok((key, fp, created))
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    }
    let clean: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=').collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        let mut acc = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            acc |= val(c)? << (18 - 6 * i);
        }
        let bytes = acc.to_be_bytes();
        out.extend_from_slice(&bytes[1..chunk.len()]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_and_reuses_keys() {
        let dir = std::env::temp_dir().join(format!("ferry-keys-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let a = tls_files(&dir).unwrap();
        assert!(a.created);
        let b = tls_files(&dir).unwrap();
        assert!(!b.created);
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_eq!(a.fingerprint.len(), 32 * 3 - 1);
        let (_, fp1, c1) = host_key(&dir).unwrap();
        let (_, fp2, c2) = host_key(&dir).unwrap();
        assert!(c1 && !c2);
        assert_eq!(fp1, fp2);
        assert!(fp1.starts_with("SHA256:"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn base64() {
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("aGk=").unwrap(), b"hi");
    }
}
