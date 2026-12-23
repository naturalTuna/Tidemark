//! TLS on the client port (step 36): the server's rustls configuration
//! from `ssl_cert_file`/`ssl_key_file`, and the stream a connection reads
//! and writes through, plaintext or TLS.
//!
//! The handshake follows an SSLRequest answered with 'S', as in
//! PostgreSQL. rustls with the aws-lc-rs provider: TLS 1.2 and 1.3 with
//! rustls' default cipher suites.
//!
//! The certificate's `tls-server-end-point` hash (RFC 5929) is computed
//! once at load, for SCRAM-SHA-256-PLUS.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use sha2::{Digest, Sha224, Sha256, Sha384, Sha512};

use super::config::{Config, TlsVersion};
use crate::sql::activity::SslInfo;

/// Errors loading the certificate or key.
#[derive(Debug, thiserror::Error)]
pub enum TlsError {
    #[error("could not read {file}: {source}")]
    Read { file: String, source: io::Error },
    #[error("{file} has group or world access (mode {mode:o}); use chmod 600")]
    KeyAccess { file: String, mode: u32 },
    #[error("no certificate in {0}")]
    NoCertificate(String),
    #[error("invalid {what} in {file}: {reason}")]
    Pem {
        what: &'static str,
        file: String,
        reason: String,
    },
    #[error("ssl configuration: {0}")]
    Config(#[from] rustls::Error),
}

/// The server side of TLS: the rustls configuration and the channel
/// binding data of its certificate.
#[derive(Debug)]
pub struct TlsServer {
    pub config: Arc<ServerConfig>,
    /// The `tls-server-end-point` data; `None` when the certificate's
    /// signature algorithm names no hash (RSA-PSS, EdDSA), and then
    /// SCRAM-SHA-256-PLUS is not offered.
    pub end_point: Option<Vec<u8>>,
}

/// The server's TLS configuration when `ssl = on` (`None` otherwise).
/// Relative file names are under `dir`.
pub fn load(dir: &Path, cfg: &Config) -> Result<Option<Arc<TlsServer>>, TlsError> {
    if !cfg.ssl {
        return Ok(None);
    }
    let cert_path = dir.join(&cfg.ssl_cert_file);
    let key_path = dir.join(&cfg.ssl_key_file);
    let cert_name = cert_path.display().to_string();
    let key_name = key_path.display().to_string();
    let read = |p: &Path, file: &str| {
        std::fs::read(p).map_err(|source| TlsError::Read {
            file: file.to_owned(),
            source,
        })
    };
    let pem_err = |what, file: &str, e: rustls::pki_types::pem::Error| TlsError::Pem {
        what,
        file: file.to_owned(),
        reason: e.to_string(),
    };

    let certs = CertificateDer::pem_slice_iter(&read(&cert_path, &cert_name)?)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| pem_err("certificate", &cert_name, e))?;
    let Some(first) = certs.first() else {
        return Err(TlsError::NoCertificate(cert_name));
    };
    let end_point = end_point_hash(first);
    // Checked before reading, like PostgreSQL's check of its key file.
    let mode = std::fs::metadata(&key_path)
        .map_err(|source| TlsError::Read {
            file: key_name.clone(),
            source,
        })?
        .permissions()
        .mode();
    if mode & 0o077 != 0 {
        return Err(TlsError::KeyAccess {
            file: key_name,
            mode: mode & 0o777,
        });
    }
    let key = PrivateKeyDer::from_pem_slice(&read(&key_path, &key_name)?)
        .map_err(|e| pem_err("private key", &key_name, e))?;

    let versions: &[&rustls::SupportedProtocolVersion] = match cfg.ssl_min_protocol_version {
        TlsVersion::Tls12 => &[&rustls::version::TLS13, &rustls::version::TLS12],
        TlsVersion::Tls13 => &[&rustls::version::TLS13],
    };
    let config = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_protocol_versions(versions)?
    .with_no_client_auth()
    .with_single_cert(certs, key)?;
    Ok(Some(Arc::new(TlsServer {
        config: Arc::new(config),
        end_point,
    })))
}

/// One DER element: its tag, contents and what follows it.
fn der_element(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let len = rest[..n]
            .iter()
            .fold(0usize, |acc, &b| (acc << 8) | usize::from(b));
        (len, &rest[n..])
    };
    (rest.len() >= len).then(|| (tag, &rest[..len], &rest[len..]))
}

const SEQUENCE: u8 = 0x30;
const OID: u8 = 0x06;

/// The OID of a certificate's signatureAlgorithm (DER contents).
/// `Certificate ::= SEQUENCE { tbsCertificate, signatureAlgorithm
/// AlgorithmIdentifier, signatureValue }`.
fn signature_algorithm(cert: &[u8]) -> Option<&[u8]> {
    let (tag, body, _) = der_element(cert)?;
    if tag != SEQUENCE {
        return None;
    }
    let (_, _tbs, rest) = der_element(body)?;
    let (tag, alg, _) = der_element(rest)?;
    if tag != SEQUENCE {
        return None;
    }
    let (tag, oid, _) = der_element(alg)?;
    (tag == OID).then_some(oid)
}

/// Hash functions for `tls-server-end-point`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EndPointHash {
    Sha224,
    Sha256,
    Sha384,
    Sha512,
}

/// The hash RFC 5929 section 4.1 picks for a signature algorithm OID: the
/// signature's own hash, with MD5 and SHA-1 replaced by SHA-256 (as
/// PostgreSQL does with OpenSSL's table). `None` when the algorithm names
/// no hash.
fn end_point_hash_for(oid: &[u8]) -> Option<EndPointHash> {
    // 1.2.840.113549.1.1.x: PKCS #1 RSA.
    const RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01];
    // 1.2.840.10045.4.x: ECDSA.
    const ECDSA: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04];
    // 2.16.840.1.101.3.4.3.x: DSA and ECDSA with SHA-2 / SHA-3 (NIST).
    const NIST_SIG: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03];
    use EndPointHash::*;
    if let Some(rest) = oid.strip_prefix(RSA) {
        return match rest {
            [4] | [5] | [11] => Some(Sha256), // md5, sha1, sha256 WithRSA
            [12] => Some(Sha384),
            [13] => Some(Sha512),
            [14] => Some(Sha224),
            _ => None, // RSA-PSS (10) carries its hash in parameters
        };
    }
    if let Some(rest) = oid.strip_prefix(ECDSA) {
        return match rest {
            [1] => Some(Sha256), // ecdsa-with-SHA1
            [3, 1] => Some(Sha224),
            [3, 2] => Some(Sha256),
            [3, 3] => Some(Sha384),
            [3, 4] => Some(Sha512),
            _ => None,
        };
    }
    if let Some(rest) = oid.strip_prefix(NIST_SIG) {
        return match rest {
            [1] => Some(Sha224), // dsa-with-sha224
            [2] => Some(Sha256), // dsa-with-sha256
            _ => None,
        };
    }
    None
}

/// The `tls-server-end-point` channel binding data of a certificate.
pub fn end_point_hash(cert: &[u8]) -> Option<Vec<u8>> {
    let hash = end_point_hash_for(signature_algorithm(cert)?)?;
    Some(match hash {
        EndPointHash::Sha224 => Sha224::digest(cert).to_vec(),
        EndPointHash::Sha256 => Sha256::digest(cert).to_vec(),
        EndPointHash::Sha384 => Sha384::digest(cert).to_vec(),
        EndPointHash::Sha512 => Sha512::digest(cert).to_vec(),
    })
}

/// A client connection's byte stream.
#[derive(Debug)]
pub enum Stream {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ServerConnection, TcpStream>>),
}

impl Stream {
    /// A TLS stream over `sock` after the server side of the handshake.
    pub fn accept_tls(mut sock: TcpStream, config: Arc<ServerConfig>) -> io::Result<Self> {
        let mut conn = ServerConnection::new(config).map_err(io::Error::other)?;
        while conn.is_handshaking() {
            let (read, written) = conn.complete_io(&mut sock)?;
            if read == 0 && written == 0 && conn.is_handshaking() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
        Ok(Self::Tls(Box::new(StreamOwned::new(conn, sock))))
    }

    /// Whether the stream is TLS.
    pub fn is_tls(&self) -> bool {
        matches!(self, Self::Tls(_))
    }

    /// The TLS session's parameters (`None` for plaintext).
    pub fn ssl_info(&self) -> Option<SslInfo> {
        let Self::Tls(s) = self else {
            return None;
        };
        let version = match s.conn.protocol_version()? {
            rustls::ProtocolVersion::TLSv1_2 => "TLSv1.2".to_owned(),
            rustls::ProtocolVersion::TLSv1_3 => "TLSv1.3".to_owned(),
            v => format!("{v:?}"),
        };
        let cipher = s.conn.negotiated_cipher_suite()?.suite();
        // rustls names the TLS 1.3 suites TLS13_*; IANA (and
        // PostgreSQL with OpenSSL) TLS_*.
        let name = cipher.as_str().unwrap_or("unknown");
        let cipher = match name.strip_prefix("TLS13_") {
            Some(rest) => format!("TLS_{rest}"),
            None => name.to_owned(),
        };
        let bits = if cipher.contains("AES_128") { 128 } else { 256 };
        Some(SslInfo {
            version,
            cipher,
            bits,
        })
    }

    /// Bounds each read (`None`: no bound); a read that runs out fails
    /// with WouldBlock or TimedOut and can be tried again.
    pub fn set_read_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.set_read_timeout(d),
            Self::Tls(s) => s.sock.set_read_timeout(d),
        }
    }

    /// Ends a TLS session with close_notify (nothing for plaintext).
    pub fn close(&mut self) {
        if let Self::Tls(s) = self {
            s.conn.send_close_notify();
            let _ = s.conn.complete_io(&mut s.sock);
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => match s.read(buf) {
                // A peer closing the socket without close_notify ends the
                // connection like a plaintext close would.
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
                r => r,
            },
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// A self-signed certificate and its key in `dir` (key mode `mode`).
    fn write_files(dir: &Path, mode: u32) {
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["localhost".to_owned()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        std::fs::write(dir.join("server.crt"), cert.pem()).unwrap();
        let key_path = dir.join("server.key");
        std::fs::write(&key_path, key.serialize_pem()).unwrap();
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn on() -> Config {
        Config {
            ssl: true,
            ..Config::default()
        }
    }

    #[test]
    fn loads_only_with_ssl_on() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path(), &Config::default()).unwrap().is_none());
        assert!(matches!(
            load(dir.path(), &on()),
            Err(TlsError::Read { .. })
        ));
        write_files(dir.path(), 0o600);
        assert!(load(dir.path(), &on()).unwrap().is_some());
        let tls13 = Config {
            ssl_min_protocol_version: TlsVersion::Tls13,
            ..on()
        };
        assert!(load(dir.path(), &tls13).unwrap().is_some());
    }

    #[test]
    fn refuses_bad_files() {
        let dir = tempfile::tempdir().unwrap();
        write_files(dir.path(), 0o640);
        let e = load(dir.path(), &on()).unwrap_err();
        assert!(matches!(e, TlsError::KeyAccess { mode: 0o640, .. }), "{e}");
        assert!(e.to_string().contains("chmod 600"), "{e}");

        write_files(dir.path(), 0o600);
        std::fs::write(dir.path().join("server.crt"), "not a certificate\n").unwrap();
        assert!(matches!(
            load(dir.path(), &on()),
            Err(TlsError::NoCertificate(_))
        ));

        write_files(dir.path(), 0o600);
        std::fs::write(dir.path().join("server.key"), "").unwrap();
        assert!(matches!(load(dir.path(), &on()), Err(TlsError::Pem { .. })));

        // A key that does not match the certificate.
        write_files(dir.path(), 0o600);
        let cert = std::fs::read(dir.path().join("server.crt")).unwrap();
        write_files(dir.path(), 0o600);
        std::fs::write(dir.path().join("server.crt"), cert).unwrap();
        assert!(matches!(load(dir.path(), &on()), Err(TlsError::Config(_))));
    }

    /// A self-signed certificate's DER for a key of `alg`.
    fn cert_der(alg: &'static rcgen::SignatureAlgorithm) -> Vec<u8> {
        let key = rcgen::KeyPair::generate_for(alg).unwrap();
        rcgen::CertificateParams::new(vec!["localhost".to_owned()])
            .unwrap()
            .self_signed(&key)
            .unwrap()
            .der()
            .to_vec()
    }

    #[test]
    fn end_point_hash_follows_the_signature_algorithm() {
        let p256 = cert_der(&rcgen::PKCS_ECDSA_P256_SHA256);
        assert_eq!(
            end_point_hash(&p256).unwrap(),
            Sha256::digest(&p256).to_vec()
        );
        let p384 = cert_der(&rcgen::PKCS_ECDSA_P384_SHA384);
        assert_eq!(
            end_point_hash(&p384).unwrap(),
            Sha384::digest(&p384).to_vec()
        );
        let rsa = cert_der(&rcgen::PKCS_RSA_SHA256);
        assert_eq!(end_point_hash(&rsa).unwrap(), Sha256::digest(&rsa).to_vec());
        // EdDSA names no hash: no channel binding.
        assert_eq!(end_point_hash(&cert_der(&rcgen::PKCS_ED25519)), None);
        assert_eq!(end_point_hash(b"\x30\x03\x02\x01"), None);
        assert_eq!(end_point_hash(b""), None);
    }

    #[test]
    fn end_point_hash_table() {
        use EndPointHash::*;
        let rsa = |x: u8| [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, x];
        // MD5 and SHA-1 are replaced by SHA-256 (RFC 5929 4.1).
        assert_eq!(end_point_hash_for(&rsa(4)), Some(Sha256));
        assert_eq!(end_point_hash_for(&rsa(5)), Some(Sha256));
        assert_eq!(end_point_hash_for(&rsa(12)), Some(Sha384));
        assert_eq!(end_point_hash_for(&rsa(13)), Some(Sha512));
        assert_eq!(end_point_hash_for(&rsa(14)), Some(Sha224));
        assert_eq!(end_point_hash_for(&rsa(10)), None); // RSA-PSS
        let ecdsa_sha1 = [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x01];
        assert_eq!(end_point_hash_for(&ecdsa_sha1), Some(Sha256));
        let ecdsa_sha512 = [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x04];
        assert_eq!(end_point_hash_for(&ecdsa_sha512), Some(Sha512));
        assert_eq!(end_point_hash_for(&[0x2b, 0x65, 0x70]), None); // Ed25519
    }

    #[test]
    fn der_lengths() {
        // Long-form length (0x81 0x80: 128 bytes).
        let mut long = vec![0x04, 0x81, 0x80];
        long.extend([7u8; 128]);
        long.push(0xff);
        let (tag, body, rest) = der_element(&long).unwrap();
        assert_eq!((tag, body.len(), rest), (0x04, 128, &[0xff][..]));
        // Truncated contents and a zero-length long form.
        assert!(der_element(&[0x04, 0x05, 1, 2]).is_none());
        assert!(der_element(&[0x04, 0x80]).is_none());
    }
}
