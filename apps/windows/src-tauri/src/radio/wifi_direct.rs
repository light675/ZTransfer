// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Windows Wi-Fi Direct / `wlanapi.dll` temporary profile network module.
//!
//! For Windows <-> HarmonyOS direct links, Windows acts as a temporary WPA2-PSK client
//! joining HarmonyOS's DHCP-backed P2P Group Owner (`192.168.49.1`) via Win32 `wlanapi.dll`
//! (`wlan_connection_mode_temporary_profile`), then cleanly restores the previous Wi-Fi
//! profile when the session closes.

#[cfg(windows)]
use super::ble_debug_log;
use super::WindowsRadioController;

impl WindowsRadioController {
    /// Join a peer's temporary Wi-Fi Direct AP using Win32 `wlanapi` temporary profile mode.
    #[cfg(windows)]
    pub fn join_temporary_wifi(
        &mut self,
        ssid: &str,
        passphrase: &str,
        peer_nickname: &str,
    ) -> Result<(), String> {
        ble_debug_log(&format!("joining temporary Wi-Fi ssid={ssid}"));
        let prev = wlan_connect_temporary_wpa2(ssid, passphrase)?;
        if self.previous_wifi_profile.is_none() {
            self.previous_wifi_profile = prev;
        }
        self.joined_temp_wifi = true;
        self.ui_status.active = true;
        self.ui_status.role = "joined_ap".into();
        self.ui_status.ssid = ssid.to_string();
        self.ui_status.peer_nickname = peer_nickname.to_string();
        self.ui_status.detail = format!("已接入「{peer_nickname}」的临时直连热点 {ssid}");
        Ok(())
    }

    #[cfg(not(windows))]
    pub fn join_temporary_wifi(
        &mut self,
        _ssid: &str,
        _passphrase: &str,
        _peer_nickname: &str,
    ) -> Result<(), String> {
        Err("Temporary Wi-Fi client requires Windows wlanapi".into())
    }
}

/// Connect Windows Wi-Fi adapter to a temporary WPA2-PSK hotspot using `wlanapi.dll`
/// (`wlan_connection_mode_temporary_profile`), returning the previously connected profile name.
#[cfg(windows)]
pub(crate) fn wlan_connect_temporary_wpa2(
    ssid: &str,
    passphrase: &str,
) -> Result<Option<String>, String> {
    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HANDLE};
    use windows_sys::Win32::NetworkManagement::WiFi::{
        dot11_BSS_type_infrastructure, wlan_connection_mode_temporary_profile,
        wlan_intf_opcode_current_connection, WlanCloseHandle, WlanConnect, WlanEnumInterfaces,
        WlanFreeMemory, WlanOpenHandle, WlanQueryInterface, DOT11_SSID, WLAN_CONNECTION_ATTRIBUTES,
        WLAN_CONNECTION_PARAMETERS, WLAN_INTERFACE_INFO_LIST,
    };

    let mut negotiated = 0u32;
    let mut handle: HANDLE = std::ptr::null_mut();
    let rc = unsafe { WlanOpenHandle(2, std::ptr::null(), &mut negotiated, &mut handle) };
    if rc != ERROR_SUCCESS {
        return Err(format!("WlanOpenHandle failed: {rc}"));
    }

    let result = (|| {
        let mut list_ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        let rc = unsafe { WlanEnumInterfaces(handle, std::ptr::null(), &mut list_ptr) };
        if rc != ERROR_SUCCESS || list_ptr.is_null() {
            return Err(format!("未找到可用 Windows 无线网卡 (rc={rc})"));
        }
        let iface_guid = unsafe {
            let list = &*list_ptr;
            if list.dwNumberOfItems == 0 {
                WlanFreeMemory(list_ptr.cast());
                return Err("当前电脑没有无线网卡".into());
            }
            let guid = list.InterfaceInfo[0].InterfaceGuid;
            WlanFreeMemory(list_ptr.cast());
            guid
        };

        let mut prev_profile: Option<String> = None;
        let mut data_size = 0u32;
        let mut data_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut opcode_type = 0i32;
        let qrc = unsafe {
            WlanQueryInterface(
                handle,
                &iface_guid,
                wlan_intf_opcode_current_connection,
                std::ptr::null(),
                &mut data_size,
                &mut data_ptr,
                &mut opcode_type,
            )
        };
        if qrc == ERROR_SUCCESS && !data_ptr.is_null() {
            let attrs = unsafe { &*(data_ptr.cast::<WLAN_CONNECTION_ATTRIBUTES>()) };
            let end = attrs
                .strProfileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(attrs.strProfileName.len());
            let name = String::from_utf16_lossy(&attrs.strProfileName[..end]);
            if !name.is_empty() && !name.starts_with("DIRECT-") {
                prev_profile = Some(name);
            }
            unsafe { WlanFreeMemory(data_ptr) };
        }

        let xml = build_temp_wpa2_profile_xml(ssid, passphrase);
        let wide_xml: Vec<u16> = xml.encode_utf16().chain(std::iter::once(0)).collect();
        let ssid_bytes = ssid.as_bytes();
        if ssid_bytes.is_empty() || ssid_bytes.len() > 32 {
            return Err("临时热点 SSID 长度无效".into());
        }
        let mut dot11 = DOT11_SSID {
            uSSIDLength: ssid_bytes.len() as u32,
            ucSSID: [0u8; 32],
        };
        dot11.ucSSID[..ssid_bytes.len()].copy_from_slice(ssid_bytes);

        let params = WLAN_CONNECTION_PARAMETERS {
            wlanConnectionMode: wlan_connection_mode_temporary_profile,
            strProfile: wide_xml.as_ptr(),
            pDot11Ssid: &mut dot11,
            pDesiredBssidList: std::ptr::null_mut(),
            dot11BssType: dot11_BSS_type_infrastructure,
            dwFlags: 0,
        };
        let crc = unsafe { WlanConnect(handle, &iface_guid, &params, std::ptr::null()) };
        if crc != ERROR_SUCCESS {
            return Err(format!("连接临时直连热点 {ssid} 失败 (WlanConnect={crc})"));
        }
        Ok(prev_profile)
    })();

    unsafe { WlanCloseHandle(handle, std::ptr::null()) };
    result
}

#[cfg(windows)]
pub(crate) fn wlan_disconnect_and_restore(previous_profile: Option<&str>) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HANDLE};
    use windows_sys::Win32::NetworkManagement::WiFi::{
        dot11_BSS_type_infrastructure, wlan_connection_mode_profile, WlanCloseHandle, WlanConnect,
        WlanDisconnect, WlanEnumInterfaces, WlanFreeMemory, WlanOpenHandle,
        WLAN_CONNECTION_PARAMETERS, WLAN_INTERFACE_INFO_LIST,
    };

    let mut negotiated = 0u32;
    let mut handle: HANDLE = std::ptr::null_mut();
    let rc = unsafe { WlanOpenHandle(2, std::ptr::null(), &mut negotiated, &mut handle) };
    if rc != ERROR_SUCCESS {
        return Err(format!("WlanOpenHandle failed: {rc}"));
    }

    let mut list_ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
    let rc = unsafe { WlanEnumInterfaces(handle, std::ptr::null(), &mut list_ptr) };
    if rc == ERROR_SUCCESS && !list_ptr.is_null() {
        let iface_guid = unsafe {
            let list = &*list_ptr;
            let g = if list.dwNumberOfItems > 0 {
                Some(list.InterfaceInfo[0].InterfaceGuid)
            } else {
                None
            };
            WlanFreeMemory(list_ptr.cast());
            g
        };
        if let Some(guid) = iface_guid {
            unsafe {
                let _ = WlanDisconnect(handle, &guid, std::ptr::null());
            }
            if let Some(prev) = previous_profile {
                let wide: Vec<u16> = prev.encode_utf16().chain(std::iter::once(0)).collect();
                let params = WLAN_CONNECTION_PARAMETERS {
                    wlanConnectionMode: wlan_connection_mode_profile,
                    strProfile: wide.as_ptr(),
                    pDot11Ssid: std::ptr::null_mut(),
                    pDesiredBssidList: std::ptr::null_mut(),
                    dot11BssType: dot11_BSS_type_infrastructure,
                    dwFlags: 0,
                };
                unsafe {
                    let _ = WlanConnect(handle, &guid, &params, std::ptr::null());
                }
            }
        }
    }

    unsafe { WlanCloseHandle(handle, std::ptr::null()) };
    Ok(())
}

#[cfg(windows)]
fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(windows)]
fn build_temp_wpa2_profile_xml(ssid: &str, passphrase: &str) -> String {
    let esc_ssid = escape_xml(ssid);
    let esc_pass = escape_xml(passphrase);
    let hex_ssid: String = ssid.as_bytes().iter().map(|b| format!("{b:02X}")).collect();
    format!(
        r#"<?xml version="1.0"?>
<WLANProfile xmlns="http://www.microsoft.com/networking/WLAN/profile/v1">
  <name>{esc_ssid}</name>
  <SSIDConfig>
    <SSID>
      <hex>{hex_ssid}</hex>
      <name>{esc_ssid}</name>
    </SSID>
  </SSIDConfig>
  <connectionType>ESS</connectionType>
  <connectionMode>manual</connectionMode>
  <MSM>
    <security>
      <authEncryption>
        <authentication>WPA2PSK</authentication>
        <encryption>AES</encryption>
        <useOneX>false</useOneX>
      </authEncryption>
      <sharedKey>
        <keyType>passPhrase</keyType>
        <protected>false</protected>
        <keyMaterial>{esc_pass}</keyMaterial>
      </sharedKey>
    </security>
  </MSM>
</WLANProfile>"#
    )
}
