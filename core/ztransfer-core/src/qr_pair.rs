// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Out-of-band QR code authentication for ZTransfer (`ztransfer://qr/v1?...`).
//!
//! Security properties:
//! - The receiver displays a short-lived QR code containing its TLS 1.3 Ed25519 certificate
//!   SHA-256 fingerprint, a 256-bit cryptographically random single-use token, its local
//!   IPv4 candidates + HTTPS port, nickname, and expiry timestamp.
//! - The scanner pins the receiver's TLS certificate fingerprint BEFORE sending the token
//!   over mTLS 1.3 (`POST /api/v1/pair/qr`), preventing MITM interception or token theft.
//! - The receiver atomically consumes the single-use token on first valid presentation
//!   (preventing replay) and binds the derived 32-byte `session_secret` to both observed
//!   mTLS 1.3 certificate fingerprints.

pub mod hotspot;
use crate::crypto::now_unix_secs;
use crate::discovery::LanRoute;
use crate::error::{CoreError, Result};
use crate::qr_svg::render_qr_svg;
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const QR_URI_PREFIX: &str = "ztransfer://qr/v1?";
pub const DEFAULT_QR_TTL_SECS: i64 = 300;
const MIN_QR_TTL_SECS: i64 = 30;
const MAX_QR_TTL_SECS: i64 = 900;

/// Receiver-generated QR pairing offer surfaced to the UI for rendering.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QrPairingOffer {
    pub session_id: String,
    pub qr_uri: String,
    pub qr_svg: String,
    pub fingerprint_short: String,
    pub listen_port: u16,
    pub addrs: Vec<String>,
    pub expires_at_unix: i64,
    pub trust_long_term: bool,
}

/// Parsed fields extracted from a scanned `ztransfer://qr/v1?...` URI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedQrPayload {
    pub responder_fingerprint: String,
    pub token_hex: String,
    pub port: u16,
    pub addrs: Vec<String>,
    pub nickname: String,
    pub expires_at_unix: i64,
}

/// Request body sent over pinned mTLS 1.3 to `POST /api/v1/pair/qr`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QrPairRequest {
    pub token_hex: String,
    pub initiator_nickname: String,
    pub trust_long_term: bool,
}

/// Response returned by `POST /api/v1/pair/qr` on successful authentication.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QrPairResponse {
    pub session_id: String,
    pub responder_fingerprint: String,
    pub responder_nickname: String,
    pub trusted_by_responder: bool,
}

/// Result returned to UI layers after scanning a QR code (and optionally starting transfer).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QrConnectResult {
    pub host: String,
    pub port: u16,
    pub peer_fingerprint: String,
    pub peer_nickname: String,
    pub trusted: bool,
    pub batch_id: Option<String>,
}

/// Non-blocking status of an in-flight or completed QR code connection attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QrConnectStatus {
    pub attempt_id: String,
    pub state: String,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub peer_fingerprint: Option<String>,
    pub peer_nickname: Option<String>,
    pub trusted: bool,
    pub batch_id: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct ActiveQrToken {
    pub session_id: String,
    pub token_bytes: [u8; 32],
    pub expires_at_unix: i64,
    pub trust_long_term: bool,
}

/// Thread-safe manager of active single-use QR pairing tokens on the receiver.
#[derive(Clone, Default)]
pub struct QrPairingManager {
    window: Arc<Mutex<Offers>>,
}

#[derive(Default)]
struct Offers {
    tokens: HashMap<String, ActiveQrToken>,
    addresses: Vec<String>,
    checked: Option<Instant>,
    network_changed: bool,
}

impl Offers {
    fn active(&mut self) -> Option<String> {
        let now = now_unix_secs();
        self.tokens.retain(|_, token| token.expires_at_unix > now);
        self.tokens
            .values()
            .next()
            .map(|offer| offer.session_id.clone())
    }
}

impl QrPairingManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Do not leave a QR for the old subnet on screen after switching to
    /// a hotspot. Query interfaces at most every two seconds, only while
    /// an offer exists, and never return addresses or tokens to polling.
    pub(crate) fn session_view(
        &self,
        now: Instant,
        addresses: impl FnOnce() -> Vec<String>,
    ) -> (Option<String>, bool) {
        let id = {
            let mut state = self.window.lock().unwrap();
            let active = state.active();
            // A hotspot invitation is intentionally issued before the
            // new interface has an IP. It never advertises the old IPs.
            if active.is_none()
                || state.addresses.is_empty()
                || state.checked.is_some_and(|last| {
                    now.saturating_duration_since(last) < Duration::from_secs(2)
                })
            {
                return (active, state.network_changed);
            }
            state.checked = Some(now);
            active
        };
        // Discovery may need OS calls. A concurrent scan or explicit
        // refresh must not be cancelled by an earlier check.
        let current = addresses();
        let mut state = self.window.lock().unwrap();
        let active = state.active();
        if active == id && current != state.addresses {
            state.tokens.clear();
            state.network_changed = true;
            return (None, true);
        }
        (active, state.network_changed)
    }

    pub(crate) fn is_pending(&self, id: &str) -> bool {
        self.window.lock().unwrap().active().as_deref() == Some(id)
    }

    pub(crate) fn revoke(&self) {
        *self.window.lock().unwrap() = Offers::default();
    }

    /// Issue a new single-use QR pairing offer and register its 256-bit token.
    pub fn issue_offer(
        &self,
        responder_fp: &str,
        nickname: &str,
        listen_port: u16,
        addrs: Vec<String>,
        ttl_secs: i64,
        trust_long_term: bool,
    ) -> QrPairingOffer {
        let (session_id, token_hex, expires_at_unix) =
            self.register(addrs.clone(), ttl_secs, trust_long_term);
        let qr_uri = encode_offer_uri(
            responder_fp,
            &token_hex,
            listen_port,
            &addrs,
            nickname,
            expires_at_unix,
        );
        let qr_svg = render_qr_svg(&qr_uri).unwrap_or_default();
        let fp_short = responder_fp.chars().take(12).collect::<String>();

        QrPairingOffer {
            session_id,
            qr_uri,
            qr_svg,
            fingerprint_short: fp_short,
            listen_port,
            addrs,
            expires_at_unix,
            trust_long_term,
        }
    }

    fn register(
        &self,
        addrs: Vec<String>,
        ttl_secs: i64,
        trust_long_term: bool,
    ) -> (String, String, i64) {
        let now = now_unix_secs();
        let clamped_ttl = ttl_secs.clamp(MIN_QR_TTL_SECS, MAX_QR_TTL_SECS);
        let expires_at_unix = now + clamped_ttl;
        let session_id = Uuid::new_v4().to_string();

        let mut token_bytes = [0u8; 32];
        OsRng.fill_bytes(&mut token_bytes);
        let token_hex = hex::encode(token_bytes);

        {
            let mut state = self.window.lock().unwrap();
            state.addresses = addrs;
            state.checked = Some(Instant::now());
            state.network_changed = false;
            let map = &mut state.tokens;
            // Refresh revokes the previously displayed token immediately.
            map.clear();
            map.insert(
                token_hex.clone(),
                ActiveQrToken {
                    session_id: session_id.clone(),
                    token_bytes,
                    expires_at_unix,
                    trust_long_term,
                },
            );
        }

        (session_id, token_hex, expires_at_unix)
    }

    /// Atomically validate and consume a single-use QR token.
    pub fn consume_token(&self, token_hex: &str, now_unix: i64) -> Result<ActiveQrToken> {
        let normalized = token_hex.trim().to_ascii_lowercase();
        if normalized.len() != 64 {
            return Err(CoreError::AuthInvalidOrExpired(
                "无效的二维码认证令牌".into(),
            ));
        }
        let mut state = self.window.lock().unwrap();
        let map = &mut state.tokens;
        map.retain(|_, v| v.expires_at_unix > now_unix);
        let tok = map.remove(&normalized).ok_or_else(|| {
            CoreError::AuthInvalidOrExpired("二维码已过期或已被使用，请在电脑端刷新二维码".into())
        })?;
        if tok.expires_at_unix <= now_unix {
            return Err(CoreError::AuthInvalidOrExpired(
                "二维码已过期，请在电脑端刷新二维码".into(),
            ));
        }
        Ok(tok)
    }
}

/// Derive a 32-byte mutual session secret bound to the QR one-time token and both
/// mTLS 1.3 certificate fingerprints.
pub fn derive_qr_session_secret(
    token_bytes: &[u8],
    initiator_fp: &str,
    responder_fp: &str,
) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"ztransfer-qr-session-v1\0");
    h.update(token_bytes);
    h.update(b"\0");
    h.update(initiator_fp.as_bytes());
    h.update(b"\0");
    h.update(responder_fp.as_bytes());
    h.finalize().into()
}

/// A WLAN or an adapter with a gateway should survive the six-address cap
/// even on a developer machine with many virtual Ethernet interfaces.
pub(crate) fn qr_endpoints(routes: &[LanRoute]) -> Vec<String> {
    let ips = routes.iter().map(|r| r.ip).collect();
    rank_endpoints(ips, |ip| routes.iter().any(|r| r.ip == ip && r.preferred))
}

pub fn prioritize_lan_ipv4s(ips: Vec<Ipv4Addr>) -> Vec<String> {
    rank_endpoints(ips, |_| false)
}

fn rank_endpoints(mut ips: Vec<Ipv4Addr>, preferred: impl Fn(Ipv4Addr) -> bool) -> Vec<String> {
    ips.sort_by_key(|ip| {
        let o = ip.octets();
        let rank = if o[0] == 192 && o[1] == 168 {
            0
        } else if o[0] == 10 {
            1
        } else if o[0] == 172 && (16..=31).contains(&o[1]) {
            2
        } else if !ip.is_loopback() && !ip.is_link_local() {
            3
        } else if ip.is_loopback() {
            4
        } else {
            5
        };
        (!preferred(*ip), rank, o)
    });
    ips.dedup();
    let mut out: Vec<String> = ips
        .into_iter()
        .filter(|ip| ip.is_private() || ip.is_link_local() || ip.is_loopback())
        .take(6)
        .map(|ip| ip.to_string())
        .collect();
    if out.is_empty() {
        out.push("127.0.0.1".to_string());
    }
    out
}

/// Bound only the unauthenticated preview label of a real pairing offer.
/// A version 11-L symbol has 321 bytes of capacity. Keep all advertised
/// endpoints, the exact certificate, token, port and expiration. The full
/// peer name is returned after the pinned connection is authenticated.
pub fn encode_offer_uri(
    responder_fp: &str,
    token_hex: &str,
    port: u16,
    addrs: &[String],
    nickname: &str,
    expires_at_unix: i64,
) -> String {
    const DISPLAY_BYTES: usize = 321;
    let name = crate::discovery::device_name(nickname);
    let encode =
        |label: &str| encode_qr_uri(responder_fp, token_hex, port, addrs, label, expires_at_unix);
    let full = encode(&name);
    if full.len() <= DISPLAY_BYTES {
        return full;
    }
    // UTF-8 percent escapes are indivisible. Iterate over whole characters
    // so the QR reader never receives a split escape or a partial codepoint.
    let mut remaining = DISPLAY_BYTES.saturating_sub(encode("...").len());
    let mut label = String::new();
    for ch in name.chars() {
        let cost = percent_encode(ch.encode_utf8(&mut [0; 4])).len();
        if cost > remaining {
            break;
        }
        label.push(ch);
        remaining -= cost;
    }
    label.push_str("...");
    encode(&label)
}

pub fn encode_qr_uri(
    responder_fp: &str,
    token_hex: &str,
    port: u16,
    addrs: &[String],
    nickname: &str,
    expires_at_unix: i64,
) -> String {
    let joined_addrs = addrs.join(",");
    let encoded_nick = percent_encode(nickname);
    format!(
        "{QR_URI_PREFIX}f={responder_fp}&t={token_hex}&p={port}&a={joined_addrs}&n={encoded_nick}&e={expires_at_unix}"
    )
}

pub fn parse_qr_uri(raw: &str) -> Result<ParsedQrPayload> {
    let trimmed = raw.trim();
    if trimmed.len() > 4096 {
        return Err(CoreError::InvalidState("二维码内容过长".into()));
    }
    let query = trimmed
        .strip_prefix(QR_URI_PREFIX)
        .ok_or_else(|| CoreError::InvalidState("不是有效的 ZTransfer 二维码".into()))?;

    let mut fp = String::new();
    let mut token = String::new();
    let mut port: Option<u16> = None;
    let mut addrs: Vec<String> = Vec::new();
    let mut nickname = String::from("ZTransfer 电脑");
    let mut expires_at_unix: Option<i64> = None;

    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        match k {
            "f" => fp = v.trim().to_ascii_lowercase(),
            "t" => token = v.trim().to_ascii_lowercase(),
            "p" => {
                port = v.trim().parse::<u16>().ok().filter(|&p| p > 0);
            }
            "a" => {
                addrs = v
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| {
                        s.parse::<Ipv4Addr>().is_ok_and(|ip| {
                            ip.is_private() || ip.is_link_local() || ip.is_loopback()
                        })
                    })
                    .take(6)
                    .collect();
            }
            "n" => {
                let decoded = percent_decode(v)?;
                if !decoded.trim().is_empty() {
                    nickname = decoded;
                }
            }
            "e" => {
                expires_at_unix = v.trim().parse::<i64>().ok();
            }
            _ => {}
        }
    }

    if fp.len() != 64 || hex::decode(&fp).is_err() {
        return Err(CoreError::AuthInvalidOrExpired(
            "二维码缺少有效的设备证书指纹".into(),
        ));
    }
    if token.len() != 64 || hex::decode(&token).is_err() {
        return Err(CoreError::AuthInvalidOrExpired(
            "二维码缺少有效的认证令牌".into(),
        ));
    }
    let port = port.ok_or_else(|| CoreError::InvalidState("二维码缺少有效端口".into()))?;
    if addrs.is_empty() {
        return Err(CoreError::InvalidState("二维码缺少有效局域网地址".into()));
    }
    let expires_at_unix =
        expires_at_unix.ok_or_else(|| CoreError::InvalidState("二维码缺少有效期字段".into()))?;

    Ok(ParsedQrPayload {
        responder_fingerprint: fp,
        token_hex: token,
        port,
        addrs,
        nickname: crate::discovery::device_name(&nickname),
        expires_at_unix,
    })
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(input: &str) -> Result<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(CoreError::InvalidState("二维码昵称编码无效".into()));
            }
            let hex_pair = std::str::from_utf8(&bytes[i + 1..i + 3])
                .map_err(|_| CoreError::InvalidState("二维码昵称编码无效".into()))?;
            let val = u8::from_str_radix(hex_pair, 16)
                .map_err(|_| CoreError::InvalidState("二维码昵称编码无效".into()))?;
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| CoreError::InvalidState("二维码昵称 UTF-8 无效".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_offer_exposes_only_session_and_disappears_when_revoked_or_consumed() {
        let manager = QrPairingManager::new();
        let make = || {
            manager.issue_offer(
                &"c".repeat(64),
                "测试设备",
                43210,
                vec!["127.0.0.1".to_string()],
                60,
                false,
            )
        };
        let first = make();
        assert_eq!(
            manager.window.lock().unwrap().active(),
            Some(first.session_id)
        );
        let key = parse_qr_uri(&first.qr_uri).unwrap().token_hex;
        manager.revoke();
        assert_eq!(manager.window.lock().unwrap().active(), None);
        assert!(manager.consume_token(&key, now_unix_secs()).is_err());
        let second = make();
        let key = parse_qr_uri(&second.qr_uri).unwrap().token_hex;
        manager.consume_token(&key, now_unix_secs()).unwrap();
        assert_eq!(manager.window.lock().unwrap().active(), None);
        let third = make();
        let key = parse_qr_uri(&third.qr_uri).unwrap().token_hex;
        assert!(manager.consume_token(&key, third.expires_at_unix).is_err());
    }

    #[test]
    fn qr_network_change_invalidates_old_token_once_and_preserves_explicit_refresh() {
        let manager = QrPairingManager::new();
        let make = |address: &str| {
            manager.issue_offer(
                &"b".repeat(64),
                "测试电脑",
                12345,
                vec![address.to_owned()],
                60,
                false,
            )
        };
        let now = Instant::now();
        assert_eq!(
            manager.session_view(now, || panic!("no code")),
            (None, false)
        );
        let old = make("192.168.0.5");
        let then = now + Duration::from_secs(4);
        assert_eq!(
            manager.session_view(then, || old.addrs.clone()),
            (Some(old.session_id.clone()), false)
        );
        assert_eq!(
            manager.session_view(then, || panic!("avoid repeated checks")),
            (Some(old.session_id), false)
        );

        let switched = then + Duration::from_secs(4);
        let new_addr = "192.168.43.12";
        assert_eq!(
            manager.session_view(switched, || vec![new_addr.into()]),
            (None, true)
        );
        let old_key = parse_qr_uri(&old.qr_uri).unwrap().token_hex;
        assert!(manager.consume_token(&old_key, now_unix_secs()).is_err());
        assert_eq!(
            manager.session_view(switched, || panic!("no code")),
            (None, true)
        );
        let next = make(new_addr);
        assert_eq!(
            manager.session_view(switched, || next.addrs.clone()),
            (Some(next.session_id), false)
        );
        let valid = parse_qr_uri(&next.qr_uri).unwrap().token_hex;
        manager.consume_token(&valid, now_unix_secs()).unwrap();
        assert_eq!(
            manager.session_view(switched, || panic!("consumed")),
            (None, false)
        );
    }

    #[test]
    fn qr_network_check_cannot_retire_concurrent_new_offer() {
        let manager = QrPairingManager::new();
        let make = |address: &str| {
            manager.issue_offer(
                &"b".repeat(64),
                "电脑",
                12345,
                vec![address.into()],
                60,
                false,
            )
        };
        make("192.168.0.5");
        let mut current = None;
        let (session, changed) =
            manager.session_view(Instant::now() + Duration::from_secs(4), || {
                current = Some(make("192.168.43.12").session_id);
                vec!["192.168.43.12".into()]
            });
        assert!(current.is_some());
        assert_eq!(session, current);
        assert!(!changed);
    }

    #[test]
    fn qr_offer_fits_long_multibyte_labels_without_removing_endpoints() {
        let mgr = QrPairingManager::new();
        let fp = "6".repeat(64);
        let candidates: Vec<_> = (101..=106).map(|i| format!("192.168.255.{i}")).collect();
        for label in ["测".repeat(32), "📱".repeat(32), "办公电脑-王明".into()] {
            let offered = mgr.issue_offer(&fp, &label, 65432, candidates.clone(), 300, false);
            assert!(
                !offered.qr_svg.is_empty(),
                "QR failed with {} bytes",
                offered.qr_uri.len()
            );
            // Bound real pairing offers to a V11-L QR for phone screens.
            assert!(offered.qr_uri.len() <= 321);
            let decoded = parse_qr_uri(&offered.qr_uri).unwrap();
            assert_eq!(decoded.addrs, candidates);
            assert_eq!(decoded.port, 65432);
            assert_eq!(decoded.responder_fingerprint, fp);
            assert_eq!(decoded.expires_at_unix, offered.expires_at_unix);
            assert!(!decoded.nickname.is_empty());
            assert!(label.starts_with(decoded.nickname.trim_end_matches("...")));
            assert!(mgr
                .consume_token(&decoded.token_hex, now_unix_secs())
                .is_ok());
        }
    }

    #[test]
    fn scanned_label_has_same_display_rules_as_discovery() {
        let uri = encode_qr_uri(
            &"1".repeat(64),
            &"0".repeat(64),
            47442,
            &["192.168.0.3".into()],
            " 电脑\n组\u{202e}1",
            2_000_000_000,
        );
        assert_eq!(parse_qr_uri(&uri).unwrap().nickname, "电脑组1");
    }

    #[test]
    fn gateway_survives_a_full_set_of_virtual_adapters() {
        let mut routes: Vec<LanRoute> = (1..=8)
            .map(|n| LanRoute {
                ip: Ipv4Addr::new(192, 168, n, 1),
                prefix: Some(24),
                preferred: false,
            })
            .collect();
        routes.push(LanRoute {
            ip: Ipv4Addr::new(10, 5, 0, 6),
            prefix: Some(16),
            preferred: true,
        });
        routes.push(routes[8]);
        routes.push(LanRoute {
            ip: Ipv4Addr::new(203, 0, 113, 5),
            prefix: Some(24),
            preferred: true,
        });
        let selected = qr_endpoints(&routes);
        assert_eq!(selected.len(), 6);
        assert_eq!(selected[0], "10.5.0.6");
        assert_eq!(selected[1], "192.168.1.1");
        assert!(!selected.contains(&"203.0.113.5".to_string()));
        routes.reverse();
        assert_eq!(qr_endpoints(&routes), selected);
    }

    #[test]
    fn qr_uri_roundtrip_and_single_use_consume() {
        let mgr = QrPairingManager::new();
        let fp = "a".repeat(64);
        let offer = mgr.issue_offer(
            &fp,
            "华硕天选 6 Pro",
            54321,
            vec!["192.168.1.10".into(), "10.0.0.5".into()],
            300,
            true,
        );
        let parsed = parse_qr_uri(&offer.qr_uri).expect("parse should succeed");
        assert_eq!(parsed.responder_fingerprint, fp);
        assert_eq!(parsed.port, 54321);
        assert_eq!(parsed.addrs, vec!["192.168.1.10", "10.0.0.5"]);
        assert_eq!(parsed.nickname, "华硕天选 6 Pro");
        assert_eq!(parsed.token_hex.len(), 64);

        let now = now_unix_secs();
        let tok = mgr
            .consume_token(&parsed.token_hex, now)
            .expect("first consume succeeds");
        assert_eq!(tok.session_id, offer.session_id);
        assert!(
            mgr.consume_token(&parsed.token_hex, now).is_err(),
            "second consume must fail (replay prevention)"
        );
    }
}
