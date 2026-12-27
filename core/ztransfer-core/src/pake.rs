// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! 6-digit PIN PAKE (SPAKE2 over Ed25519Group) bound to TLS 1.3 peer certificate fingerprints.
//! Prevents both offline dictionary attacks and active MITM certificate substitution
//! while keeping the user experience to typing a single 6-digit code.

use crate::crypto::now_unix_secs;
use crate::error::{CoreError, Result};
use hmac::{Hmac, Mac};
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

/// Default 6-digit pairing PIN lifetime (2 minutes).
pub const PAIRING_PIN_TTL_SECS: i64 = 120;

/// Maximum wrong 6-digit PIN attempts before session is permanently locked out.
pub const PAIRING_MAX_ATTEMPTS: u32 = 5;

pub(crate) const PAKE_ID_INITIATOR: &[u8] = b"ztransfer-pake-initiator-v2";
pub(crate) const PAKE_ID_RESPONDER: &[u8] = b"ztransfer-pake-responder-v2";

/// Generate a cryptographically random 6-digit numeric PIN (`"000000"`..`"999999"`).
pub fn generate_6_digit_pin() -> String {
    let n: u32 = rand::thread_rng().gen_range(0..1_000_000);
    format!("{n:06}")
}

/// Format `"482915"` as `"482 915"` for clear UI display.
pub fn format_pin(pin: &str) -> String {
    let digits = normalize_pin(pin);
    if digits.len() == 6 {
        format!("{} {}", &digits[..3], &digits[3..])
    } else {
        digits
    }
}

/// Strip spaces/hyphens and validate exact 6 ASCII digits.
pub fn normalize_pin(raw: &str) -> String {
    raw.chars().filter(|c| c.is_ascii_digit()).collect()
}

pub fn validate_pin(raw: &str) -> Result<String> {
    let digits = normalize_pin(raw);
    if digits.len() != 6 {
        return Err(CoreError::AuthInvalidOrExpired(
            "配对码必须为 6 位数字".into(),
        ));
    }
    Ok(digits)
}

/// Compute confirmation MAC binding SPAKE2 shared secret, session ID, both TLS cert
/// fingerprints, and both PAKE public messages.
pub(crate) fn compute_confirmation_mac(
    label: &[u8],
    shared_key: &[u8],
    session_id: &str,
    initiator_fp: &str,
    responder_fp: &str,
    msg_a: &[u8],
    msg_b: &[u8],
) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(shared_key).expect("HMAC accepts arbitrary key len");
    mac.update(label);
    mac.update(b"\0");
    mac.update(session_id.as_bytes());
    mac.update(b"\0");
    mac.update(initiator_fp.as_bytes());
    mac.update(b"\0");
    mac.update(responder_fp.as_bytes());
    mac.update(b"\0");
    mac.update(msg_a);
    mac.update(b"\0");
    mac.update(msg_b);
    let out = mac.finalize().into_bytes();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

/// Derive final 32-byte session secret from SPAKE2 shared key + verified peer fingerprints.
pub fn derive_pake_session_secret(
    shared_key: &[u8],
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
    hasher.update(b"ztransfer-pake-session-secret-v2\0");
    hasher.update(shared_key);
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

/// Preview shown in the receiver's pairing popup before entering the 6-digit PIN.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TransferPreview {
    pub summary: String,
    pub file_count: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairStartRequest {
    pub session_id: String,
    pub initiator_nickname: String,
    pub pake_msg_a_hex: String,
    pub expires_at_unix: i64,
    #[serde(default)]
    pub preview: TransferPreview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairSessionState {
    PendingUserPin,
    PinSubmitted,
    Completed,
    LockedOut,
    Expired,
    Rejected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairStartResponse {
    pub session_id: String,
    pub state: PairSessionState,
    pub responder_nickname: String,
    pub responder_fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairPollResponse {
    pub session_id: String,
    pub state: PairSessionState,
    pub responder_fingerprint: String,
    pub responder_nickname: String,
    pub pake_msg_b_hex: Option<String>,
    pub confirm_b_hex: Option<String>,
    pub attempts_remaining: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairFinishRequest {
    pub confirm_a_hex: String,
    /// Legacy requests lack this field and cannot grant long-term trust.
    #[serde(default)]
    pub trust_long_term: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairFinishResponse {
    pub session_id: String,
    pub state: PairSessionState,
    pub trusted_by_responder: bool,
}

/// Pending pairing request displayed to the receiver UI for 6-digit PIN entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingPairingView {
    pub session_id: String,
    pub initiator_nickname: String,
    pub initiator_fingerprint_short: String,
    pub preview: TransferPreview,
    pub expires_at_unix: i64,
    pub attempts_remaining: u32,
    pub state: PairSessionState,
}

/// Initiator-side SPAKE2 pairing state held in memory until handshake finishes.
pub struct InitiatorPakeSession {
    pub session_id: String,
    pub pin: String,
    pub initiator_fp: String,
    pub msg_a: Vec<u8>,
    state_a: Spake2<Ed25519Group>,
}

impl InitiatorPakeSession {
    pub fn start(
        session_id: String,
        initiator_fp: String,
        pin_override: Option<String>,
    ) -> Result<Self> {
        let pin = match pin_override {
            Some(p) => validate_pin(&p)?,
            None => generate_6_digit_pin(),
        };
        let (state_a, msg_a) = Spake2::<Ed25519Group>::start_a(
            &Password::new(pin.as_bytes()),
            &Identity::new(PAKE_ID_INITIATOR),
            &Identity::new(PAKE_ID_RESPONDER),
        );
        Ok(Self {
            session_id,
            pin,
            initiator_fp,
            msg_a,
            state_a,
        })
    }

    pub fn msg_a_hex(&self) -> String {
        hex::encode(&self.msg_a)
    }

    /// Finish initiator-side PAKE using Responder's response.
    /// - Over LAN HTTPS/mTLS: pass the actual TLS server certificate fingerprint observed on
    ///   the socket as `observed_tls_responder_fp` to reject MITM certificate substitution.
    /// - Over BLE GATT (before TLS connects): both fingerprints are authenticated via SPAKE2
    ///   confirmation MACs (`confirm_a`/`confirm_b`) and later pinned on the mTLS socket.
    ///
    /// Returns `(session_secret, confirm_a_hex)`.
    pub fn finish(
        self,
        observed_tls_responder_fp: &str,
        claimed_responder_fp: &str,
        msg_b_hex: &str,
        confirm_b_hex: &str,
    ) -> Result<([u8; 32], String)> {
        if observed_tls_responder_fp != claimed_responder_fp {
            return Err(CoreError::AuthInvalidOrExpired(
                "TLS server certificate fingerprint mismatch (possible MITM)".into(),
            ));
        }
        let msg_b = hex::decode(msg_b_hex)
            .map_err(|e| CoreError::AuthInvalidOrExpired(format!("invalid msg_b hex: {e}")))?;
        let confirm_b = hex::decode(confirm_b_hex)
            .map_err(|e| CoreError::AuthInvalidOrExpired(format!("invalid confirm_b hex: {e}")))?;

        let shared_key = self
            .state_a
            .finish(&msg_b)
            .map_err(|e| CoreError::AuthInvalidOrExpired(format!("SPAKE2 finish failed: {e}")))?;

        let expected_confirm_b = compute_confirmation_mac(
            b"ztransfer-pake-confirm-b-v2",
            &shared_key,
            &self.session_id,
            &self.initiator_fp,
            observed_tls_responder_fp,
            &self.msg_a,
            &msg_b,
        );
        if confirm_b.len() != 32 || !bool::from(expected_confirm_b.ct_eq(confirm_b.as_slice())) {
            return Err(CoreError::AuthInvalidOrExpired(
                "6位配对码不匹配或证书核验失败".into(),
            ));
        }

        let confirm_a = compute_confirmation_mac(
            b"ztransfer-pake-confirm-a-v2",
            &shared_key,
            &self.session_id,
            &self.initiator_fp,
            observed_tls_responder_fp,
            &self.msg_a,
            &msg_b,
        );
        let session_secret = derive_pake_session_secret(
            &shared_key,
            &self.session_id,
            &self.initiator_fp,
            observed_tls_responder_fp,
        );
        Ok((session_secret, hex::encode(confirm_a)))
    }
}

struct ResponderPakeEntry {
    session_id: String,
    initiator_fp: String,
    initiator_nickname: String,
    msg_a: Vec<u8>,
    preview: TransferPreview,
    expires_at_unix: i64,
    failed_attempts: u32,
    state: PairSessionState,
    msg_b: Option<Vec<u8>>,
    confirm_b: Option<[u8; 32]>,
    expected_confirm_a: Option<[u8; 32]>,
    derived_secret: Option<[u8; 32]>,
    trust_long_term: bool,
}

/// Completed responder-side pairing outcome ready to persist into `StateStore`.
#[derive(Debug, Clone)]
pub struct CompletedResponderPairing {
    pub session_id: String,
    pub peer_fingerprint: String,
    pub peer_nickname: String,
    pub session_secret: [u8; 32],
    pub trust_long_term: bool,
}

/// Thread-safe in-memory manager for active responder-side 6-digit PIN pairing sessions.
#[derive(Clone, Default)]
pub struct PairingManager {
    hidden: Arc<std::sync::atomic::AtomicBool>,
    sessions: Arc<Mutex<HashMap<String, ResponderPakeEntry>>>,
}

impl PairingManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Changing to a restricted visibility mode dismisses any unfinished
    /// PIN prompts. A QR offer remains an explicit, separate user decision.
    pub(crate) fn accept_new_pins(&self, allow: bool) {
        use std::sync::atomic::Ordering;
        let mut map = self.sessions.lock().expect("pairing mutex poisoned");
        self.hidden.store(!allow, Ordering::Release);
        if !allow {
            for item in map.values_mut() {
                if matches!(
                    item.state,
                    PairSessionState::PendingUserPin | PairSessionState::PinSubmitted
                ) {
                    item.state = PairSessionState::Rejected;
                    item.derived_secret = None;
                    item.expected_confirm_a = None;
                    item.confirm_b = None;
                }
            }
        }
    }

    /// Register a new incoming pairing request from an authenticated TLS socket fingerprint.
    pub fn register_incoming(
        &self,
        req: PairStartRequest,
        observed_initiator_fp: String,
    ) -> Result<PairSessionState> {
        let now = now_unix_secs();
        if req.expires_at_unix <= now {
            return Err(CoreError::AuthInvalidOrExpired(
                "配对请求已过期，请核对两端时间".into(),
            ));
        }
        let expires_at = req.expires_at_unix.min(now + PAIRING_PIN_TTL_SECS);
        if req.preview.summary.chars().count() > 512
            || req.preview.summary.contains(['\n', '\r', '\0'])
        {
            return Err(CoreError::InvalidState("文件预览格式有误".into()));
        }
        let msg_a = hex::decode(&req.pake_msg_a_hex)
            .map_err(|e| CoreError::AuthInvalidOrExpired(format!("invalid msg_a hex: {e}")))?;
        if msg_a.is_empty() || msg_a.len() > 128 {
            return Err(CoreError::AuthInvalidOrExpired(
                "invalid PAKE message length".into(),
            ));
        }

        let mut map = self.sessions.lock().expect("pairing mutex poisoned");
        if self.hidden.load(std::sync::atomic::Ordering::Acquire) {
            return Err(CoreError::TransferRejected(
                "对方未开放配对，请使用对方提供的二维码".into(),
            ));
        }
        // Evict stale expired sessions to prevent unbounded memory growth.
        map.retain(|_, v| now <= v.expires_at_unix + 60);

        let mut pending = map.values().filter(|other| {
            other.expires_at_unix > now
                && matches!(
                    other.state,
                    PairSessionState::PendingUserPin | PairSessionState::PinSubmitted
                )
        });
        if pending.clone().take(5).count() >= 4
            || pending.any(|other| other.initiator_fp == observed_initiator_fp)
        {
            return Err(CoreError::InvalidState(
                "已有待处理的配对请求，请稍后再试".into(),
            ));
        }
        if map.contains_key(&req.session_id)
            || map.len() >= 128
            || req.session_id.is_empty()
            || req.session_id.len() > 128
            || !req
                .session_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(CoreError::InvalidState("无效、重复或过多的配对请求".into()));
        }
        map.insert(
            req.session_id.clone(),
            ResponderPakeEntry {
                session_id: req.session_id,
                initiator_fp: observed_initiator_fp,
                initiator_nickname: crate::discovery::device_name(&req.initiator_nickname),
                msg_a,
                preview: req.preview,
                expires_at_unix: expires_at,
                failed_attempts: 0,
                state: PairSessionState::PendingUserPin,
                msg_b: None,
                confirm_b: None,
                expected_confirm_a: None,
                derived_secret: None,
                trust_long_term: false,
            },
        );
        Ok(PairSessionState::PendingUserPin)
    }

    pub fn list_pending(&self) -> Vec<PendingPairingView> {
        let now = now_unix_secs();
        let mut map = self.sessions.lock().expect("pairing mutex poisoned");
        let mut out = Vec::new();
        for entry in map.values_mut() {
            if now >= entry.expires_at_unix
                && matches!(
                    entry.state,
                    PairSessionState::PendingUserPin | PairSessionState::PinSubmitted
                )
            {
                entry.state = PairSessionState::Expired;
            }
            if matches!(
                entry.state,
                PairSessionState::PendingUserPin | PairSessionState::PinSubmitted
            ) {
                out.push(PendingPairingView {
                    session_id: entry.session_id.clone(),
                    initiator_nickname: entry.initiator_nickname.clone(),
                    initiator_fingerprint_short: entry.initiator_fp.chars().take(12).collect(),
                    preview: entry.preview.clone(),
                    expires_at_unix: entry.expires_at_unix,
                    attempts_remaining: PAIRING_MAX_ATTEMPTS.saturating_sub(entry.failed_attempts),
                    state: entry.state,
                });
            }
        }
        out
    }

    /// Receiver UI submits the 6-digit PIN typed by the user and whether to trust long-term.
    pub fn submit_user_pin(
        &self,
        session_id: &str,
        raw_pin: &str,
        responder_fp: &str,
        trust_long_term: bool,
    ) -> Result<()> {
        let pin = validate_pin(raw_pin)?;
        let now = now_unix_secs();
        let mut map = self.sessions.lock().expect("pairing mutex poisoned");
        let entry = map
            .get_mut(session_id)
            .ok_or_else(|| CoreError::TransferNotFound(format!("pairing session {session_id}")))?;
        if now >= entry.expires_at_unix {
            entry.state = PairSessionState::Expired;
            return Err(CoreError::AuthInvalidOrExpired("配对码已过期".into()));
        }
        if entry.state == PairSessionState::LockedOut
            || entry.failed_attempts >= PAIRING_MAX_ATTEMPTS
        {
            entry.state = PairSessionState::LockedOut;
            return Err(CoreError::AuthInvalidOrExpired(
                "配对码输错次数过多，已锁定作废".into(),
            ));
        }

        if !matches!(
            entry.state,
            PairSessionState::PendingUserPin | PairSessionState::PinSubmitted
        ) {
            return Err(CoreError::InvalidState("配对已经结束".into()));
        }
        let (state_b, msg_b) = Spake2::<Ed25519Group>::start_b(
            &Password::new(pin.as_bytes()),
            &Identity::new(PAKE_ID_INITIATOR),
            &Identity::new(PAKE_ID_RESPONDER),
        );
        let shared_key = state_b
            .finish(&entry.msg_a)
            .map_err(|e| CoreError::AuthInvalidOrExpired(format!("SPAKE2 finish failed: {e}")))?;

        let confirm_b = compute_confirmation_mac(
            b"ztransfer-pake-confirm-b-v2",
            &shared_key,
            &entry.session_id,
            &entry.initiator_fp,
            responder_fp,
            &entry.msg_a,
            &msg_b,
        );
        let expected_confirm_a = compute_confirmation_mac(
            b"ztransfer-pake-confirm-a-v2",
            &shared_key,
            &entry.session_id,
            &entry.initiator_fp,
            responder_fp,
            &entry.msg_a,
            &msg_b,
        );
        let derived_secret = derive_pake_session_secret(
            &shared_key,
            &entry.session_id,
            &entry.initiator_fp,
            responder_fp,
        );

        entry.msg_b = Some(msg_b);
        entry.confirm_b = Some(confirm_b);
        entry.expected_confirm_a = Some(expected_confirm_a);
        entry.derived_secret = Some(derived_secret);
        entry.trust_long_term = trust_long_term;
        entry.state = PairSessionState::PinSubmitted;
        Ok(())
    }

    pub(crate) fn cancel_by_initiator(&self, id: &str, peer: &str) -> Result<()> {
        let mut sessions = self.sessions.lock().unwrap();
        let Some(entry) = sessions.get(id) else {
            return Ok(());
        };
        if entry.initiator_fp != peer {
            return Err(CoreError::AuthInvalidOrExpired("配对所属设备不符".into()));
        }
        if entry.state != PairSessionState::Completed {
            sessions.remove(id);
        }
        Ok(())
    }

    /// Receiver UI declines the pairing request.
    pub fn reject_pairing(&self, session_id: &str) {
        let mut map = self.sessions.lock().expect("pairing mutex poisoned");
        if let Some(entry) = map.get_mut(session_id) {
            if entry.state == PairSessionState::Completed {
                return;
            }
            entry.derived_secret = None;
            entry.expected_confirm_a = None;
            entry.confirm_b = None;
            entry.state = PairSessionState::Rejected;
        }
    }

    /// Record a failed PIN attempt (e.g. when initiator rejects confirm_b or finish fails).
    pub fn record_failed_attempt(&self, session_id: &str) -> u32 {
        let mut map = self.sessions.lock().expect("pairing mutex poisoned");
        if let Some(entry) = map.get_mut(session_id) {
            entry.failed_attempts = entry.failed_attempts.saturating_add(1);
            entry.msg_b = None;
            entry.confirm_b = None;
            entry.expected_confirm_a = None;
            entry.derived_secret = None;
            if entry.failed_attempts >= PAIRING_MAX_ATTEMPTS {
                entry.state = PairSessionState::LockedOut;
            } else {
                entry.state = PairSessionState::PendingUserPin;
            }
            PAIRING_MAX_ATTEMPTS.saturating_sub(entry.failed_attempts)
        } else {
            0
        }
    }

    pub fn poll(
        &self,
        session_id: &str,
        observed_initiator_fp: &str,
        responder_fp: &str,
        responder_nickname: &str,
    ) -> Result<PairPollResponse> {
        let now = now_unix_secs();
        let mut map = self.sessions.lock().expect("pairing mutex poisoned");
        let entry = map
            .get_mut(session_id)
            .ok_or_else(|| CoreError::TransferNotFound(format!("pairing session {session_id}")))?;
        if entry.initiator_fp != observed_initiator_fp {
            return Err(CoreError::AuthInvalidOrExpired(
                "pairing session belongs to a different peer".into(),
            ));
        }
        if now >= entry.expires_at_unix && entry.state != PairSessionState::Completed {
            entry.state = PairSessionState::Expired;
        }
        Ok(PairPollResponse {
            session_id: entry.session_id.clone(),
            state: entry.state,
            responder_fingerprint: responder_fp.to_string(),
            responder_nickname: responder_nickname.to_string(),
            pake_msg_b_hex: entry.msg_b.as_ref().map(hex::encode),
            confirm_b_hex: entry.confirm_b.as_ref().map(hex::encode),
            attempts_remaining: PAIRING_MAX_ATTEMPTS.saturating_sub(entry.failed_attempts),
        })
    }

    /// Verify initiator's `confirm_a` MAC. On success, marks completed and returns
    /// the verified pairing record for durable persistence in `StateStore`.
    pub fn finish(
        &self,
        session_id: &str,
        observed_initiator_fp: &str,
        confirm_a_hex: &str,
    ) -> Result<CompletedResponderPairing> {
        let now = now_unix_secs();
        let provided = hex::decode(confirm_a_hex)
            .map_err(|e| CoreError::AuthInvalidOrExpired(format!("invalid confirm_a hex: {e}")))?;

        let mut map = self.sessions.lock().expect("pairing mutex poisoned");
        let entry = map
            .get_mut(session_id)
            .ok_or_else(|| CoreError::TransferNotFound(format!("pairing session {session_id}")))?;
        if entry.initiator_fp != observed_initiator_fp {
            return Err(CoreError::AuthInvalidOrExpired(
                "pairing session belongs to a different peer".into(),
            ));
        }
        if now >= entry.expires_at_unix {
            entry.state = PairSessionState::Expired;
            return Err(CoreError::AuthInvalidOrExpired("配对码已过期".into()));
        }
        if entry.state == PairSessionState::LockedOut
            || entry.failed_attempts >= PAIRING_MAX_ATTEMPTS
        {
            entry.state = PairSessionState::LockedOut;
            return Err(CoreError::AuthInvalidOrExpired(
                "配对码输错次数过多，已锁定作废".into(),
            ));
        }

        if entry.state != PairSessionState::PinSubmitted {
            return Err(CoreError::InvalidState(
                "配对请求已取消或未提交配对码".into(),
            ));
        }
        let expected = entry
            .expected_confirm_a
            .ok_or_else(|| CoreError::InvalidState("responder has not submitted PIN yet".into()))?;

        if provided.len() != 32 || !bool::from(expected.ct_eq(provided.as_slice())) {
            entry.failed_attempts = entry.failed_attempts.saturating_add(1);
            entry.msg_b = None;
            entry.confirm_b = None;
            entry.expected_confirm_a = None;
            entry.derived_secret = None;
            if entry.failed_attempts >= PAIRING_MAX_ATTEMPTS {
                entry.state = PairSessionState::LockedOut;
            } else {
                entry.state = PairSessionState::PendingUserPin;
            }
            return Err(CoreError::AuthInvalidOrExpired(
                "6位配对码核验失败，请核对后重试".into(),
            ));
        }

        let secret = entry
            .derived_secret
            .ok_or_else(|| CoreError::InvalidState("missing derived secret".into()))?;
        entry.state = PairSessionState::Completed;

        Ok(CompletedResponderPairing {
            session_id: entry.session_id.clone(),
            peer_fingerprint: entry.initiator_fp.clone(),
            peer_nickname: entry.initiator_nickname.clone(),
            session_secret: secret,
            trust_long_term: entry.trust_long_term,
        })
    }
}
