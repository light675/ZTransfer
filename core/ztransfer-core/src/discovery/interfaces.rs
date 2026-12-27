// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Read-only interface inventory. No socket probes, adapter names or network
//! identifiers are needed to prioritize local QR endpoints.

use super::LocalIpv4Interface;
use std::net::Ipv4Addr;

#[derive(Clone, Copy, Debug)]
pub(crate) struct LanRoute {
    pub(crate) ip: Ipv4Addr,
    pub(crate) prefix: Option<u8>,
    pub(crate) preferred: bool,
}

impl LanRoute {
    fn mask(self) -> Option<u32> {
        self.prefix
            .filter(|p| (1..=30).contains(p))
            .map(|p| u32::MAX << (32 - p))
    }

    pub(crate) fn same_subnet(self, peer: Ipv4Addr) -> Option<bool> {
        let mask = self.mask()?;
        Some(u32::from(self.ip) & mask == u32::from(peer) & mask)
    }

    pub(super) fn interface(self) -> LocalIpv4Interface {
        let broadcast = self
            .mask()
            .map(|mask| Ipv4Addr::from(u32::from(self.ip) | !mask));
        LocalIpv4Interface {
            ip: self.ip,
            broadcast,
        }
    }
}

pub fn enumerate_local_ipv4_interfaces() -> Vec<LocalIpv4Interface> {
    local_routes()
        .into_iter()
        .map(LanRoute::interface)
        .collect()
}

/// Enumerate active non-loopback, non-link-local IPv4 interfaces on this device.
#[cfg(unix)]
pub(crate) fn local_routes() -> Vec<LanRoute> {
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
        let prefix = if !ifa.ifa_netmask.is_null() {
            let mask_sin = unsafe { &*(ifa.ifa_netmask.cast::<libc::sockaddr_in>()) };
            let mask = u32::from(Ipv4Addr::from(mask_sin.sin_addr.s_addr.to_ne_bytes()));
            let ones = mask.leading_ones();
            (mask.count_ones() == ones).then_some(ones as u8)
        } else {
            None
        };
        if !out.iter().any(|x: &LanRoute| x.ip == ip) {
            out.push(LanRoute {
                ip,
                prefix,
                preferred: flags & libc::IFF_BROADCAST != 0,
            });
        }
    }
    unsafe { libc::freeifaddrs(ifap) };
    out
}

/// Enumerate active non-loopback, non-link-local IPv4 interfaces on Windows.
#[cfg(windows)]
pub(crate) fn local_routes() -> Vec<LanRoute> {
    windows_routes(|_, _| {})
}

#[cfg(windows)]
pub(crate) fn wifi_leases() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    let mut leases = Vec::new();
    windows_routes(|local, dhcp| leases.push((local, dhcp)));
    leases
}

#[cfg(windows)]
fn windows_routes(mut lease: impl FnMut(Ipv4Addr, Ipv4Addr)) -> Vec<LanRoute> {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST,
        GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, IF_TYPE_IEEE80211,
        IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    let mut out = Vec::new();
    let flags = GAA_FLAG_INCLUDE_GATEWAYS
        | GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER;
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
            let prefix = Some(item.OnLinkPrefixLength);
            let dhcp = &adapter.Dhcpv4Server;
            if adapter.IfType == IF_TYPE_IEEE80211
                && !dhcp.lpSockaddr.is_null()
                && dhcp.iSockaddrLength >= std::mem::size_of::<SOCKADDR_IN>() as i32
            {
                // SAFETY: the address belongs to this live adapters buffer and
                // the length above includes a complete IPv4 sockaddr.
                let server = unsafe { &*dhcp.lpSockaddr.cast::<SOCKADDR_IN>() };
                if server.sin_family == AF_INET {
                    let address =
                        Ipv4Addr::from(unsafe { server.sin_addr.S_un.S_addr }.to_ne_bytes());
                    lease(ip, address);
                }
            }
            // Keep other NICs as candidates. Hosted hotspots often have no gateway.
            let preferred =
                adapter.IfType == IF_TYPE_IEEE80211 || !adapter.FirstGatewayAddress.is_null();
            if !out.iter().any(|x: &LanRoute| x.ip == ip) {
                out.push(LanRoute {
                    ip,
                    prefix,
                    preferred,
                });
            }
        }
    }
    out
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn local_routes() -> Vec<LanRoute> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnet_and_broadcast_follow_the_real_mask() {
        let mut net = LanRoute {
            ip: Ipv4Addr::new(10, 12, 63, 2),
            prefix: Some(20),
            preferred: true,
        };
        assert_eq!(
            net.interface().broadcast,
            Some(Ipv4Addr::new(10, 12, 63, 255))
        );
        assert_eq!(net.same_subnet(Ipv4Addr::new(10, 12, 48, 8)), Some(true));
        assert_eq!(net.same_subnet(Ipv4Addr::new(10, 12, 47, 9)), Some(false));
        for prefix in [None, Some(0), Some(31), Some(32), Some(255)] {
            net.prefix = prefix;
            assert_eq!(net.interface().broadcast, None);
            assert_eq!(net.same_subnet(net.ip), None);
        }
    }
}
