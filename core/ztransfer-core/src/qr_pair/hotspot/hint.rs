// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! A single-use invitation can introduce a new PC address even while
//! ordinary discovery is hidden. Never broadcast a file, nickname, address,
//! password or QR credential. A hint is only a candidate for pinned TLS.
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAGIC: &[u8; 5] = b"ZTH1\0";
const WINDOW: Duration = Duration::from_secs(3);

fn usable(ip: Ipv4Addr) -> bool {
    ip.is_private() && !matches!(ip.octets()[3], 0 | 255)
}

fn on_hotspot(pc: Ipv4Addr, owner: Ipv4Addr) -> bool {
    usable(pc) && usable(owner) && pc != owner && pc.octets()[..3] == owner.octets()[..3]
}

fn signature(key: &[u8], port: u16, owner: Ipv4Addr, pc: Ipv4Addr) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC key");
    mac.update(b"ztransfer/hotspot/lease/v1\0");
    mac.update(&port.to_be_bytes());
    mac.update(&owner.octets());
    mac.update(&pc.octets());
    mac
}

#[cfg(any(windows, test))]
fn encode(key: &[u8], port: u16, owner: Ipv4Addr, pc: Ipv4Addr) -> [u8; 37] {
    let mut wire = [0; 37];
    wire[..5].copy_from_slice(MAGIC);
    wire[5..].copy_from_slice(&signature(key, port, owner, pc).finalize().into_bytes());
    wire
}

struct Request {
    key: [u8; 20],
    port: u16,
    owner: Ipv4Addr,
    seen: Instant,
    found: Option<Ipv4Addr>,
}

/// Populated only while the user is on the phone-host confirmation screen.
/// The regular discovery feed and the UI snapshot never contain these data.
#[derive(Default, Clone)]
pub(crate) struct Inbox(Arc<Mutex<Option<Request>>>);

impl Inbox {
    pub(crate) fn poll(&self, key: &str, port: u16, owner: Ipv4Addr) -> Option<Ipv4Addr> {
        let key: [u8; 20] = key.as_bytes().try_into().ok()?;
        if !usable(owner) || port == 0 || !key.iter().all(u8::is_ascii_alphanumeric) {
            return None;
        }
        let mut guard = self.0.lock().unwrap();
        if let Some(req) = guard.as_mut() {
            if req.owner == owner
                && req.key == key
                && req.port == port
                && req.seen.elapsed() < WINDOW
            {
                req.seen = Instant::now();
                return req.found.take();
            }
        }
        guard.replace(Request {
            key,
            port,
            owner,
            seen: Instant::now(),
            found: None,
        });
        None
    }
    pub(crate) fn expire(&self) {
        let mut guard = self.0.lock().unwrap();
        if guard.as_ref().is_some_and(|r| r.seen.elapsed() >= WINDOW) {
            guard.take();
        }
    }
    pub(crate) fn accept(&self, wire: &[u8], source: IpAddr) -> bool {
        if wire.len() != 37 || !wire.starts_with(MAGIC) {
            return false;
        }
        let IpAddr::V4(pc) = source else { return true };
        let mut guard = self.0.lock().unwrap();
        if let Some(req) = guard.as_mut() {
            if req.seen.elapsed() < WINDOW
                && on_hotspot(pc, req.owner)
                && signature(&req.key, req.port, req.owner, pc)
                    .verify_slice(&wire[5..])
                    .is_ok()
            {
                req.found = Some(pc);
            }
        }
        true
    }
}

#[cfg(windows)]
pub struct WifiJoin {
    before: Vec<(Ipv4Addr, Ipv4Addr)>,
    since: Instant,
    selected: Option<(Ipv4Addr, Ipv4Addr)>,
}

#[cfg(windows)]
impl WifiJoin {
    pub fn begin() -> Self {
        Self {
            before: crate::discovery::wifi_leases(),
            since: Instant::now(),
            selected: None,
        }
    }

    /// An explicit retry is a fresh time window, not a new invitation. Keep
    /// the original exclusions and any already chosen endpoint, even if
    /// the system has changed networks while the user read the prompt.
    pub fn retry(&mut self) {
        self.since = Instant::now();
    }

    pub fn expired(&self) -> bool {
        self.since.elapsed() >= Duration::from_secs(48)
    }

    fn select(&mut self, leases: Vec<(Ipv4Addr, Ipv4Addr)>) -> Option<(Ipv4Addr, Ipv4Addr)> {
        // Never address the old campus router, VPN, Ethernet or a guessed
        // host. The only eligible destination is this new Wi-Fi DHCP server.
        if self.expired() {
            return None;
        }
        let mut fresh = leases.into_iter().filter(|&(pc, dhcp)| {
            on_hotspot(pc, dhcp)
                && !self
                    .before
                    .iter()
                    .any(|&(old, gateway)| old == pc || gateway == dhcp)
        });
        let lease = fresh.next()?;
        if fresh.next().is_some() || self.selected.is_some_and(|v| v != lease) {
            return None;
        }
        self.selected = Some(lease);
        Some(lease)
    }

    /// True means the OS accepted a local hint on a new lease. It says
    /// nothing about delivery, SSID, peer identity or pairing.
    pub fn notify(&mut self, network: &super::Network, port: u16) -> bool {
        if self.expired() {
            return false;
        }
        let Some((pc, owner)) = self.select(crate::discovery::wifi_leases()) else {
            return false;
        };
        if let Ok(udp) = std::net::UdpSocket::bind((pc, 0)) {
            if udp.set_nonblocking(true).is_ok() {
                let wire = encode(network.password().as_bytes(), port, owner, pc);
                return udp
                    .send_to(&wire, (owner, crate::discovery::DEFAULT_DISCOVERY_PORT))
                    .is_ok_and(|count| count == wire.len());
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const OWNER: Ipv4Addr = Ipv4Addr::new(192, 168, 49, 1);
    const PC: Ipv4Addr = Ipv4Addr::new(192, 168, 49, 4);
    const KEY: &str = "ABCDEF23456789UVWXYZ";

    #[test]
    fn explicit_local_request_and_matching_lease_are_required() {
        let inbox = Inbox::default();
        let valid = encode(KEY.as_bytes(), 44905, OWNER, PC);
        assert!(!valid.windows(KEY.len()).any(|part| part == KEY.as_bytes()));
        assert!(inbox.accept(&valid, PC.into()));
        assert!(inbox.poll(KEY, 44905, OWNER).is_none());
        assert!(!inbox.accept(b"{}", PC.into()));
        for wrong in [
            encode(b"another-key", 44905, OWNER, PC),
            encode(KEY.as_bytes(), 90, OWNER, PC),
            encode(KEY.as_bytes(), 44905, PC, OWNER),
        ] {
            inbox.accept(&wrong, PC.into());
        }
        inbox.accept(&valid, Ipv4Addr::new(192, 168, 49, 7).into());
        let old = Ipv4Addr::new(10, 7, 12, 4);
        inbox.accept(&encode(KEY.as_bytes(), 44905, OWNER, old), old.into());
        assert_eq!(inbox.poll(KEY, 44905, OWNER), None);
        inbox.accept(&valid, PC.into());
        assert_eq!(inbox.poll(KEY, 44905, OWNER), Some(PC));
        assert_eq!(inbox.poll(KEY, 44905, OWNER), None);
        inbox.0.lock().unwrap().as_mut().unwrap().seen -= WINDOW;
        inbox.accept(&valid, PC.into());
        inbox.expire();
        assert!(inbox.0.lock().unwrap().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn only_a_single_new_private_lease_can_receive_hints() {
        let old = Ipv4Addr::new(10, 8, 4, 19);
        let campus = Ipv4Addr::new(10, 8, 4, 1);
        let mut join = WifiJoin {
            before: vec![(old, campus)],
            since: Instant::now(),
            selected: None,
        };
        assert!(join.select(vec![(old, campus)]).is_none());
        assert!(join
            .select(vec![(Ipv4Addr::new(10, 8, 4, 9), campus)])
            .is_none());
        let other = Ipv4Addr::new(192, 168, 49, 8);
        assert!(join.select(vec![(PC, OWNER), (other, OWNER)]).is_none());
        assert_eq!(
            join.select(vec![(old, campus), (PC, OWNER)]),
            Some((PC, OWNER))
        );
        assert!(join.select(vec![(other, OWNER)]).is_none());
        join.since -= Duration::from_secs(48);
        assert!(join.expired());
        assert!(join.select(vec![(PC, OWNER)]).is_none());
        join.retry();
        assert!(!join.expired());
        assert!(join.select(vec![(old, campus)]).is_none());
        assert!(join.select(vec![(other, OWNER)]).is_none());
        assert_eq!(join.select(vec![(PC, OWNER)]), Some((PC, OWNER)));
    }
}
