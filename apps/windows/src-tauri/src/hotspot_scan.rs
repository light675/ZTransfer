// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Probe one app-generated SSID on the user's only Wi-Fi adapter. The caller
//! never receives the SSID, BSSIDs, profiles, keys or neighboring networks.
use super::events::Subscription;
use super::wlan::Wlan;
use std::{ptr, time::Duration};
use windows_sys::{
    core::GUID,
    Win32::{
        Foundation::{ERROR_ACCESS_DENIED, ERROR_SUCCESS, HANDLE},
        NetworkManagement::WiFi::{
            dot11_BSS_type_infrastructure, WlanFreeMemory, WlanGetAvailableNetworkList, WlanScan,
            DOT11_AUTH_ALGO_RSNA_PSK, DOT11_CIPHER_ALGO_CCMP, DOT11_SSID, WLAN_AVAILABLE_NETWORK,
            WLAN_AVAILABLE_NETWORK_CONNECTED, WLAN_AVAILABLE_NETWORK_LIST,
        },
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Scan {
    Searching,
    Found,
    AlreadyJoined,
    Busy,
    Denied,
    Multiple,
    Unavailable,
    Incompatible,
}

impl Scan {
    pub(super) fn error(code: u32) -> Self {
        if code == ERROR_ACCESS_DENIED {
            Self::Denied
        } else {
            Self::Unavailable
        }
    }
}

fn target(name: &str) -> Option<DOT11_SSID> {
    if name.is_empty() || name.len() > 32 || name.as_bytes().contains(&0) {
        return None;
    }
    let mut ssid = DOT11_SSID {
        uSSIDLength: name.len() as u32,
        ucSSID: [0; 32],
    };
    ssid.ucSSID[..name.len()].copy_from_slice(name.as_bytes());
    Some(ssid)
}

fn classify(name: &str, rows: &[WLAN_AVAILABLE_NETWORK]) -> Scan {
    let mut answer = Scan::Searching;
    for row in rows {
        let s = &row.dot11Ssid;
        if s.ucSSID.get(..s.uSSIDLength as usize) != Some(name.as_bytes())
            || row.uNumberOfBssids == 0
        {
            continue;
        }
        let connected = row.dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED != 0;
        if answer != Scan::Searching
            || row.uNumberOfBssids != 1
            || row.dot11BssType != dot11_BSS_type_infrastructure
            || row.bSecurityEnabled == 0
            || (!connected && row.bNetworkConnectable == 0)
            || row.dot11DefaultAuthAlgorithm != DOT11_AUTH_ALGO_RSNA_PSK
            || row.dot11DefaultCipherAlgorithm != DOT11_CIPHER_ALGO_CCMP
        {
            return Scan::Incompatible;
        }
        answer = if connected {
            Scan::AlreadyJoined
        } else {
            Scan::Found
        };
    }
    answer
}

pub(super) fn available(handle: HANDLE, id: &GUID, name: &str) -> Scan {
    let mut list: *mut WLAN_AVAILABLE_NETWORK_LIST = ptr::null_mut();
    // SAFETY: the WLAN handle and GUID remain valid until this call returns.
    let rc = unsafe { WlanGetAvailableNetworkList(handle, id, 0, ptr::null(), &mut list) };
    if rc != ERROR_SUCCESS || list.is_null() {
        return Scan::error(rc);
    }
    // SAFETY: this is the OS-allocated variable-size array. Read only the
    // counted entries while the allocation is live. No pointers escape.
    unsafe {
        let n = (*list).dwNumberOfItems as usize;
        let result = match n {
            0 => Scan::Searching,
            1..=4096 => {
                let start = ptr::addr_of!((*list).Network).cast::<WLAN_AVAILABLE_NETWORK>();
                classify(name, std::slice::from_raw_parts(start, n))
            }
            _ => Scan::Unavailable,
        };
        WlanFreeMemory(list.cast());
        result
    }
}

pub(super) fn find(name: &str) -> Scan {
    let Some(ssid) = target(name) else {
        return Scan::Unavailable;
    };
    let (handle, id) = match Wlan::single() {
        Ok(pair) => pair,
        Err(error) => return error,
    };
    // Register first so fast completion cannot be missed. No controller
    // lock spans the Windows permission prompt, radio scan or timeout.
    let watcher = Subscription::register(handle.0, id, name);
    let done = watcher.as_ref().and_then(Subscription::scan_channel);
    // SAFETY: only this offer's bounded SSID is supplied, with no extra data.
    let rc = unsafe { WlanScan(handle.0, &id, &ssid, ptr::null(), ptr::null()) };
    if rc != ERROR_SUCCESS {
        return Scan::error(rc);
    }
    let timeout = Duration::from_secs(4);
    if let Some(receiver) = done {
        if receiver.recv_timeout(timeout) == Ok(false) {
            return Scan::Busy;
        }
    } else {
        std::thread::sleep(timeout);
    }
    available(handle.0, &id, name)
}

#[cfg(test)]
mod tests {
    use super::*;
    const NAME: &str = "DIRECT-F5-ZTransfer-ABC456";

    fn row(name: &str) -> WLAN_AVAILABLE_NETWORK {
        // SAFETY: all fields of this OS structure are integers or integer arrays.
        let mut r: WLAN_AVAILABLE_NETWORK = unsafe { std::mem::zeroed() };
        r.dot11Ssid = target(name).unwrap();
        r.dot11BssType = dot11_BSS_type_infrastructure;
        r.bSecurityEnabled = 1;
        r.dot11DefaultAuthAlgorithm = DOT11_AUTH_ALGO_RSNA_PSK;
        r.dot11DefaultCipherAlgorithm = DOT11_CIPHER_ALGO_CCMP;
        r.bNetworkConnectable = 1;
        r.uNumberOfBssids = 1;
        r
    }

    #[test]
    fn only_the_full_case_sensitive_generated_ssid_counts() {
        let mut broken = row(NAME);
        broken.dot11Ssid.uSSIDLength = 120;
        let other = [
            row("DIRECT-F5-ZTransfer-ABC45"),
            row(&NAME.to_lowercase()),
            row(&format!("{NAME}X")),
            broken,
        ];
        assert_eq!(classify(NAME, &other), Scan::Searching);
        assert_eq!(classify(NAME, &[row("unrelated"), row(NAME)]), Scan::Found);
        assert!(target("").is_none());
        assert!(target(&"x".repeat(33)).is_none());
        assert!(target("name\0").is_none());
    }

    #[test]
    fn no_open_weak_ambiguous_or_missing_access_point() {
        for bad in 0..6 {
            let mut r = row(NAME);
            match bad {
                0 => r.bSecurityEnabled = 0,
                1 => r.dot11DefaultAuthAlgorithm = 1,
                2 => r.dot11DefaultCipherAlgorithm = 2,
                3 => r.dot11BssType = 2,
                4 => r.uNumberOfBssids = 2,
                _ => r.bNetworkConnectable = 0,
            }
            assert_eq!(classify(NAME, &[r]), Scan::Incompatible);
            assert_eq!(classify(NAME, &[row(NAME), r]), Scan::Incompatible);
        }
        let mut absent = row(NAME);
        absent.uNumberOfBssids = 0;
        assert_eq!(classify(NAME, &[absent]), Scan::Searching);
        assert_eq!(classify(NAME, &[row(NAME), row(NAME)]), Scan::Incompatible);
    }

    #[test]
    fn availability_does_not_mean_paired_and_denial_is_actionable() {
        assert_eq!(Scan::error(ERROR_ACCESS_DENIED), Scan::Denied);
        assert_eq!(Scan::error(12345), Scan::Unavailable);
        let mut joined = row(NAME);
        joined.dwFlags = WLAN_AVAILABLE_NETWORK_CONNECTED;
        assert_eq!(classify(NAME, &[joined]), Scan::AlreadyJoined);
        assert_eq!(serde_json::to_string(&Scan::Found).unwrap(), "\"found\"");
        assert_eq!(
            serde_json::to_string(&Scan::AlreadyJoined).unwrap(),
            "\"already_joined\""
        );
    }
}
