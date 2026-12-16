//! TLS on the client port (step 36): the server's rustls configuration
//! from `ssl_cert_file`/`ssl_key_file`, and the stream a connection reads
//! and writes through, plaintext or TLS.
//!
//! The handshake follows an SSLRequest answered with 'S', as in
//! PostgreSQL. rustls with the aws-lc-rs provider: TLS 1.2 and 1.3 with
//! rustls' default cipher suites.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};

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

/// The server's TLS configuration when `ssl = on` (`None` otherwise).
/// Relative file names are under `dir`.
pub fn load(dir: &Path, cfg: &Config) -> Result<Option<Arc<ServerConfig>>, TlsError> {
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
    if certs.is_empty() {
        return Err(TlsError::NoCertificate(cert_name));
    }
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
    Ok(Some(Arc::new(config)))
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
}
