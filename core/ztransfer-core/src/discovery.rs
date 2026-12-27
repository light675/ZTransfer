// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Zero-config LAN discovery with three-tier visibility:
//! - `Everyone`: advertises random ephemeral ID + user nickname + port (zero PII/fingerprints).
//! - `TrustedOnly`: advertises ONLY 15-minute rotating anonymous HMAC tags so strangers
//!   cannot identify or see the device, while trusted peers immediately recognize it.
//! - `Invisible`: emits zero beacons and ignores all discovery traffic.
//!
//! Multi-NIC resilient: joins multicast and emits both per-interface multicast AND
//! directed subnet broadcast (`ip | !netmask`) across every active non-loopback IPv4 adapter
//! so Windows hosts with WSL/Hyper-V/VPN virtual NICs and Wi-Fi routers that filter
//! multicast still discover HarmonyOS devices reliably.

use crate::crypto::now_unix_secs;
use crate::error::Result;
use crate::store::{PairedPeer, StateStore};
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::oneshot;

type HmacSha256 = Hmac<Sha256>;

/// Default ZTransfer LAN discovery multicast address & UDP port.
pub const DEFAULT_DISCOVERY_MCAST_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 77, 84);
pub const DEFAULT_DISCOVERY_PORT: u16 = 47442;

/// 15-minute rotation interval for `TrustedOnly` anonymous discovery tags.
pub const TRUSTED_TAG_SLOT_SECS: i64 = 900;

/// Device stale timeout (seconds without beacon).
pub const DEVICE_STALE_SECS: i64 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalIpv4Interface {
    pub ip: Ipv4Addr,
    pub broadcast: Option<Ipv4Addr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisibilityMode {
    #[default]
    Everyone,
    TrustedOnly,
    Invisible,
}

impl VisibilityMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Everyone => "everyone",
            Self::TrustedOnly => "trusted_only",
            Self::Invisible => "invisible",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "everyone" => Some(Self::Everyone),
            "trusted_only" => Some(Self::TrustedOnly),
            "invisible" => Some(Self::Invisible),
            _ => None,
        }
    }
}

/// Wire JSON beacon transmitted over local LAN UDP multicast/broadcast.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryBeacon {
    pub v: u8,
    pub mode: VisibilityMode,
    /// Ephemeral random 8-byte hex ID rotated per app session.
    pub ephemeral_id: String,
    /// Present ONLY when `mode == VisibilityMode::Everyone`.
    pub nickname: Option<String>,
    /// Local HTTPS/mTLS server port.
    pub https_port: u16,
    /// Rotating 12-byte anonymous trust tags (`HMAC(session_secret, slot)[:12]`).
    #[serde(default)]
    pub trust_tags: Vec<String>,
}

/// Nearby device view surfaced to Windows & HarmonyOS UIs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredDevice {
    pub id: String,
    pub nickname: String,
    pub host: String,
    pub port: u16,
    pub trusted: bool,
    pub trusted_fingerprint: Option<String>,
    pub last_seen_unix: i64,
}

/// Compute a 12-byte (24 hex char) rotating anonymous discovery tag for a trusted peer.
pub fn compute_trusted_tag(session_secret: &[u8; 32], time_slot: i64) -> String {
    let mut mac = HmacSha256::new_from_slice(session_secret).expect("HMAC accepts 32-byte key");
    mac.update(b"ztransfer-lan-trust-tag-v2\0");
    mac.update(time_slot.to_le_bytes().as_slice());
    let out = mac.finalize().into_bytes();
    hex::encode(&out[..12])
}

/// Device labels are rendered in consent prompts. Keep the display
/// single-line, bounded and independent of formatting controls.
pub(crate) fn device_name(raw: &str) -> String {
    let label=raw.trim().chars().filter(|ch|!ch.is_control() &&
        !matches!(ch, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'|'\u{feff}'))
        .take(32).collect::<String>();
    if label.trim().is_empty() {
        "未命名设备".into()
    } else {
        label.trim().into()
    }
}

pub(crate) fn local_unicast(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_private() || v.is_link_local() || v.is_loopback(),
        IpAddr::V6(v) => v.is_loopback() || v.is_unique_local() || v.is_unicast_link_local(),
    }
}

/// Build an outbound discovery beacon obeying `VisibilityMode`.
/// Returns `None` when `VisibilityMode::Invisible`.
pub fn build_beacon(
    mode: VisibilityMode,
    ephemeral_id: &str,
    nickname: &str,
    https_port: u16,
    trusted_peers: &[PairedPeer],
    now_unix: i64,
) -> Option<DiscoveryBeacon> {
    if mode == VisibilityMode::Invisible || https_port == 0 {
        return None;
    }
    let slot = now_unix / TRUSTED_TAG_SLOT_SECS;
    let trust_tags: Vec<String> = trusted_peers
        .iter()
        .filter(|p| p.trusted)
        .map(|p| compute_trusted_tag(&p.session_secret, slot))
        .collect();

    match mode {
        VisibilityMode::Everyone => Some(DiscoveryBeacon {
            v: 2,
            mode,
            ephemeral_id: ephemeral_id.to_string(),
            nickname: Some(nickname.to_string()),
            https_port,
            trust_tags,
        }),
        VisibilityMode::TrustedOnly => {
            if trust_tags.is_empty() {
                return None;
            }
            Some(DiscoveryBeacon {
                v: 2,
                mode,
                ephemeral_id: ephemeral_id.to_string(),
                nickname: None,
                https_port,
                trust_tags,
            })
        }
        VisibilityMode::Invisible => None,
    }
}

/// Match an incoming beacon against our local `trusted_peers` list.
/// Returns `None` if the beacon is invisible to us (e.g. `TrustedOnly` from an untrusted stranger).
pub fn evaluate_beacon(
    beacon: &DiscoveryBeacon,
    sender_ip: IpAddr,
    local_ephemeral_id: &str,
    trusted_peers: &[PairedPeer],
    now_unix: i64,
) -> Option<DiscoveredDevice> {
    if beacon.v != 2
        || beacon.ephemeral_id == local_ephemeral_id
        || beacon.https_port == 0
        || !local_unicast(sender_ip)
        || beacon.mode == VisibilityMode::Invisible
        || beacon.ephemeral_id.is_empty()
        || beacon.ephemeral_id.len() > 64
        || !beacon
            .ephemeral_id
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || v == b'-' || v == b'_')
    {
        return None;
    }
    let slot = now_unix / TRUSTED_TAG_SLOT_SECS;
    let mut matched_peer: Option<&PairedPeer> = None;

    'outer: for peer in trusted_peers.iter().filter(|p| p.trusted) {
        for delta in [-1i64, 0, 1] {
            let expected = compute_trusted_tag(&peer.session_secret, slot + delta);
            if beacon.trust_tags.iter().any(|t| t == &expected) {
                matched_peer = Some(peer);
                break 'outer;
            }
        }
    }

    match (beacon.mode, matched_peer) {
        (_, Some(peer)) => Some(DiscoveredDevice {
            id: format!("trusted:{}", peer.peer_fingerprint.get(..16)?),
            nickname: device_name(&peer.display_name),
            host: sender_ip.to_string(),
            port: beacon.https_port,
            trusted: true,
            trusted_fingerprint: Some(peer.peer_fingerprint.clone()),
            last_seen_unix: now_unix,
        }),
        (VisibilityMode::Everyone, None) => Some(DiscoveredDevice {
            id: format!("ephem:{}", beacon.ephemeral_id),
            nickname: device_name(beacon.nickname.as_deref().unwrap_or("附近设备")),
            host: sender_ip.to_string(),
            port: beacon.https_port,
            trusted: false,
            trusted_fingerprint: None,
            last_seen_unix: now_unix,
        }),
        // Strangers MUST NOT see a TrustedOnly or Invisible device!
        (VisibilityMode::TrustedOnly, None) | (VisibilityMode::Invisible, None) => None,
    }
}

mod interfaces;
mod receiver;
use crate::qr_pair::hotspot::hint::Inbox;
pub use interfaces::enumerate_local_ipv4_interfaces;
#[cfg(windows)]
pub(crate) use interfaces::wifi_leases;
pub(crate) use interfaces::{local_routes, LanRoute};

/// Live background LAN discovery service (multi-NIC UDP multicast + directed subnet broadcast).
pub struct LanDiscoveryService {
    pub(crate) hotspot: Inbox,
    ephemeral_id: String,
    visibility: Arc<RwLock<VisibilityMode>>,
    nickname: Arc<RwLock<String>>,
    https_port: Arc<RwLock<u16>>,
    devices: Arc<Mutex<HashMap<String, DiscoveredDevice>>>,
    warning: Option<String>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<tokio::task::JoinHandle<()>>,
}

impl LanDiscoveryService {
    pub async fn start(
        discovery_port: u16,
        multicast_addr: Ipv4Addr,
        initial_visibility: VisibilityMode,
        initial_nickname: String,
        initial_https_port: u16,
        store: StateStore,
    ) -> Result<Self> {
        let mut id_bytes = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut id_bytes);
        let ephemeral_id = hex::encode(id_bytes);

        let visibility = Arc::new(RwLock::new(initial_visibility));
        let nickname = Arc::new(RwLock::new(initial_nickname));
        let https_port = Arc::new(RwLock::new(initial_https_port));
        let devices = Arc::new(Mutex::new(HashMap::<String, DiscoveredDevice>::new()));

        let (socket, initial_joined) = bind_reusable_udp(discovery_port, multicast_addr)?;
        let udp = Arc::new(UdpSocket::from_std(socket)?);

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

        let ephem_clone = ephemeral_id.clone();
        let vis_clone = visibility.clone();
        let nick_clone = nickname.clone();
        let port_clone = https_port.clone();
        let devs_clone = devices.clone();
        let hotspot = Inbox::default();
        let hints = hotspot.clone();

        let join_handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(2));
            let mut initial_burst = tokio::time::interval(Duration::from_millis(120));
            let mut burst_left: u8 = 3;
            let mut joined_ifaces: HashSet<Ipv4Addr> = initial_joined;
            let mut receiver = receiver::Receiver {
                routes: local_routes(),
                id: ephem_clone.clone(),
                store: store.clone(),
                nickname: nick_clone.clone(),
                https_port: port_clone.clone(),
                visibility: vis_clone.clone(),
                devices: devs_clone.clone(),
                replies: Default::default(),
            };
            let mut recv_buf = vec![0u8; 8192];
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    _ = initial_burst.tick(), if burst_left > 0 => {
                        burst_left -= 1;
                        emit_beacon_tick(
                            &udp,
                            multicast_addr,
                            discovery_port,
                            &vis_clone,
                            &nick_clone,
                            &port_clone,
                            &ephem_clone,
                            &store,
                            &receiver.routes,
                        ).await;
                    }
                    _ = interval.tick() => {
                        hints.expire();
                        receiver.routes=local_routes();
                        // DHCP can replace or remove a Wi-Fi address at any
                        // tick. Never remember a failed multicast join.
                        joined_ifaces.retain(|ip| {
                            if receiver.routes.iter().any(|r|r.ip==*ip){return true;}
                            let _=udp.leave_multicast_v4(multicast_addr,*ip);
                            false
                        });
                        for iface in &receiver.routes {
                            if !joined_ifaces.contains(&iface.ip) &&
                                udp.join_multicast_v4(multicast_addr,iface.ip).is_ok() {
                                joined_ifaces.insert(iface.ip);
                            }
                        }

                        emit_beacon_tick(
                            &udp,
                            multicast_addr,
                            discovery_port,
                            &vis_clone,
                            &nick_clone,
                            &port_clone,
                            &ephem_clone,
                            &store,
                            &receiver.routes,
                        ).await;

                        let now = now_unix_secs();
                        let mut map = devs_clone.lock().unwrap();
                        map.retain(|_, d| now - d.last_seen_unix <= DEVICE_STALE_SECS);
                    }
                    recv_res = udp.recv_from(&mut recv_buf) => {
                        if let Ok((n, remote)) = recv_res {
                            // Point-to-point reply to a user-confirmed invitation.
                            // Independent of the public directory and its visibility.
                            if hints.accept(&recv_buf[..n],remote.ip()) { continue; }
                            if let Some(reply)=receiver.ingest(&recv_buf[..n],remote.ip()) {
                                // Ignore the ephemeral source port and never interpret
                                // an advertised transfer port as a UDP destination.
                                let to=SocketAddr::new(remote.ip(),discovery_port);
                                let _=udp.try_send_to(&reply,to);
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            hotspot,
            ephemeral_id,
            visibility,
            nickname,
            https_port,
            devices,
            warning: None,
            shutdown_tx: Some(shutdown_tx),
            join_handle: Some(join_handle),
        })
    }

    /// Create an inactive discovery placeholder when UDP binding is blocked by OS/sandbox,
    /// allowing the core engine to remain initialized and surface a diagnostic warning.
    pub fn inactive(
        initial_visibility: VisibilityMode,
        initial_nickname: String,
        initial_https_port: u16,
        warning: String,
    ) -> Self {
        let mut id_bytes = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut id_bytes);
        Self {
            hotspot: Inbox::default(),
            ephemeral_id: hex::encode(id_bytes),
            visibility: Arc::new(RwLock::new(initial_visibility)),
            nickname: Arc::new(RwLock::new(initial_nickname)),
            https_port: Arc::new(RwLock::new(initial_https_port)),
            devices: Arc::new(Mutex::new(HashMap::new())),
            warning: Some(warning),
            shutdown_tx: None,
            join_handle: None,
        }
    }

    pub fn warning(&self) -> Option<String> {
        self.warning.clone()
    }

    pub fn devices_handle(&self) -> Arc<Mutex<HashMap<String, DiscoveredDevice>>> {
        self.devices.clone()
    }

    pub fn ephemeral_id(&self) -> &str {
        &self.ephemeral_id
    }

    pub fn set_visibility(&self, mode: VisibilityMode) {
        *self.visibility.write().unwrap() = mode;
        self.devices.lock().unwrap().retain(|_, v| visible(mode, v));
    }

    pub fn visibility(&self) -> VisibilityMode {
        *self.visibility.read().unwrap()
    }

    pub fn set_nickname(&self, name: String) {
        *self.nickname.write().unwrap() = name;
    }

    pub fn set_https_port(&self, port: u16) {
        *self.https_port.write().unwrap() = port;
    }

    /// Return nearby devices sorted with trusted peers first, then alphabetically.
    pub fn list_devices(&self) -> Vec<DiscoveredDevice> {
        let now = now_unix_secs();
        let mode = self.visibility();
        let mut map = self.devices.lock().unwrap();
        map.retain(|_, d| visible(mode, d) && now - d.last_seen_unix <= DEVICE_STALE_SECS);
        let mut list: Vec<DiscoveredDevice> = map.values().cloned().collect();
        list.sort_by(|a, b| {
            b.trusted
                .cmp(&a.trusted)
                .then_with(|| a.nickname.cmp(&b.nickname))
        });
        list
    }

    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(h) = self.join_handle.take() {
            let _ = h.await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn emit_beacon_tick(
    udp: &UdpSocket,
    multicast_addr: Ipv4Addr,
    discovery_port: u16,
    visibility: &RwLock<VisibilityMode>,
    nickname: &RwLock<String>,
    https_port: &RwLock<u16>,
    ephemeral_id: &str,
    store: &StateStore,
    routes: &[LanRoute],
) {
    let mode = *visibility.read().unwrap();
    let nick = nickname.read().unwrap().clone();
    let hp = *https_port.read().unwrap();
    let peers = store.list_paired_peers().unwrap_or_default();
    let now = now_unix_secs();

    let Some(beacon) = build_beacon(mode, ephemeral_id, &nick, hp, &peers, now) else {
        return;
    };
    let Ok(payload) = serde_json::to_vec(&beacon) else {
        return;
    };

    let target_mcast = SocketAddr::V4(SocketAddrV4::new(multicast_addr, discovery_port));
    let target_bcast = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, discovery_port));

    // Default socket send (also covers sandbox/loopback tests).
    let _ = udp.send_to(&payload, target_mcast).await;
    let _ = udp.send_to(&payload, target_bcast).await;

    // Multi-NIC send: explicitly emit multicast + directed subnet broadcast on EVERY active IPv4 NIC.
    for iface in routes.iter().copied().map(LanRoute::interface).take(16) {
        let Ok(sock) = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)) else {
            continue;
        };
        let _ = sock.set_broadcast(true);
        if sock
            .bind(&SocketAddr::V4(SocketAddrV4::new(iface.ip, 0)).into())
            .is_err()
        {
            continue;
        }
        let _ = sock.set_multicast_if_v4(&iface.ip);
        let _ = sock.set_multicast_ttl_v4(2);
        let _ = sock.send_to(&payload, &target_mcast.into());
        if let Some(subnet_bcast) = iface.broadcast {
            let subnet_target = SocketAddr::V4(SocketAddrV4::new(subnet_bcast, discovery_port));
            let _ = sock.send_to(&payload, &subnet_target.into());
        }
        let _ = sock.send_to(&payload, &target_bcast.into());
    }
}

fn bind_reusable_udp(
    port: u16,
    multicast_addr: Ipv4Addr,
) -> Result<(std::net::UdpSocket, HashSet<Ipv4Addr>)> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_reuse_address(true)?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let optval: libc::c_int = 1;
        unsafe {
            let _ = libc::setsockopt(
                sock.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_REUSEPORT,
                (&optval as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
    let _ = sock.set_broadcast(true);
    sock.bind(&SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)).into())?;

    let mut joined = HashSet::new();
    let ifaces = enumerate_local_ipv4_interfaces();
    for iface in &ifaces {
        if sock.join_multicast_v4(&multicast_addr, &iface.ip).is_ok() {
            joined.insert(iface.ip);
        }
    }
    // Also join on default route / localhost fallback so single-host & sandbox tests always work.
    if sock
        .join_multicast_v4(&multicast_addr, &Ipv4Addr::UNSPECIFIED)
        .is_err()
        && joined.is_empty()
    {
        let _ = sock.join_multicast_v4(&multicast_addr, &Ipv4Addr::LOCALHOST);
        let _ = sock.set_multicast_if_v4(&Ipv4Addr::LOCALHOST);
    }
    let _ = sock.set_multicast_loop_v4(true);
    sock.set_nonblocking(true)?;
    Ok((sock.into(), joined))
}

fn visible(mode: VisibilityMode, d: &DiscoveredDevice) -> bool {
    mode == VisibilityMode::Everyone || (mode == VisibilityMode::TrustedOnly && d.trusted)
}
