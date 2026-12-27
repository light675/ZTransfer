// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! If only one side hears multicast, that side returns its own beacon to
//! the sender on the fixed discovery port. No address sweep, no automatic
//! trust. Old clients can read the reply as an ordinary v2 beacon.
use super::*;
use std::time::Instant;

const INTERVAL: Duration = Duration::from_secs(8);
const LIMIT: usize = 32;

#[derive(Serialize, Deserialize)]
struct Packet {
    #[serde(flatten)]
    beacon: DiscoveryBeacon,
    #[serde(default)]
    reply: bool,
}

#[derive(Default)]
pub(super) struct ReplyBudget(HashMap<Ipv4Addr, Instant>);

impl ReplyBudget {
    fn allow(&mut self, ip: Ipv4Addr, now: Instant) -> bool {
        self.0
            .retain(|_, last| now.saturating_duration_since(*last) < INTERVAL);
        if self.0.len() >= LIMIT || self.0.contains_key(&ip) {
            return false;
        }
        self.0.insert(ip, now);
        true
    }
}

fn can_answer(routes: &[LanRoute], peer: Ipv4Addr) -> bool {
    if !local_unicast(peer.into()) || routes.iter().any(|r| r.ip == peer) {
        return false;
    }
    routes.iter().any(|route| {
        let Some(bits @ 1..=30) = route.prefix else {
            return false;
        };
        if route.same_subnet(peer) != Some(true) || route.ip.is_loopback() != peer.is_loopback() {
            return false;
        }
        let mask = u32::MAX >> bits;
        let host = u32::from(peer) & mask;
        host != 0 && host != mask
    })
}

pub(super) struct Receiver {
    pub(super) routes: Vec<LanRoute>,
    pub(super) id: String,
    pub(super) store: StateStore,
    pub(super) visibility: Arc<RwLock<VisibilityMode>>,
    pub(super) nickname: Arc<RwLock<String>>,
    pub(super) https_port: Arc<RwLock<u16>>,
    pub(super) devices: Arc<Mutex<HashMap<String, DiscoveredDevice>>>,
    pub(super) replies: ReplyBudget,
}

impl Receiver {
    pub(super) fn ingest(&mut self, raw: &[u8], source: IpAddr) -> Option<Vec<u8>> {
        let IpAddr::V4(ip) = source else {
            return None;
        };
        if !local_unicast(source) || *self.visibility.read().unwrap() == VisibilityMode::Invisible {
            return None;
        }
        let packet: Packet = serde_json::from_slice(raw).ok()?;
        let b = &packet.beacon;
        if b.v != 2
            || b.ephemeral_id == self.id
            || b.mode == VisibilityMode::Invisible
            || b.https_port == 0
        {
            return None;
        }
        let peers = self.store.list_paired_peers().ok()?;
        let now = now_unix_secs();
        let device = evaluate_beacon(b, source, &self.id, &peers, now)?;
        // Serialize changes to visibility with adding a peer to the directory.
        let mode = self.visibility.read().unwrap();
        if !visible(*mode, &device) {
            return None;
        }
        {
            let mut map = self.devices.lock().unwrap();
            let existing = map.get(&device.id);
            if (map.len() >= 256 && existing.is_none())
                || (ip.is_loopback() && existing.is_some_and(|v| v.host != "127.0.0.1"))
            {
                return None;
            }
            map.insert(device.id.clone(), device);
        }
        if packet.reply || !can_answer(&self.routes, ip) || !self.replies.allow(ip, Instant::now())
        {
            return None;
        }
        let beacon = build_beacon(
            *mode,
            &self.id,
            &self.nickname.read().unwrap(),
            *self.https_port.read().unwrap(),
            &peers,
            now,
        )?;
        let response = serde_json::to_vec(&Packet {
            beacon,
            reply: true,
        })
        .ok()?;
        (response.len() <= 1400).then_some(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use tempfile::tempdir;

    const LOCAL: Ipv4Addr = Ipv4Addr::new(192, 168, 7, 5);
    const PEER: Ipv4Addr = Ipv4Addr::new(192, 168, 7, 11);
    fn route(ip: Ipv4Addr) -> LanRoute {
        LanRoute {
            ip,
            prefix: Some(24),
            preferred: true,
        }
    }
    fn sample() -> DiscoveryBeacon {
        build_beacon(VisibilityMode::Everyone, "phone", "手机", 27367, &[], 1000).unwrap()
    }
    fn directory(path: &std::path::Path, routes: Vec<LanRoute>, id: &str) -> Receiver {
        Receiver {
            routes,
            id: id.into(),
            store: StateStore::open(path).unwrap(),
            nickname: Arc::new(RwLock::new("测试电脑".to_owned())),
            visibility: Arc::new(RwLock::new(VisibilityMode::Everyone)),
            https_port: Arc::new(RwLock::new(30002)),
            devices: Default::default(),
            replies: Default::default(),
        }
    }

    #[test]
    fn only_on_link_neighbors_and_never_a_broadcast_get_a_reply() {
        let local = route(LOCAL);
        assert!(can_answer(&[local], PEER));
        for invalid in [
            LOCAL,
            Ipv4Addr::new(192, 168, 8, 1),
            Ipv4Addr::new(192, 168, 7, 0),
            Ipv4Addr::new(192, 168, 7, 255),
            Ipv4Addr::BROADCAST,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::new(203, 0, 113, 12),
        ] {
            assert!(!can_answer(&[local], invalid));
        }
        assert!(!can_answer(&[local, route(PEER)], PEER));
        assert!(!can_answer(&[], PEER));
        for prefix in [None, Some(0), Some(31), Some(32), Some(255)] {
            assert!(!can_answer(&[LanRoute { prefix, ..local }], PEER));
        }
    }

    #[test]
    fn no_echo_or_extra_disclosure_for_hidden_strangers_or_our_own_packets() {
        let temp = tempdir().unwrap();
        let mut pc = directory(&temp.path().join("data.db"), vec![route(LOCAL)], "pc");
        let raw = serde_json::to_vec(&sample()).unwrap();
        for mode in [VisibilityMode::Invisible, VisibilityMode::TrustedOnly] {
            *pc.visibility.write().unwrap() = mode;
            assert!(pc.ingest(&raw, PEER.into()).is_none());
            assert!(pc.devices.lock().unwrap().is_empty());
        }
        *pc.visibility.write().unwrap() = VisibilityMode::Everyone;
        let mut own = sample();
        own.ephemeral_id = "pc".into();
        assert!(pc
            .ingest(&serde_json::to_vec(&own).unwrap(), PEER.into())
            .is_none());
        assert!(pc.ingest(b"not-json", PEER.into()).is_none());
        let reply = pc.ingest(&raw, PEER.into()).unwrap();
        assert!(pc.ingest(&raw, PEER.into()).is_none());
        let legacy: DiscoveryBeacon = serde_json::from_slice(&reply).unwrap();
        assert_eq!(legacy.https_port, 30002);
        let device = pc.devices.lock().unwrap()["ephem:phone"].clone();
        assert_eq!(device.port, 27367);
        assert!(!device.trusted);
        let mut phone = directory(&temp.path().join("phone.db"), vec![route(PEER)], "phone");
        assert!(phone.ingest(&reply, LOCAL.into()).is_none());
        assert_eq!(
            phone.devices.lock().unwrap()["ephem:pc"].nickname,
            "测试电脑"
        );
    }

    #[test]
    fn per_address_deadline_and_global_budget_cannot_be_reset_by_renaming() {
        let t = Instant::now();
        let mut gate = ReplyBudget::default();
        for i in 1..=LIMIT {
            assert!(gate.allow(Ipv4Addr::new(10, 1, 2, i as u8), t));
        }
        assert!(!gate.allow(PEER, t));
        assert!(gate.allow(PEER, t + Duration::from_secs(9)));
        assert!(!gate.allow(PEER, t + Duration::from_secs(12)));
        assert!(gate.allow(PEER, t + Duration::from_secs(18)));
    }

    #[tokio::test]
    async fn one_way_beacon_reaches_both_directories_over_loopback_without_a_qr() {
        let temp = tempdir().unwrap();
        let a = UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let b = UdpSocket::bind(("127.0.0.2", 0)).await.unwrap();
        let mut phone = directory(
            &temp.path().join("phone.db"),
            vec![route(Ipv4Addr::LOCALHOST)],
            "phone",
        );
        let mut pc = directory(
            &temp.path().join("pc.db"),
            vec![route(Ipv4Addr::new(127, 0, 0, 2))],
            "pc",
        );
        let raw = serde_json::to_vec(&sample()).unwrap();
        let mut buf = [0; 2048];
        let receive = |sock: &UdpSocket| sock.local_addr().unwrap();
        a.send_to(&raw, receive(&b)).await.unwrap();
        let (n, source) = tokio::time::timeout(Duration::from_secs(2), b.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let reply = pc.ingest(&buf[..n], source.ip()).unwrap();
        b.send_to(&reply, receive(&a)).await.unwrap();
        let (n, source) = tokio::time::timeout(Duration::from_secs(2), a.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert!(phone.ingest(&buf[..n], source.ip()).is_none());
        assert_eq!(pc.devices.lock().unwrap()["ephem:phone"].host, "127.0.0.1");
        assert_eq!(phone.devices.lock().unwrap()["ephem:pc"].host, "127.0.0.2");
    }
}
