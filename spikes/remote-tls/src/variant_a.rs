//! In variant A, the hub runs a local CA. It issues the server certificate for
//! the endpoint and a short-lived client certificate for each device. Both peers
//! use the standard webpki verifiers with that CA as the sole trust root.
//!
//! The CA issues no certificate revocation lists. The hub checks its own list of
//! revoked device keys alongside the certificate chain. Certificates expire after
//! a few days and are renewed over a connection that is still valid.

use std::collections::HashSet;
use std::sync::{Arc, RwLock};

use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose,
};
use rustls::RootCertStore;
use rustls::client::danger::HandshakeSignatureValid;
use rustls::pki_types::{CertificateDer, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, Error, SignatureScheme};

use crate::identity::{Identity, Pin};

/// The hub’s certificate authority.
pub struct Authority {
    key: KeyPair,
    cert: rcgen::Certificate,
}

impl Authority {
    pub fn new() -> Self {
        let key = KeyPair::generate().expect("key generation");
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("Parameter");
        params
            .distinguished_name
            .push(DnType::CommonName, "Lumon test hub CA");
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let cert = params.self_signed(&key).expect("CA");
        Self { key, cert }
    }

    pub fn root(&self) -> CertificateDer<'static> {
        self.cert.der().clone()
    }

    /// Root key pin for the invitation.
    pub fn pin(&self) -> Pin {
        Pin::of_spki(&self.key.public_key_der())
    }

    /// Server certificate for the endpoint, such as the host name or LAN IP address.
    pub fn issue_server(&self, names: &[&str]) -> Identity {
        let key = KeyPair::generate().expect("key generation");
        let mut params = CertificateParams::new(
            names
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>(),
        )
        .expect("certificate names");
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let cert = params
            .signed_by(&key, &self.cert, &self.key)
            .expect("server certificate");
        Identity {
            cert: cert.der().clone(),
            key,
        }
    }

    /// Issue a device certificate from the runner's request. The private key stays on the runner.
    /// Treat malformed requests as ordinary network input errors.
    pub fn issue_device(
        &self,
        csr_der: &[u8],
        device: &str,
        days: i64,
    ) -> Result<CertificateDer<'static>, String> {
        let csr = rustls::pki_types::CertificateSigningRequestDer::from(csr_der.to_vec());
        let mut request = CertificateSigningRequestParams::from_der(&csr)
            .map_err(|error| format!("Certificate request: {error}"))?;
        // The hub chooses the certificate contents independently of the request.
        request.params = CertificateParams::new(Vec::<String>::new()).expect("Parameter");
        request
            .params
            .distinguished_name
            .push(DnType::CommonName, device);
        request.params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        // Use a negative lifetime to create an expired certificate for tests.
        let now = time_now();
        let not_after = now + time::Duration::days(days);
        request.params.not_before = now.min(not_after - time::Duration::days(1));
        request.params.not_after = not_after;
        request
            .signed_by(&self.cert, &self.key)
            .map(|cert| cert.der().clone())
            .map_err(|error| format!("Device certificate: {error}"))
    }
}

impl Default for Authority {
    fn default() -> Self {
        Self::new()
    }
}

fn time_now() -> time::OffsetDateTime {
    time::OffsetDateTime::now_utc()
}

/// The runner signs a request with its locally generated key.
pub fn device_request() -> (KeyPair, Vec<u8>) {
    let key = KeyPair::generate().expect("key generation");
    let params = CertificateParams::new(Vec::<String>::new()).expect("Parameter");
    let csr = params.serialize_request(&key).expect("certificate request");
    (key, csr.der().to_vec())
}

/// Verify the chain against the CA and check the device key for revocation.
#[derive(Debug)]
pub struct DeviceCheck {
    chain: Arc<dyn ClientCertVerifier>,
    revoked: RwLock<HashSet<Pin>>,
}

impl DeviceCheck {
    pub fn new(authority: &Authority) -> Self {
        let mut roots = RootCertStore::empty();
        roots.add(authority.root()).expect("root certificate");
        let chain = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), crate::provider())
            .build()
            .expect("Verifier");
        Self {
            chain,
            revoked: RwLock::new(HashSet::new()),
        }
    }

    pub fn revoke(&self, pin: Pin) {
        self.revoked.write().unwrap().insert(pin);
    }
}

impl ClientCertVerifier for DeviceCheck {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        self.chain.root_hint_subjects()
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        let verified = self
            .chain
            .verify_client_cert(end_entity, intermediates, now)?;
        match Pin::of_cert(end_entity) {
            Some(pin) if !self.revoked.read().unwrap().contains(&pin) => Ok(verified),
            _ => Err(Error::InvalidCertificate(rustls::CertificateError::Revoked)),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.chain.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.chain.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.chain.supported_verify_schemes()
    }
}

pub fn hub_config(server: &Identity, devices: Arc<DeviceCheck>) -> Arc<rustls::ServerConfig> {
    let mut config = rustls::ServerConfig::builder_with_provider(crate::provider())
        .with_protocol_versions(crate::VERSIONS)
        .expect("TLS 1.3")
        .with_client_cert_verifier(devices)
        .with_single_cert(vec![server.cert.clone()], server.private_key())
        .expect("server certificate");
    crate::harden_server(&mut config);
    Arc::new(config)
}

pub fn hub_bootstrap_config(server: &Identity) -> Arc<rustls::ServerConfig> {
    let mut config = rustls::ServerConfig::builder_with_provider(crate::provider())
        .with_protocol_versions(crate::VERSIONS)
        .expect("TLS 1.3")
        .with_no_client_auth()
        .with_single_cert(vec![server.cert.clone()], server.private_key())
        .expect("server certificate");
    crate::harden_server(&mut config);
    Arc::new(config)
}

/// The runner verifies the hub’s certificate chain and name against the CA in the invitation.
pub fn runner_config(
    root: CertificateDer<'static>,
    device: Option<(CertificateDer<'static>, &KeyPair)>,
) -> Arc<rustls::ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.add(root).expect("root certificate");
    let builder = rustls::ClientConfig::builder_with_provider(crate::provider())
        .with_protocol_versions(crate::VERSIONS)
        .expect("TLS 1.3")
        .with_root_certificates(roots);
    let mut config = match device {
        Some((cert, key)) => builder
            .with_client_auth_cert(
                vec![cert],
                rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
            )
            .expect("device certificate"),
        None => builder.with_no_client_auth(),
    };
    crate::harden_client(&mut config);
    Arc::new(config)
}
