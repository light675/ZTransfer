// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Temporary Wi-Fi only, with no Internet sharing or retained WLAN profile.
//! No radio call is made while the normal LAN screen is in use.
use super::clients::{Clients, Consent};
use super::events::{Association, Subscription};
use super::scan::{self, Scan};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};
use windows_hotspot::{
    core::HSTRING,
    Devices::WiFiDirect::{
        WiFiDirectAdvertisementPublisher as Publisher,
        WiFiDirectAdvertisementPublisherStatus as Status,
    },
    Security::Credentials::PasswordCredential,
    Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
};
use windows_sys::Win32::{
    Foundation::{ERROR_SUCCESS, HANDLE},
    NetworkManagement::WiFi::{
        dot11_BSS_type_infrastructure, wlan_connection_mode_temporary_profile,
        wlan_interface_state_connected, wlan_interface_state_disconnected, WlanCloseHandle,
        WlanConnect, WlanEnumInterfaces, WlanFreeMemory, WlanOpenHandle,
        WLAN_CONNECTION_PARAMETERS, WLAN_INTERFACE_INFO_LIST,
    },
};
use ztransfer_core::qr_pair::hotspot::{Network, WifiJoin};

const UNAVAILABLE: &str =
    "电脑暂时无法创建临时热点。请打开 Wi-Fi，检查是否已开启系统移动热点，或改用手动连接。";
const SELECT_MANUALLY: &str = "请在 Windows 的 Wi-Fi 列表中手动选择手机上的临时热点。";

struct Apartment;
impl Apartment {
    fn open() -> Result<Self, String> {
        // SAFETY: a dedicated worker initializes and balances its own runtime.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(|_| UNAVAILABLE)?;
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: the worker keeps this guard until after all WinRT objects drop.
        unsafe { RoUninitialize() };
    }
}

struct Owned(Publisher);
impl Drop for Owned {
    fn drop(&mut self) {
        let _ = self.0.Stop();
    }
}

fn advertise(net: &Network) -> windows_hotspot::core::Result<Owned> {
    let owner = Owned(Publisher::new()?);
    let adv = owner.0.Advertisement()?;
    adv.SetIsAutonomousGroupOwnerEnabled(true)?;
    let legacy = adv.LegacySettings()?;
    legacy.SetIsEnabled(true)?;
    legacy.SetSsid(&HSTRING::from(net.ssid()))?;
    let key = PasswordCredential::new()?;
    key.SetPassword(&HSTRING::from(net.password()))?;
    legacy.SetPassphrase(&key)?;
    owner.0.Start()?;
    Ok(owner)
}

fn publish(network: &Network) -> Result<Owned, String> {
    let owner = advertise(network).map_err(|_| UNAVAILABLE)?;
    let until = Instant::now() + Duration::from_secs(7);
    while Instant::now() < until {
        match owner.0.Status() {
            Ok(Status::Started) => {
                let name = owner
                    .0
                    .Advertisement()
                    .and_then(|ad| ad.LegacySettings())
                    .and_then(|legacy| legacy.Ssid())
                    .map_err(|_| UNAVAILABLE)?;
                if name.to_string_lossy() != network.ssid() {
                    return Err("系统返回的热点名称不一致，已停止创建".into());
                }
                return Ok(owner);
            }
            Ok(Status::Created) => std::thread::sleep(Duration::from_millis(100)),
            _ => return Err(UNAVAILABLE.into()),
        }
    }
    Err("等待临时热点超时。请检查无线网卡或使用手动连接。".into())
}

/// Dropping this handle only stops the publisher created for this invitation.
pub(super) struct Hosted {
    pub(super) consent: Consent,
    stop: mpsc::Sender<()>,
    running: Arc<AtomicBool>,
}
impl Hosted {
    pub(super) fn start(network: Arc<Network>) -> Result<Self, String> {
        let (stop, rx) = mpsc::channel();
        let (ready, boot) = mpsc::sync_channel(1);
        let running = Arc::new(AtomicBool::new(false));
        let flag = running.clone();
        let consent = Consent::default();
        let prompts = consent.clone();
        std::thread::Builder::new()
            .name("zt-hotspot".into())
            .spawn(move || {
                let _apartment = match Apartment::open() {
                    Ok(a) => a,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                let owner = match publish(&network) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                // Non-Wi-Fi-Direct stations can associate without this event.
                // Some drivers expose a separate connection request.
                let mut clients = Clients::attach(prompts).ok();
                flag.store(true, Ordering::Release);
                if ready.send(Ok(())).is_ok() {
                    while matches!(
                        rx.recv_timeout(Duration::from_millis(220)),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        if let Some(listener) = &mut clients {
                            listener.advance();
                        }
                        if !matches!(owner.0.Status(), Ok(Status::Started)) {
                            break;
                        }
                    }
                }
                flag.store(false, Ordering::Release);
            })
            .map_err(|_| UNAVAILABLE)?;
        boot.recv_timeout(Duration::from_secs(9))
            .map_err(|_| "临时热点启动超时，请检查系统 Wi-Fi")??;
        Ok(Self {
            stop,
            running,
            consent,
        })
    }
    pub(super) fn running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }
}
impl Drop for Hosted {
    fn drop(&mut self) {
        self.consent.disable();
        let _ = self.stop.send(());
    }
}

/// Always generated internally. Do not accept a profile, key or target SSID
/// from the WebView. Temporary Wi-Fi must never replace an existing profile.
fn profile(net: &Network) -> String {
    let ssid = net.ssid();
    let key = net.password();
    // Both values are restricted to ASCII letters, digits and '-'.
    format!(
        r#"<?xml version="1.0"?>
<WLANProfile xmlns="http://www.microsoft.com/networking/WLAN/profile/v1">
<name>{ssid}</name><SSIDConfig><SSID><name>{ssid}</name></SSID></SSIDConfig>
<connectionType>ESS</connectionType><connectionMode>manual</connectionMode>
<MSM><security><authEncryption><authentication>WPA2PSK</authentication>
<encryption>AES</encryption><useOneX>false</useOneX></authEncryption>
<sharedKey><keyType>passPhrase</keyType><protected>false</protected>
<keyMaterial>{key}</keyMaterial></sharedKey></security></MSM></WLANProfile>"#
    )
}

pub(super) struct Wlan(pub(super) HANDLE);
impl Drop for Wlan {
    fn drop(&mut self) {
        // SAFETY: this handle was returned by WlanOpenHandle and is still owned.
        unsafe {
            WlanCloseHandle(self.0, std::ptr::null());
        }
    }
}

impl Wlan {
    pub(super) fn single() -> Result<(Self, windows_sys::core::GUID), Scan> {
        let mut negotiated = 0;
        let mut raw = std::ptr::null_mut();
        // SAFETY: valid out pointers and no reserved options.
        let rc = unsafe { WlanOpenHandle(2, std::ptr::null(), &mut negotiated, &mut raw) };
        if rc != ERROR_SUCCESS || raw.is_null() {
            return Err(Scan::error(rc));
        }
        let handle = Wlan(raw);
        let mut ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        // SAFETY: keep the service open while reading the interface list.
        let rc = unsafe { WlanEnumInterfaces(handle.0, std::ptr::null(), &mut ptr) };
        if rc != ERROR_SUCCESS || ptr.is_null() {
            return Err(Scan::error(rc));
        }
        // SAFETY: copy the only entry, if present. Avoid guessing the
        // adapter when the PC has more than one physical Wi-Fi card.
        let only = unsafe {
            let result = match (*ptr).dwNumberOfItems {
                0 => Err(Scan::Unavailable),
                1 => Ok((*ptr).InterfaceInfo[0]),
                _ => Err(Scan::Multiple),
            };
            WlanFreeMemory(ptr.cast());
            result
        }?;
        if only.isState != wlan_interface_state_connected
            && only.isState != wlan_interface_state_disconnected
        {
            return Err(Scan::Busy);
        }
        Ok((handle, only.InterfaceGuid))
    }
}

/// The monitor reports association separately from device authentication.
/// Automatic attempts recheck the live target after the UI's cancel gate.
fn request_join(net: &Network, automatic: bool) -> Result<Option<Attempt>, String> {
    let (handle, id) = Wlan::single().map_err(|why| match why {
        Scan::Busy => "无线网卡还在切换。请等待几秒，再尝试连接。",
        _ => SELECT_MANUALLY,
    })?;
    if automatic {
        match scan::available(handle.0, &id, net.ssid()) {
            Scan::Found => {}
            Scan::AlreadyJoined => return Ok(None),
            Scan::Incompatible => {
                return Err("同名热点的安全设置已变化。请结束本次连接并重新生成热点码。".into())
            }
            _ => return Err("热点已变化或暂时不可见，已停止自动加入。".into()),
        }
    }
    let wide: Vec<u16> = profile(net).encode_utf16().chain(Some(0)).collect();
    let args = WLAN_CONNECTION_PARAMETERS {
        wlanConnectionMode: wlan_connection_mode_temporary_profile,
        strProfile: wide.as_ptr(),
        pDot11Ssid: std::ptr::null_mut(),
        pDesiredBssidList: std::ptr::null_mut(),
        dot11BssType: dot11_BSS_type_infrastructure,
        dwFlags: 0,
    };
    // Optional, for display only. If ACM registration is unavailable,
    // the user still has the ordinary join and manual QR fallback.
    let subscription = Subscription::register(handle.0, id, net.ssid());
    // SAFETY: GUID and NUL-terminated XML live until WlanConnect has copied them.
    let rc = unsafe { WlanConnect(handle.0, &id, &args, std::ptr::null()) };
    if rc != ERROR_SUCCESS {
        return Err(SELECT_MANUALLY.into());
    }
    Ok(Some(Attempt {
        subscription,
        _handle: handle,
    }))
}

// A live handle is exclusively owned by one join attempt. It may move to
// another blocking worker. No callback ever sees it or closes a handle.
// SAFETY: the Windows WLAN service handles close on any non-callback thread.
// All access to this one is serialized by Controller or its local owner.
unsafe impl Send for Wlan {}

struct Attempt {
    subscription: Option<Subscription>,
    _handle: Wlan,
}

#[derive(serde::Serialize)]
pub(super) struct Progress {
    association: Association,
    hinted: bool,
    expired: bool,
}

/// Keep the first network snapshot across explicit retries. Only a successful
/// WlanConnect submission may restart the short lease-hint window.
pub(super) struct Join {
    path: WifiJoin,
    attempt: Option<Attempt>,
    last: Association,
    hinted: bool,
}

impl Join {
    pub(super) fn request(
        slot: &mut Option<Self>,
        net: &Network,
        automatic: bool,
        baseline: &mut Option<WifiJoin>,
    ) -> Result<Association, String> {
        if automatic
            && slot.as_ref().is_some_and(|j| {
                !j.path.expired()
                    && matches!(
                        j.association(),
                        Association::Requested | Association::Joined
                    )
            })
        {
            return Err("已请求加入，请等待配对完成".into());
        }
        let mut first = slot
            .is_none()
            .then(|| baseline.take().unwrap_or_else(WifiJoin::begin));
        let attempt = request_join(net, automatic)?;
        let last = if attempt.is_none() {
            Association::Joined
        } else {
            Association::Requested
        };
        if let Some(mut path) = first.take() {
            path.retry();
            *slot = Some(Self {
                path,
                attempt,
                last,
                hinted: false,
            });
        } else if let Some(join) = slot {
            join.path.retry();
            join.attempt = attempt;
            join.hinted = false;
            join.last = last;
        }
        Ok(last)
    }

    fn association(&self) -> Association {
        self.attempt
            .as_ref()
            .and_then(|t| t.subscription.as_ref())
            .map(Subscription::state)
            .unwrap_or(self.last)
    }

    pub(super) fn progress(&self) -> Progress {
        Progress {
            association: self.association(),
            hinted: self.hinted,
            expired: self.path.expired(),
        }
    }

    pub(super) fn notify(&mut self, network: &Network, port: u16) {
        self.last = self.association();
        if self.path.expired() {
            self.attempt.take();
            return;
        }
        self.hinted = matches!(self.last, Association::Joined | Association::Requested)
            && self.path.notify(network, port);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn own_temporary_profile_is_manual_and_protected() {
        for _ in 0..64 {
            let network = Network::fresh();
            assert!([network.ssid(), network.password()]
                .into_iter()
                .all(|s| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')));
            let text = profile(&network);
            assert!(text.contains("<authentication>WPA2PSK</authentication>"));
            assert!(text.contains("<connectionMode>manual</connectionMode>"));
            assert!(text.contains("<encryption>AES</encryption>"));
            assert_eq!(text.matches(network.password()).count(), 1);
            assert_eq!(text.matches(network.ssid()).count(), 2);
        }
    }
}
