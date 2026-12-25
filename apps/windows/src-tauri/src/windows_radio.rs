// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Windows platform radio abstraction (BLE GATT scanner + Wi-Fi Direct Legacy AP).
//! Isolated strictly from the transfer core (`ztransfer-core`), which only consumes
//! a verified local IP endpoint and paired peer fingerprint.

use serde::{Deserialize, Serialize};
use ztransfer_core::ble::{BleAdvertisement, ZTRANSFER_BLE_SERVICE_UUID};
use ztransfer_core::network::{
    select_transport_link, LinkDecision, NetworkCapabilities, NetworkSessionGuard,
    TransportLinkMode,
};

/// Discovered nearby ZTransfer BLE device (ephemeral ID only; never trusted as identity).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredBlePeer {
    pub ephemeral_id_hex: String,
    pub rssi_dbm: i16,
    pub supports_wifi_direct_client: bool,
    pub ready_for_pairing: bool,
}

/// Active temporary Wi-Fi Direct Legacy AP credentials (transmitted ONLY over paired channel).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemporaryApInfo {
    pub mode: TransportLinkMode,
    pub ssid: String,
    pub passphrase: Option<String>,
    pub listen_host: String,
    pub listen_port: u16,
    pub app_owned: bool,
}

/// Windows radio controller wrapping BLE discovery and Wi-Fi Direct Legacy Group Owner.
#[derive(Default)]
pub struct WindowsRadioController {
    pub guard: NetworkSessionGuard,
    pub active_ap: Option<TemporaryApInfo>,
}

impl WindowsRadioController {
    pub fn ble_service_uuid(&self) -> &'static str {
        ZTRANSFER_BLE_SERVICE_UUID
    }

    pub fn parse_ble_advertisement(
        &self,
        raw_service_data: &[u8],
        rssi_dbm: i16,
    ) -> Result<DiscoveredBlePeer, String> {
        let adv = BleAdvertisement::decode(raw_service_data).map_err(|e| e.to_string())?;
        Ok(DiscoveredBlePeer {
            ephemeral_id_hex: adv.ephemeral_id_hex(),
            rssi_dbm,
            supports_wifi_direct_client: adv
                .capabilities
                .has(ztransfer_core::ble::BleCapabilities::WIFI_DIRECT_CLIENT),
            ready_for_pairing: adv
                .capabilities
                .has(ztransfer_core::ble::BleCapabilities::READY_FOR_PAIRING),
        })
    }

    pub fn plan_link(&self, cap: &NetworkCapabilities) -> LinkDecision {
        select_transport_link(cap)
    }

    /// Start Windows Wi-Fi Direct Legacy AP (`WiFiDirectAdvertisementPublisher` + `LegacySettings`)
    /// ONLY after explicit user confirmation and ONLY when Windows Mobile Hotspot is inactive.
    #[cfg(windows)]
    pub fn start_wifi_direct_legacy_ap(
        &mut self,
        listen_port: u16,
        user_confirmed: bool,
        existing_hotspot_active: bool,
    ) -> Result<TemporaryApInfo, String> {
        let decision = select_transport_link(&NetworkCapabilities {
            lan_reachable: false,
            wifi_direct_legacy_supported: true,
            existing_mobile_hotspot_active: existing_hotspot_active,
            user_confirmed_network_switch: user_confirmed,
        });
        if decision.requires_user_confirmation {
            return Err(decision.guidance);
        }
        if decision.mode != Some(TransportLinkMode::WifiDirectLegacyAp) {
            return Err(decision.guidance);
        }

        // Real WinRT WiFiDirectAdvertisementPublisher binding on Windows:
        use windows::Devices::WiFiDirect::{
            WiFiDirectAdvertisementListenStateDiscoverability, WiFiDirectAdvertisementPublisher,
        };
        let publisher = WiFiDirectAdvertisementPublisher::new().map_err(|e| e.to_string())?;
        let adv = publisher.Advertisement().map_err(|e| e.to_string())?;
        adv.SetIsAutonomousGroupOwnerEnabled(true)
            .map_err(|e| e.to_string())?;
        adv.SetListenStateDiscoverability(
            WiFiDirectAdvertisementListenStateDiscoverability::Normal,
        )
        .map_err(|e| e.to_string())?;
        let legacy = adv.LegacySettings().map_err(|e| e.to_string())?;
        legacy.SetIsEnabled(true).map_err(|e| e.to_string())?;
        let ssid = legacy.Ssid().map_err(|e| e.to_string())?.to_string_lossy();
        let passphrase = legacy
            .Passphrase()
            .map_err(|e| e.to_string())?
            .Password()
            .map_err(|e| e.to_string())?
            .to_string_lossy();
        publisher.Start().map_err(|e| e.to_string())?;

        self.guard.mode = Some(TransportLinkMode::WifiDirectLegacyAp);
        self.guard.app_owns_temporary_network = true;

        let info = TemporaryApInfo {
            mode: TransportLinkMode::WifiDirectLegacyAp,
            ssid,
            passphrase: Some(passphrase),
            listen_host: "192.168.137.1".into(),
            listen_port,
            app_owned: true,
        };
        self.active_ap = Some(info.clone());
        Ok(info)
    }

    #[cfg(not(windows))]
    pub fn start_wifi_direct_legacy_ap(
        &mut self,
        _listen_port: u16,
        _user_confirmed: bool,
        _existing_hotspot_active: bool,
    ) -> Result<TemporaryApInfo, String> {
        Err(
            "Wi-Fi Direct Legacy AP requires Windows WinRT runtime; use manual hotspot or LAN."
                .into(),
        )
    }

    /// Release ONLY an app-created temporary Wi-Fi Direct AP; never stop user hotspots.
    pub fn close_session_network(&mut self) -> bool {
        if self.guard.should_teardown_network_on_close() {
            self.active_ap = None;
            self.guard.app_owns_temporary_network = false;
            self.guard.mode = None;
            true
        } else {
            false
        }
    }
}
