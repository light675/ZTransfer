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
    if beacon.v != 2 || beacon.ephemeral_id == local_ephemeral_id || beacon.https_port == 0 {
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
            id: format!("trusted:{}", &peer.peer_fingerprint[..16]),
            nickname: peer.display_name.clone(),
            host: sender_ip.to_string(),
            port: beacon.https_port,
            trusted: true,
            trusted_fingerprint: Some(peer.peer_fingerprint.clone()),
            last_seen_unix: now_unix,
        }),
        (VisibilityMode::Everyone, None) => Some(DiscoveredDevice {
            id: format!("ephem:{}", beacon.ephemeral_id),
            nickname: beacon
                .nickname
                .clone()
                .unwrap_or_else(|| "附近设备".to_string()),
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

/// Enumerate active non-loopback, non-link-local IPv4 interfaces on this device.
#[cfg(unix)]
pub fn enumerate_local_ipv4_interfaces() -> Vec<LocalIpv4Interface> {
    let mut out = Vec::new();
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut ifap) } != 0 || ifap.is_null() {
        return out;
    }
    let mut cur = ifap;
    while !cur.is_null() {
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;
        let flags = ifa.ifa_flags as i32;
        let is_up = (flags & libc::IFF_UP) != 0;
        let is_loopback = (flags & libc::IFF_LOOPBACK) != 0;
        if !is_up || is_loopback || ifa.ifa_addr.is_null() {
            continue;
        }
        let sa_family = unsafe { (*ifa.ifa_addr).sa_family } as i32;
        if sa_family != libc::AF_INET {
            continue;
        }
        let sin = unsafe { &*(ifa.ifa_addr.cast::<libc::sockaddr_in>()) };
        let ip = Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes());
        if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() {
            continue;
        }
        let broadcast = if !ifa.ifa_netmask.is_null() {
            let mask_sin = unsafe { &*(ifa.ifa_netmask.cast::<libc::sockaddr_in>()) };
            let mask = u32::from(Ipv4Addr::from(mask_sin.sin_addr.s_addr.to_ne_bytes()));
            if mask != 0 && mask != u32::MAX {
                Some(Ipv4Addr::from(u32::from(ip) | !mask))
            } else {
                None
            }
        } else {
            None
        };
        if !out.iter().any(|x: &LocalIpv4Interface| x.ip == ip) {
            out.push(LocalIpv4Interface { ip, broadcast });
        }
    }
    unsafe { libc::freeifaddrs(ifap) };
    out
}

/// Enumerate active non-loopback, non-link-local IPv4 interfaces on Windows.
#[cfg(windows)]
pub fn enumerate_local_ipv4_interfaces() -> Vec<LocalIpv4Interface> {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    let mut out = Vec::new();
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut buf_len: u32 = 16 * 1024;
    let mut aligned_buf = vec![0u64; (buf_len as usize).div_ceil(8)];

    let mut rc = unsafe {
        GetAdaptersAddresses(
            u32::from(AF_INET),
            flags,
            std::ptr::null(),
            aligned_buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
            &mut buf_len,
        )
    };
    if rc == ERROR_BUFFER_OVERFLOW {
        aligned_buf.resize((buf_len as usize).div_ceil(8), 0);
        rc = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_INET),
                flags,
                std::ptr::null(),
                aligned_buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &mut buf_len,
            )
        };
    }
    if rc != ERROR_SUCCESS {
        return out;
    }

    let mut cur = aligned_buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !cur.is_null() {
        let adapter = unsafe { &*cur };
        cur = adapter.Next;
        if adapter.OperStatus != IfOperStatusUp {
            continue;
        }
        let mut ua = adapter.FirstUnicastAddress;
        while !ua.is_null() {
            let item = unsafe { &*ua };
            ua = item.Next;
            if item.Address.lpSockaddr.is_null()
                || (item.Address.iSockaddrLength as usize) < std::mem::size_of::<SOCKADDR_IN>()
            {
                continue;
            }
            let sin = unsafe { &*(item.Address.lpSockaddr.cast::<SOCKADDR_IN>()) };
            if sin.sin_family != AF_INET {
                continue;
            }
            let ip = Ipv4Addr::from(unsafe { sin.sin_addr.S_un.S_addr }.to_ne_bytes());
            if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() {
                continue;
            }
            let prefix = item.OnLinkPrefixLength;
            let broadcast = if (1..=30).contains(&prefix) {
                let mask = !0u32 << (32 - prefix);
                Some(Ipv4Addr::from(u32::from(ip) | !mask))
            } else {
                None
            };
            if !out.iter().any(|x: &LocalIpv4Interface| x.ip == ip) {
                out.push(LocalIpv4Interface { ip, broadcast });
            }
        }
    }
    out
}

#[cfg(not(any(unix, windows)))]
pub fn enumerate_local_ipv4_interfaces() -> Vec<LocalIpv4Interface> {
    Vec::new()
}

/// Live background LAN discovery service (multi-NIC UDP multicast + directed subnet broadcast).
pub struct LanDiscoveryService {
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

        let join_handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(2));
            let mut initial_burst = tokio::time::interval(Duration::from_millis(120));
            let mut burst_left: u8 = 3;
            let mut joined_ifaces: HashSet<Ipv4Addr> = initial_joined;
            let mut tick_count: u64 = 0;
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
                        ).await;
                    }
                    _ = interval.tick() => {
                        tick_count = tick_count.wrapping_add(1);
                        // Re-join multicast on any newly up Wi-Fi / LAN interface every ~10 seconds.
                        if tick_count % 5 == 0 {
                            for iface in enumerate_local_ipv4_interfaces() {
                                if joined_ifaces.insert(iface.ip) {
                                    let _ = udp.join_multicast_v4(multicast_addr, iface.ip);
                                }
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
                        ).await;

                        let now = now_unix_secs();
                        let mut map = devs_clone.lock().unwrap();
                        map.retain(|_, d| now - d.last_seen_unix <= DEVICE_STALE_SECS);
                    }
                    recv_res = udp.recv_from(&mut recv_buf) => {
                        if let Ok((n, remote)) = recv_res {
                            if let Ok(beacon) = serde_json::from_slice::<DiscoveryBeacon>(&recv_buf[..n]) {
                                let peers = store.list_paired_peers().unwrap_or_default();
                                let now = now_unix_secs();
                                if let Some(dev) = evaluate_beacon(&beacon, remote.ip(), &ephem_clone, &peers, now) {
                                    let mut map = devs_clone.lock().unwrap();
                                    // Avoid overwriting a real LAN IP with a loopback echo of the same peer.
                                    let replace = !matches!(
                                        map.get(&dev.id),
                                        Some(existing)
                                            if remote.ip().is_loopback()
                                                && existing.host != "127.0.0.1"
                                    );
                                    if replace {
                                        map.insert(dev.id.clone(), dev);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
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
        let mut map = self.devices.lock().unwrap();
        map.retain(|_, d| now - d.last_seen_unix <= DEVICE_STALE_SECS);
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
    let ifaces = enumerate_local_ipv4_interfaces();
    for iface in ifaces.into_iter().take(16) {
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
