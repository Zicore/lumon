//! Variant B uses self-signed certificates and public key pins.
//!
//! A matching pin alone cannot prove possession of a private key. Both verifiers
//! therefore check the TLS 1.3 handshake signature with the pinned public key.
//! The hub's device table determines approval and expiry. The dates on a self-signed
//! certificate play no role.

use std::collections::HashSet;
use std::sync::{Arc, RwLock};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, Error, SignatureScheme};

use crate::identity::{Identity, Pin};

fn check_tls13(
    message: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
    algorithms: &WebPkiSupportedAlgorithms,
) -> Result<HandshakeSignatureValid, Error> {
    rustls::crypto::verify_tls13_signature(message, cert, dss, algorithms)
}

/// The runner requires the exact pinned hub key.
#[derive(Debug)]
pub struct PinnedServer {
    pin: Pin,
    algorithms: WebPkiSupportedAlgorithms,
}

impl PinnedServer {
    pub fn new(pin: Pin, provider: &CryptoProvider) -> Self {
        Self {
            pin,
            algorithms: provider.signature_verification_algorithms,
        }
    }
}

impl ServerCertVerifier for PinnedServer {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        // Expect a single self-signed certificate without intermediates.
        if !intermediates.is_empty() || Pin::of_cert(end_entity) != Some(self.pin) {
            return Err(Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        // Only TLS 1.3 is allowed.
        Err(Error::General("TLS 1.2".to_string()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        check_tls13(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// Revocation removes the device pin from the hub. New connections fail immediately.
#[derive(Debug)]
pub struct PinnedClients {
    allowed: RwLock<HashSet<Pin>>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl PinnedClients {
    pub fn new(provider: &CryptoProvider) -> Self {
        Self {
            allowed: RwLock::new(HashSet::new()),
            algorithms: provider.signature_verification_algorithms,
        }
    }

    pub fn allow(&self, pin: Pin) {
        self.allowed.write().unwrap().insert(pin);
    }

    pub fn revoke(&self, pin: &Pin) {
        self.allowed.write().unwrap().remove(pin);
    }
}

impl ClientCertVerifier for PinnedClients {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        let allowed = Pin::of_cert(end_entity).is_some_and(|pin| {
            intermediates.is_empty() && self.allowed.read().unwrap().contains(&pin)
        });
        if !allowed {
            return Err(Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        // Only TLS 1.3 is allowed.
        Err(Error::General("TLS 1.2".to_string()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        check_tls13(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// Require an approved device on the hub.
pub fn hub_config(hub: &Identity, clients: Arc<PinnedClients>) -> Arc<rustls::ServerConfig> {
    let mut config = rustls::ServerConfig::builder_with_provider(crate::provider())
        .with_protocol_versions(crate::VERSIONS)
        .expect("TLS 1.3")
        .with_client_cert_verifier(clients)
        .with_single_cert(vec![hub.cert.clone()], hub.private_key())
        .expect("hub certificate");
    crate::harden_server(&mut config);
    Arc::new(config)
}

/// The invitation endpoint accepts unknown devices without a client certificate.
/// Only the token and device pin travel over this connection. Telemetry is excluded.
pub fn hub_bootstrap_config(hub: &Identity) -> Arc<rustls::ServerConfig> {
    let mut config = rustls::ServerConfig::builder_with_provider(crate::provider())
        .with_protocol_versions(crate::VERSIONS)
        .expect("TLS 1.3")
        .with_no_client_auth()
        .with_single_cert(vec![hub.cert.clone()], hub.private_key())
        .expect("hub certificate");
    crate::harden_server(&mut config);
    Arc::new(config)
}

/// The runner checks the hub pin whether or not it has a device certificate.
pub fn runner_config(hub_pin: Pin, device: Option<&Identity>) -> Arc<rustls::ClientConfig> {
    let provider = crate::provider();
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(crate::VERSIONS)
        .expect("TLS 1.3")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedServer::new(hub_pin, &provider)));
    let mut config = match device {
        Some(device) => builder
            .with_client_auth_cert(vec![device.cert.clone()], device.private_key())
            .expect("device certificate"),
        None => builder.with_no_client_auth(),
    };
    crate::harden_client(&mut config);
    Arc::new(config)
}
