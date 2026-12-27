// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Wi-Fi setup and transfer authorization are independent. The computer
//! shows the QR for either role. The phone learns the actual address only
//! after association, and must still authenticate the computer with mTLS.
//! Never include an invitation or its wireless credentials in a snapshot.

pub(crate) mod hint;
use super::*;
#[cfg(windows)]
pub use hint::WifiJoin;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Host {
    Pc,
    Phone,
}

/// Ephemeral, deliberately not Debug or Serialize. Only the platform
/// adapter sees the secret or can ask to show it for a manual connection.
pub struct Network {
    name: String,
    key: String,
}

impl Network {
    pub fn fresh() -> Self {
        // Restricted ASCII avoids XML and query-string escapes. Use
        // independent randomness for the name, Wi-Fi key and pairing token.
        const ABC: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        let mut raw = [0u8; 28];
        OsRng.fill_bytes(&mut raw);
        let text: String = raw
            .into_iter()
            .map(|byte| ABC[(byte & 31) as usize] as char)
            .collect();
        Self {
            name: format!("DIRECT-{}-ZTransfer-{}", &text[..2], &text[2..8]),
            key: text[8..].into(),
        }
    }
    pub fn ssid(&self) -> &str {
        &self.name
    }
    pub fn password(&self) -> &str {
        &self.key
    }
}

#[derive(Serialize)]
pub struct Invitation {
    pub session_id: String,
    pub qr_svg: String,
    pub expires_at_unix: i64,
}

fn encode(
    network: &Network,
    host: Host,
    fingerprint: &str,
    port: u16,
    token: &str,
    expires: i64,
) -> String {
    let role = match host {
        Host::Pc => "pc",
        Host::Phone => "phone",
    };
    format!(
        "ztransfer://hotspot/v1?h={role}&s={}&k={}&f={fingerprint}&t={token}&p={port}&e={expires}",
        network.ssid(),
        network.password()
    )
}

impl QrPairingManager {
    pub(crate) fn issue_hotspot(
        &self,
        network: &Network,
        host: Host,
        fingerprint: &str,
        port: u16,
        remember: bool,
    ) -> Result<Invitation> {
        let (session_id, token, expires_at_unix) =
            self.register(vec![], DEFAULT_QR_TTL_SECS, remember);
        let uri = encode(network, host, fingerprint, port, &token, expires_at_unix);
        let qr_svg = render_qr_svg(&uri)?;
        Ok(Invitation {
            session_id,
            qr_svg,
            expires_at_unix,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invitation_fits_both_roles_and_does_not_feed_the_lan_parser() {
        let fp = "36".repeat(32);
        for role in [Host::Pc, Host::Phone] {
            let net = Network::fresh();
            assert_ne!(net.password(), Network::fresh().password());
            assert_eq!(net.ssid().len(), 26);
            assert_eq!(net.password().len(), 20);
            assert!(net.password().bytes().all(|b| b.is_ascii_alphanumeric()));
            let uri = encode(&net, role, &fp, 65535, &"5e".repeat(32), 2_000_000_000);
            assert!(uri.len() <= 321);
            assert!(parse_qr_uri(&uri).is_err());
            assert!(!render_qr_svg(&uri).unwrap().contains(net.password()));
        }
    }

    #[test]
    fn invitation_survives_address_change_but_refresh_supersedes_it_and_use_is_single() {
        let manager = QrPairingManager::new();
        let network = Network::fresh();
        let fp = "77".repeat(32);
        let now = Instant::now() + Duration::from_secs(7);
        let old = manager.issue_offer(&fp, "pc", 25121, vec!["10.0.0.3".into()], 120, false);
        let lan = parse_qr_uri(&old.qr_uri).unwrap();
        let first = manager
            .issue_hotspot(&network, Host::Phone, &fp, 25121, false)
            .unwrap();
        assert!(manager
            .consume_token(&lan.token_hex, now_unix_secs())
            .is_err());
        assert_eq!(
            manager.session_view(now, || panic!("setup cannot use pre-join addresses")),
            (Some(first.session_id), false)
        );
        let key = manager
            .window
            .lock()
            .unwrap()
            .tokens
            .keys()
            .next()
            .unwrap()
            .clone();
        let second = manager
            .issue_hotspot(&network, Host::Pc, &fp, 25121, false)
            .unwrap();
        assert!(manager.consume_token(&key, now_unix_secs()).is_err());
        let key = manager
            .window
            .lock()
            .unwrap()
            .tokens
            .keys()
            .next()
            .unwrap()
            .clone();
        assert_eq!(
            manager
                .consume_token(&key, now_unix_secs())
                .unwrap()
                .session_id,
            second.session_id
        );
        assert!(manager.consume_token(&key, now_unix_secs()).is_err());
        assert_eq!(manager.session_view(now, Vec::new).0, None);
    }
}
