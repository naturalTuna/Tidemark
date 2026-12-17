//! Shared settings for integration tests.

// Each test binary includes this module and uses only part of it.
#![allow(dead_code)]

use std::sync::OnceLock;
use std::time::Duration;

/// How long a test waits for a condition (a server to start, a log line,
/// a promotion) before it fails. Long on purpose: a stalled machine
/// (timer wake-ups minutes late have been seen on VMs) should make a test
/// slow, not fail it. A passing test never waits this long.
pub const DEADLINE: Duration = Duration::from_secs(120);

/// The environment variable that multiplies the product's time settings
/// in the tests (see `scaled`).
pub const TIME_SCALE_VAR: &str = "TIDEMARK_TEST_TIME_SCALE";

/// The factor from `TIDEMARK_TEST_TIME_SCALE`: a whole number, at least
/// 1, and 1 when the variable is not set.
pub fn time_scale() -> u32 {
    static SCALE: OnceLock<u32> = OnceLock::new();
    *SCALE.get_or_init(|| match std::env::var(TIME_SCALE_VAR) {
        Err(_) => 1,
        Ok(v) => v
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|&n| n >= 1)
            .unwrap_or_else(|| panic!("{TIME_SCALE_VAR} must be a whole number >= 1, not {v:?}")),
    })
}

/// A time the product acts on (a lease, a timeout) or one derived from
/// it (a sleep meant to outlast it, a lower bound on when something
/// happens), multiplied by the time scale. Tests that check behavior
/// driven by real time (a lease running out, a standby given up on) fail
/// when the machine stalls for longer than such a time; on a slow machine
/// a larger scale makes that less likely, at the cost of slower tests.
/// Times that only set how often something happens (checkpoint_timeout)
/// are not scaled: longer ones would make the tests slower, not sturdier.
pub fn scaled(d: Duration) -> Duration {
    d * time_scale()
}

/// A `name=<n>ms` setting with the scaled time.
pub fn setting(name: &str, d: Duration) -> String {
    format!("{name}={}ms", scaled(d).as_millis())
}

/// Writes a server certificate for `localhost` and 127.0.0.1, signed by a
/// fresh test CA, and its key (mode 0600) as `server.crt` and
/// `server.key` in `dir`; returns the CA certificate in PEM.
pub fn write_tls_files(dir: &std::path::Path) -> String {
    use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair};
    use std::os::unix::fs::PermissionsExt;
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "tidemark test CA");
    let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().unwrap()).unwrap();
    let key = KeyPair::generate().unwrap();
    let params =
        CertificateParams::new(vec!["localhost".to_owned(), "127.0.0.1".to_owned()]).unwrap();
    let cert = params.signed_by(&key, &ca).unwrap();
    std::fs::write(dir.join("server.crt"), cert.pem()).unwrap();
    let key_path = dir.join("server.key");
    std::fs::write(&key_path, key.serialize_pem()).unwrap();
    std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    ca.pem()
}

/// A rustls client configuration that trusts the CA in `ca_pem`, with
/// `versions` (empty: rustls' defaults).
pub fn tls_client_config(
    ca_pem: &str,
    versions: &[&'static rustls::SupportedProtocolVersion],
) -> std::sync::Arc<rustls::ClientConfig> {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;
    let mut roots = rustls::RootCertStore::empty();
    for c in CertificateDer::pem_slice_iter(ca_pem.as_bytes()) {
        roots.add(c.unwrap()).unwrap();
    }
    let builder = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ));
    let builder = if versions.is_empty() {
        builder.with_safe_default_protocol_versions()
    } else {
        builder.with_protocol_versions(versions)
    };
    std::sync::Arc::new(
        builder
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

mod port;

/// A loopback port for a test server (see `port`).
pub fn free_port() -> u16 {
    port::free_port()
}
