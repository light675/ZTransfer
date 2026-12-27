// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! A short-lived observer for the one explicit Windows join request.
//! Only ACM events matching our exact interface and invitation SSID count.
//! Neither an association nor a lease is proof of peer identity.
use std::{
    ffi::c_void,
    mem::{offset_of, size_of},
    ptr,
    sync::Mutex,
};
use windows_sys::{
    core::GUID,
    Win32::{
        Foundation::{ERROR_SUCCESS, HANDLE},
        NetworkManagement::WiFi::{
            wlan_notification_acm_connection_complete as COMPLETE,
            wlan_notification_acm_disconnected as DISCONNECTED,
            wlan_notification_acm_scan_complete as SCANNED,
            wlan_notification_acm_scan_fail as SCAN_FAILED, WlanRegisterNotification,
            L2_NOTIFICATION_DATA, WLAN_CONNECTION_NOTIFICATION_DATA as Data,
            WLAN_NOTIFICATION_SOURCE_ACM, WLAN_REASON_CODE_KEY_MISMATCH,
            WLAN_REASON_CODE_NETWORK_NOT_AVAILABLE, WLAN_REASON_CODE_NOT_VISIBLE,
            WLAN_REASON_CODE_SUCCESS, WLAN_REASON_CODE_USER_CANCELLED,
        },
    },
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Association {
    Requested,
    Joined,
    Missing,
    KeyMismatch,
    Cancelled,
    Failed,
    Lost,
}

struct Watch {
    id: usize,
    interface: GUID,
    name: String,
    state: Association,
    scan: Option<std::sync::mpsc::SyncSender<bool>>,
}

// Windows callbacks may arrive during retry or shutdown. Send an opaque,
// never-reused number through the context argument, not a Rust pointer.
// No OS or controller call is made with this private mutex held.
struct Registry {
    last: usize,
    watches: Vec<Watch>,
}

static ACTIVE: Mutex<Registry> = Mutex::new(Registry {
    last: 0,
    watches: Vec::new(),
});

pub(super) struct Subscription(usize);
impl Subscription {
    fn insert(interface: GUID, ssid: &str) -> Option<Self> {
        let mut registry = ACTIVE.lock().ok()?;
        let id = registry.last.checked_add(1)?;
        registry.last = id;
        registry.watches.push(Watch {
            id,
            interface,
            name: ssid.to_owned(),
            state: Association::Requested,
            scan: None,
        });
        Some(Self(id))
    }

    pub(super) fn register(handle: HANDLE, interface: GUID, ssid: &str) -> Option<Self> {
        let ticket = Self::insert(interface, ssid)?;
        // SAFETY: a live WLAN client is owned by the caller. The callback
        // only uses the numeric ticket and never dereferences its context.
        let rc = unsafe {
            WlanRegisterNotification(
                handle,
                WLAN_NOTIFICATION_SOURCE_ACM,
                0,
                Some(event),
                ticket.0 as *const c_void,
                ptr::null(),
                ptr::null_mut(),
            )
        };
        (rc == ERROR_SUCCESS).then_some(ticket)
    }

    pub(super) fn scan_channel(&self) -> Option<std::sync::mpsc::Receiver<bool>> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let mut registry = ACTIVE.lock().ok()?;
        let watch = registry.watches.iter_mut().find(|w| w.id == self.0)?;
        watch.scan = Some(tx);
        Some(rx)
    }

    pub(super) fn state(&self) -> Association {
        ACTIVE
            .lock()
            .ok()
            .and_then(|list| {
                list.watches
                    .iter()
                    .find(|v| v.id == self.0)
                    .map(|v| v.state)
            })
            .unwrap_or(Association::Requested)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Ok(mut list) = ACTIVE.lock() {
            list.watches.retain(|v| v.id != self.0);
        }
    }
}

fn same_adapter(a: GUID, b: GUID) -> bool {
    (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
}

unsafe extern "system" fn event(raw: *mut L2_NOTIFICATION_DATA, context: *mut c_void) {
    // SAFETY: WLAN supplies a notification header valid for this call.
    let Some(info) = (unsafe { raw.as_ref() }) else {
        return;
    };
    if info.NotificationSource != WLAN_NOTIFICATION_SOURCE_ACM
        || !matches!(
            info.NotificationCode as i32,
            COMPLETE | DISCONNECTED | SCANNED | SCAN_FAILED
        )
    {
        return;
    }
    let Ok(mut list) = ACTIVE.lock() else { return };
    let Some(watch) = list.watches.iter_mut().find(|w| w.id == context as usize) else {
        return;
    };
    if !same_adapter(watch.interface, info.InterfaceGuid) {
        return;
    }
    let code = info.NotificationCode as i32;
    if matches!(code, SCANNED | SCAN_FAILED) {
        if let Some(channel) = &watch.scan {
            let _ = channel.try_send(code == SCANNED);
        }
        return;
    }
    if info.pData.is_null()
        || (info.dwDataSize as usize) < offset_of!(Data, wlanReasonCode) + size_of::<u32>()
    {
        return;
    }
    let p = info.pData.cast::<Data>();
    // SAFETY: for the two ACM codes above the data starts with a connection
    // notification. Check the fixed prefix above. Ignore the profile and
    // variable XML tail, and never copy data from other networks.
    let (len, name, reason) = unsafe {
        (
            ptr::addr_of!((*p).dot11Ssid.uSSIDLength).read_unaligned() as usize,
            ptr::addr_of!((*p).dot11Ssid.ucSSID).cast::<u8>(),
            ptr::addr_of!((*p).wlanReasonCode).read_unaligned(),
        )
    };
    if len == 0 || len > 32 || len != watch.name.len() {
        return;
    }
    // SAFETY: the prefix includes all 32 bytes of dot11Ssid.ucSSID.
    if unsafe { std::slice::from_raw_parts(name, len) } != watch.name.as_bytes() {
        return;
    }
    if info.NotificationCode as i32 == DISCONNECTED {
        if watch.state == Association::Joined {
            watch.state = Association::Lost;
        }
        return;
    }
    watch.state = match reason {
        WLAN_REASON_CODE_SUCCESS => Association::Joined,
        WLAN_REASON_CODE_NETWORK_NOT_AVAILABLE | WLAN_REASON_CODE_NOT_VISIBLE => {
            Association::Missing
        }
        WLAN_REASON_CODE_KEY_MISMATCH => Association::KeyMismatch,
        WLAN_REASON_CODE_USER_CANCELLED => Association::Cancelled,
        _ => Association::Failed,
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADAPTER: GUID = GUID {
        data1: 73,
        data2: 1,
        data3: 2,
        data4: [3; 8],
    };
    const NAME: &str = "DIRECT-T6-ZTransfer-ABCDEF";

    fn deliver(id: usize, modify: impl FnOnce(&mut L2_NOTIFICATION_DATA, &mut Data)) {
        // SAFETY: this Windows ABI record contains only integral fields.
        let mut details: Data = unsafe { std::mem::zeroed() };
        details.dot11Ssid.uSSIDLength = NAME.len() as u32;
        details.dot11Ssid.ucSSID[..NAME.len()].copy_from_slice(NAME.as_bytes());
        let mut info = L2_NOTIFICATION_DATA {
            NotificationSource: WLAN_NOTIFICATION_SOURCE_ACM,
            NotificationCode: COMPLETE as u32,
            InterfaceGuid: ADAPTER,
            dwDataSize: size_of::<Data>() as u32,
            pData: ptr::addr_of_mut!(details).cast(),
        };
        modify(&mut info, &mut details);
        // SAFETY: both records live across this direct callback invocation.
        unsafe { event(&mut info, id as *mut c_void) };
    }

    #[test]
    fn scan_callbacks_only_wake_the_matching_adapter_and_never_mark_it_connected() {
        for (code, success) in [(SCANNED, true), (SCAN_FAILED, false)] {
            let t = Subscription::insert(ADAPTER, NAME).unwrap();
            let rx = t.scan_channel().unwrap();
            deliver(t.0, |n, _| {
                n.NotificationCode = code as u32;
                n.InterfaceGuid.data1 += 1;
            });
            assert!(rx.try_recv().is_err());
            deliver(t.0, |n, _| {
                n.NotificationCode = code as u32;
                n.pData = ptr::null_mut();
                n.dwDataSize = 0;
            });
            assert_eq!(rx.try_recv().ok(), Some(success));
            assert_eq!(t.state(), Association::Requested);
        }
    }

    #[test]
    fn only_exact_completed_associations_change_the_matching_ticket() {
        let t = Subscription::insert(ADAPTER, NAME).unwrap();
        deliver(t.0, |n, _| n.NotificationSource = 0);
        deliver(t.0, |n, _| n.NotificationCode = 0);
        deliver(t.0, |n, _| n.InterfaceGuid.data1 += 1);
        deliver(t.0, |n, _| {
            n.dwDataSize = offset_of!(Data, wlanReasonCode) as u32
        });
        deliver(t.0, |n, _| n.pData = ptr::null_mut());
        deliver(t.0, |_, d| d.dot11Ssid.ucSSID[5] ^= 1);
        deliver(t.0, |_, d| d.dot11Ssid.uSSIDLength = u32::MAX);
        assert_eq!(t.state(), Association::Requested);
        deliver(t.0, |_, _| {});
        assert_eq!(t.state(), Association::Joined);
        deliver(t.0, |n, _| n.NotificationCode = DISCONNECTED as u32);
        assert_eq!(t.state(), Association::Lost);
        let stale = t.0;
        drop(t);
        let fresh = Subscription::insert(ADAPTER, NAME).unwrap();
        deliver(stale, |_, _| {});
        assert_eq!(fresh.state(), Association::Requested);
    }

    #[test]
    fn expose_only_a_small_set_of_failure_categories() {
        let t = Subscription::insert(ADAPTER, NAME).unwrap();
        for (code, expected) in [
            (WLAN_REASON_CODE_KEY_MISMATCH, Association::KeyMismatch),
            (WLAN_REASON_CODE_NETWORK_NOT_AVAILABLE, Association::Missing),
            (WLAN_REASON_CODE_NOT_VISIBLE, Association::Missing),
            (WLAN_REASON_CODE_USER_CANCELLED, Association::Cancelled),
            (u32::MAX, Association::Failed),
        ] {
            deliver(t.0, |_, d| d.wlanReasonCode = code);
            deliver(t.0, |n, _| n.NotificationCode = DISCONNECTED as u32);
            assert_eq!(t.state(), expected);
            assert!(!serde_json::to_string(&t.state()).unwrap().contains(NAME));
        }
    }
}
