//! How two runners know each other in QUIC's handshake: each makes a key for
//! the peer, the backend passes its digest on with the offer or the answer, and
//! each takes a connection only from the key it was told.
//!
//! The keys are raw public keys (RFC 7250), as iroh's: there is no certificate,
//! no name and no authority, which would say nothing the digest does not.

use std::sync::Arc;

use aws_lc_rs::{digest, rand, signature};
use noq::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::client::AlwaysResolvesClientRawPublicKeys;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls13_signature_with_raw_key};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, SubjectPublicKeyInfoDer, UnixTime};
use rustls::server::AlwaysResolvesServerRawPublicKeys;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::sign::CertifiedKey;
use rustls::version::TLS13;
use rustls::{CertificateError, DigitallySignedStruct, DistinguishedName, Error, PeerIncompatible, SignatureScheme};

/// The protocol the handshake names, which no other use of QUIC takes for its
/// own.
const PROTOCOL: &[u8] = b"jush-pair";

/// This runner's key for one peer.
pub(super) struct Key {
    certified: Arc<CertifiedKey>,
    digest: String,
}

/// The SHA-256 digest, in hex, of a public key as the handshake carries it.
fn digest(key: &[u8]) -> String {
    digest::digest(&digest::SHA256, key)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Key {
    pub(super) fn new() -> Self {
        let pkcs8 = signature::Ed25519KeyPair::generate_pkcs8(&rand::SystemRandom::new())
            .expect("the system gives random bytes");
        let key = rustls::crypto::aws_lc_rs::sign::any_eddsa_type(&PrivatePkcs8KeyDer::from(pkcs8.as_ref()))
            .expect("a key just made is read back");
        let public = key.public_key().expect("an Ed25519 key has its public key").to_vec();
        let digest = digest(&public);
        Self {
            certified: Arc::new(CertifiedKey::new(vec![CertificateDer::from(public)], key)),
            digest,
        }
    }

    /// What the other runner is told to know this one by.
    pub(super) fn digest(&self) -> &str {
        &self.digest
    }

    /// The handshake of the runner that offered, with the runner whose key has
    /// the digest `other`.
    pub(super) fn client(&self, other: &str) -> QuicClientConfig {
        let told = Told::new(other);
        let mut config = rustls::ClientConfig::builder_with_provider(told.provider.clone())
            .with_protocol_versions(&[&TLS13])
            .expect("the provider speaks TLS 1.3")
            .dangerous()
            .with_custom_certificate_verifier(told)
            .with_client_cert_resolver(Arc::new(AlwaysResolvesClientRawPublicKeys::new(self.certified.clone())));
        config.alpn_protocols = vec![PROTOCOL.to_vec()];
        config.try_into().expect("the provider has QUIC's first cipher suite")
    }

    /// The handshake of the runner that answered, with the runner whose key has
    /// the digest `other`.
    pub(super) fn server(&self, other: &str) -> QuicServerConfig {
        let told = Told::new(other);
        let mut config = rustls::ServerConfig::builder_with_provider(told.provider.clone())
            .with_protocol_versions(&[&TLS13])
            .expect("the provider speaks TLS 1.3")
            .with_client_cert_verifier(told)
            .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(self.certified.clone())));
        config.alpn_protocols = vec![PROTOCOL.to_vec()];
        config.try_into().expect("the provider has QUIC's first cipher suite")
    }
}

/// Takes the one key whose digest the backend told, and nothing else.
#[derive(Debug)]
struct Told {
    digest: String,
    provider: Arc<CryptoProvider>,
}

impl Told {
    fn new(digest: &str) -> Arc<Self> {
        Arc::new(Self {
            digest: digest.to_owned(),
            provider: Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
        })
    }

    fn check(&self, key: &CertificateDer<'_>) -> Result<(), Error> {
        if digest(key) == self.digest {
            Ok(())
        } else {
            Err(CertificateError::UnknownIssuer.into())
        }
    }

    /// Whether the other runner holds the key it showed.
    fn holds(
        &self,
        message: &[u8],
        key: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature_with_raw_key(
            message,
            &SubjectPublicKeyInfoDer::from(key.as_ref()),
            signed,
            &self.provider.signature_verification_algorithms,
        )
    }
}

/// QUIC has no TLS 1.2.
fn no_tls12() -> Result<HandshakeSignatureValid, Error> {
    Err(PeerIncompatible::Tls12NotOffered.into())
}

impl ServerCertVerifier for Told {
    fn verify_server_cert(
        &self,
        key: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.check(key).map(|()| ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _key: &CertificateDer<'_>,
        _signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        no_tls12()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        key: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.holds(message, key, signed)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

impl ClientCertVerifier for Told {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        key: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.check(key).map(|()| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _key: &CertificateDer<'_>,
        _signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        no_tls12()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        key: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.holds(message, key, signed)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}
