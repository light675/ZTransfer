// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use crate::error::{CoreError, Result};
use crate::protocol::TransferDirection;
use hmac::{Hmac, Mac};
use rcgen::{CertificateParams, DistinguishedName, KeyPair, PKCS_ED25519};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName as RustlsDn, Error as TlsError};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

fn ring_provider() -> Arc<CryptoProvider> {
    static PROVIDER: OnceLock<Arc<CryptoProvider>> = OnceLock::new();
    #[allow(deprecated)]
    PROVIDER
        .get_or_init(|| Arc::new(rustls::crypto::ring::default_provider()))
        .clone()
}

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// SHA-256 fingerprint of an X.509 certificate in DER form (64 lowercase hex chars).
pub fn cert_fingerprint_sha256(cert_der: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(cert_der);
    hex::encode(hasher.finalize())
}

/// Persistent local device Ed25519 identity + self-signed X.509 certificate.
#[derive(Clone)]
pub struct DeviceIdentity {
    pub cert_der: Vec<u8>,
    pub key_pkcs8_der: Vec<u8>,
    pub fingerprint: String,
    pub display_name: String,
}

#[derive(Serialize, Deserialize)]
struct StoredIdentity {
    version: u8,
    display_name: String,
    cert_der_hex: String,
    key_pkcs8_der_hex: String,
}

impl DeviceIdentity {
    pub fn generate(display_name: impl Into<String>) -> Result<Self> {
        let display_name = display_name.into();
        let key_pair = KeyPair::generate_for(&PKCS_ED25519)
            .map_err(|e| CoreError::Crypto(format!("failed to generate Ed25519 keypair: {e}")))?;

        let mut params = CertificateParams::new(vec!["ztransfer.local".to_string()])
            .map_err(|e| CoreError::Crypto(format!("failed to build cert params: {e}")))?;
        let mut dn = DistinguishedName::new();
        dn.push(rcgen::DnType::CommonName, "ZTransfer Peer");
        params.distinguished_name = dn;
        params.is_ca = rcgen::IsCa::NoCa;

        let cert = params
            .self_signed(&key_pair)
            .map_err(|e| CoreError::Crypto(format!("failed to self-sign cert: {e}")))?;

        let cert_der = cert.der().to_vec();
        let key_pkcs8_der = key_pair.serialize_der();
        let fingerprint = cert_fingerprint_sha256(&cert_der);

        Ok(Self {
            cert_der,
            key_pkcs8_der,
            fingerprint,
            display_name,
        })
    }

    pub fn save_to_file(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let stored = StoredIdentity {
            version: 1,
            display_name: self.display_name.clone(),
            cert_der_hex: hex::encode(&self.cert_der),
            key_pkcs8_der_hex: hex::encode(&self.key_pkcs8_der),
        };
        let bytes = serde_json::to_vec_pretty(&stored)?;
        std::fs::write(path, bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn load_from_file(path: &Path) -> Result<Self> {
        let raw = std::fs::read(path)?;
        let stored: StoredIdentity = serde_json::from_slice(&raw)?;
        let cert_der = hex::decode(&stored.cert_der_hex)
            .map_err(|e| CoreError::Crypto(format!("invalid cert hex: {e}")))?;
        let key_pkcs8_der = hex::decode(&stored.key_pkcs8_der_hex)
            .map_err(|e| CoreError::Crypto(format!("invalid key hex: {e}")))?;
        let fingerprint = cert_fingerprint_sha256(&cert_der);
        Ok(Self {
            cert_der,
            key_pkcs8_der,
            fingerprint,
            display_name: stored.display_name,
        })
    }

    pub fn load_or_generate(path: &Path, display_name: impl Into<String>) -> Result<Self> {
        if path.exists() {
            Self::load_from_file(path)
        } else {
            let id = Self::generate(display_name)?;
            id.save_to_file(path)?;
            Ok(id)
        }
    }

    fn cert_chain(&self) -> Vec<CertificateDer<'static>> {
        vec![CertificateDer::from(self.cert_der.clone())]
    }

    fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_pkcs8_der.clone()))
    }
}

/// Derive a shared 32-byte session secret from an authenticated pairing exchange.
pub fn derive_session_secret(
    pairing_nonce: &str,
    session_id: &str,
    fp_a: &str,
    fp_b: &str,
) -> [u8; 32] {
    let (first, second) = if fp_a <= fp_b {
        (fp_a, fp_b)
    } else {
        (fp_b, fp_a)
    };
    let mut hasher = Sha256::new();
    hasher.update(b"ztransfer-session-secret-v1\0");
    hasher.update(pairing_nonce.as_bytes());
    hasher.update(b"\0");
    hasher.update(session_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(first.as_bytes());
    hasher.update(b"\0");
    hasher.update(second.as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Issue a scoped, expiring HMAC-SHA256 transfer authorization token.
pub fn issue_transfer_token(
    session_secret: &[u8; 32],
    transfer_id: &str,
    sender_fp: &str,
    receiver_fp: &str,
    direction: TransferDirection,
    expires_at_unix: i64,
) -> String {
    let mac_hex = compute_token_mac(
        session_secret,
        transfer_id,
        sender_fp,
        receiver_fp,
        direction,
        expires_at_unix,
    );
    format!("v1.{expires_at_unix}.{mac_hex}")
}

/// Verify a transfer authorization token against session secret, transfer scope, and clock.
pub fn verify_transfer_token(
    session_secret: &[u8; 32],
    token: &str,
    transfer_id: &str,
    sender_fp: &str,
    receiver_fp: &str,
    direction: TransferDirection,
    now_unix: i64,
) -> Result<()> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 || parts[0] != "v1" {
        return Err(CoreError::AuthInvalidOrExpired(
            "malformed transfer auth token".into(),
        ));
    }
    let expires_at_unix: i64 = parts[1].parse().map_err(|_| {
        CoreError::AuthInvalidOrExpired("invalid token expiration timestamp".into())
    })?;
    if now_unix > expires_at_unix {
        return Err(CoreError::AuthInvalidOrExpired(
            "transfer authorization token expired".into(),
        ));
    }
    let expected = compute_token_mac(
        session_secret,
        transfer_id,
        sender_fp,
        receiver_fp,
        direction,
        expires_at_unix,
    );
    let provided = parts[2];
    if expected.len() != provided.len()
        || !bool::from(expected.as_bytes().ct_eq(provided.as_bytes()))
    {
        return Err(CoreError::AuthInvalidOrExpired(
            "transfer authorization signature mismatch".into(),
        ));
    }
    Ok(())
}

fn compute_token_mac(
    session_secret: &[u8; 32],
    transfer_id: &str,
    sender_fp: &str,
    receiver_fp: &str,
    direction: TransferDirection,
    expires_at_unix: i64,
) -> String {
    let mut mac = HmacSha256::new_from_slice(session_secret).expect("HMAC accepts 32-byte key");
    mac.update(b"ztransfer-token-v1\0");
    mac.update(transfer_id.as_bytes());
    mac.update(b"\0");
    mac.update(sender_fp.as_bytes());
    mac.update(b"\0");
    mac.update(receiver_fp.as_bytes());
    mac.update(b"\0");
    mac.update(direction.as_str().as_bytes());
    mac.update(b"\0");
    mac.update(expires_at_unix.to_le_bytes().as_slice());
    hex::encode(mac.finalize().into_bytes())
}

/// Custom server certificate verifier enforcing strict SHA-256 certificate pinning
/// AND cryptographic TLS handshake signature verification.
#[derive(Debug)]
struct PinnedServerCertVerifier {
    expected_fingerprint: String,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, TlsError> {
        let actual = cert_fingerprint_sha256(end_entity.as_ref());
        if actual.len() == self.expected_fingerprint.len()
            && bool::from(
                actual
                    .as_bytes()
                    .ct_eq(self.expected_fingerprint.as_bytes()),
            )
        {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(TlsError::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Custom client certificate verifier requiring mTLS client certificate whose
/// SHA-256 fingerprint is in the authorized paired-peer set.
#[derive(Debug)]
struct PinnedClientCertVerifier {
    allowed_fingerprints: HashSet<String>,
    provider: Arc<CryptoProvider>,
}

impl ClientCertVerifier for PinnedClientCertVerifier {
    fn root_hint_subjects(&self) -> &[RustlsDn] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, TlsError> {
        let actual = cert_fingerprint_sha256(end_entity.as_ref());
        let matched = self.allowed_fingerprints.iter().any(|fp| {
            fp.len() == actual.len() && bool::from(fp.as_bytes().ct_eq(actual.as_bytes()))
        });
        if matched {
            Ok(ClientCertVerified::assertion())
        } else {
            Err(TlsError::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }
}

/// Custom client certificate verifier that STILL enforces TLS 1.3 cryptographic
/// signature verification on every client certificate (proving key possession),
/// while allowing the HTTP layer to restrict unpaired peers strictly to `/api/v1/pair/*`
/// and enforce paired-peer authorization dynamically from `StateStore` without restarting
/// the listener.
#[derive(Debug)]
struct DynamicClientCertVerifier {
    provider: Arc<CryptoProvider>,
}

impl ClientCertVerifier for DynamicClientCertVerifier {
    fn root_hint_subjects(&self) -> &[RustlsDn] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, TlsError> {
        if end_entity.as_ref().is_empty() {
            return Err(TlsError::InvalidCertificate(
                rustls::CertificateError::BadEncoding,
            ));
        }
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }
}

/// Server certificate verifier used EXCLUSIVELY during the initial 6-digit PIN SPAKE2
/// pairing handshake before the peer's certificate fingerprint is known.
/// It ALWAYS verifies the TLS 1.3 handshake signature (proving the server holds the
/// private key for the presented cert) and records the exact SHA-256 fingerprint so the
/// SPAKE2 confirmation MAC cryptographically binds it (defeating MITM cert substitution).
#[derive(Debug)]
struct PairingServerCertVerifier {
    observed_fingerprint: Arc<std::sync::Mutex<Option<String>>>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PairingServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, TlsError> {
        if end_entity.as_ref().is_empty() {
            return Err(TlsError::InvalidCertificate(
                rustls::CertificateError::BadEncoding,
            ));
        }
        let fp = cert_fingerprint_sha256(end_entity.as_ref());
        *self.observed_fingerprint.lock().expect("fp mutex poisoned") = Some(fp);
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Build a strict mTLS `rustls::ServerConfig` that only accepts paired client fingerprints.
pub fn build_mtls_server_config(
    identity: &DeviceIdentity,
    allowed_client_fingerprints: impl IntoIterator<Item = String>,
) -> Result<Arc<rustls::ServerConfig>> {
    let provider = ring_provider();
    let allowed: HashSet<String> = allowed_client_fingerprints.into_iter().collect();
    if allowed.is_empty() {
        return Err(CoreError::AuthInvalidOrExpired(
            "server requires at least one paired peer fingerprint".into(),
        ));
    }
    let verifier = Arc::new(PinnedClientCertVerifier {
        allowed_fingerprints: allowed,
        provider: provider.clone(),
    });
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| CoreError::Crypto(format!("TLS 1.3 protocol version error: {e}")))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(identity.cert_chain(), identity.private_key())
        .map_err(|e| CoreError::Crypto(format!("server TLS cert config error: {e}")))?;
    Ok(Arc::new(config))
}

/// Build a dynamic mTLS 1.3 `rustls::ServerConfig` that requires every client to present
/// a cryptographically verified Ed25519 certificate; paired-peer authorization is enforced
/// per-request against live `StateStore` so 6-digit PIN pairing works without server restart.
pub fn build_dynamic_mtls_server_config(
    identity: &DeviceIdentity,
) -> Result<Arc<rustls::ServerConfig>> {
    let provider = ring_provider();
    let verifier = Arc::new(DynamicClientCertVerifier {
        provider: provider.clone(),
    });
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| CoreError::Crypto(format!("TLS 1.3 protocol version error: {e}")))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(identity.cert_chain(), identity.private_key())
        .map_err(|e| CoreError::Crypto(format!("server TLS cert config error: {e}")))?;
    Ok(Arc::new(config))
}

pub type ObservedFingerprintSlot = Arc<std::sync::Mutex<Option<String>>>;

/// Build a TLS 1.3 client config exclusively for the SPAKE2 6-digit PIN pairing exchange.
/// Returns `(ClientConfig, observed_server_fingerprint_slot)`.
pub fn build_pairing_tls_client_config(
    identity: &DeviceIdentity,
) -> Result<(Arc<rustls::ClientConfig>, ObservedFingerprintSlot)> {
    let provider = ring_provider();
    let observed = Arc::new(std::sync::Mutex::new(None));
    let verifier = Arc::new(PairingServerCertVerifier {
        observed_fingerprint: observed.clone(),
        provider: provider.clone(),
    });
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| CoreError::Crypto(format!("TLS 1.3 protocol version error: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(identity.cert_chain(), identity.private_key())
        .map_err(|e| CoreError::Crypto(format!("client pairing TLS cert config error: {e}")))?;
    Ok((Arc::new(config), observed))
}

/// Build a strict mTLS `rustls::ClientConfig` pinned to the expected server fingerprint.
pub fn build_mtls_client_config(
    identity: &DeviceIdentity,
    expected_server_fingerprint: String,
) -> Result<Arc<rustls::ClientConfig>> {
    let provider = ring_provider();
    let verifier = Arc::new(PinnedServerCertVerifier {
        expected_fingerprint: expected_server_fingerprint,
        provider: provider.clone(),
    });
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| CoreError::Crypto(format!("TLS 1.3 protocol version error: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(identity.cert_chain(), identity.private_key())
        .map_err(|e| CoreError::Crypto(format!("client TLS cert config error: {e}")))?;
    Ok(Arc::new(config))
}
