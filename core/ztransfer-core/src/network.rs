// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use serde::{Deserialize, Serialize};

/// Connection mode chosen by the platform network coordinator.
/// Isolated from the file transfer engine, which only consumes a reachable IP endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportLinkMode {
    /// Existing local Wi-Fi/Ethernet LAN reused without switching networks.
    ExistingLan,
    /// App-created Windows Wi-Fi Direct Legacy AP joined by HarmonyOS phone.
    WifiDirectLegacyAp,
    /// User-confirmed manual hotspot fallback (never torn down by app).
    ManualHotspot,
}

/// Lifecycle state of the discovery & network coordinator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryState {
    Idle,
    ScanningBle,
    PairingConfirmationPending,
    AwaitingNetworkSwitchConsent,
    LinkReady,
    /// Active data transfer: redundant BLE/Wi-Fi scans are paused (CN114867035B insight).
    TransferActiveScansPaused,
}

/// Platform capability snapshot reported by Windows or HarmonyOS adapters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkCapabilities {
    pub lan_reachable: bool,
    pub wifi_direct_legacy_supported: bool,
    pub existing_mobile_hotspot_active: bool,
    pub user_confirmed_network_switch: bool,
}

/// Resulting action plan emitted by the pure decision state machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkDecision {
    pub mode: Option<TransportLinkMode>,
    pub requires_user_confirmation: bool,
    pub app_owns_temporary_network: bool,
    pub guidance: String,
}

/// Decide the local Wi-Fi link strategy without silently disconnecting existing networks
/// or touching user-owned hotspots (`AGENTS.md` §5, `ZTransfer-项目设计与开源规范.md` §3.1).
pub fn select_transport_link(cap: &NetworkCapabilities) -> LinkDecision {
    if cap.lan_reachable {
        return LinkDecision {
            mode: Some(TransportLinkMode::ExistingLan),
            requires_user_confirmation: false,
            app_owns_temporary_network: false,
            guidance: "Reuse reachable local LAN directly.".into(),
        };
    }

    // Microsoft documents that Windows Mobile Hotspot and Wi-Fi Direct Legacy GO cannot coexist.
    if cap.wifi_direct_legacy_supported && !cap.existing_mobile_hotspot_active {
        if !cap.user_confirmed_network_switch {
            return LinkDecision {
                mode: Some(TransportLinkMode::WifiDirectLegacyAp),
                requires_user_confirmation: true,
                app_owns_temporary_network: true,
                guidance:
                    "Confirm before starting temporary Wi-Fi Direct AP; current Wi-Fi may pause."
                        .into(),
            };
        }
        return LinkDecision {
            mode: Some(TransportLinkMode::WifiDirectLegacyAp),
            requires_user_confirmation: false,
            app_owns_temporary_network: true,
            guidance: "Start app-owned Wi-Fi Direct Legacy AP and transfer credentials over paired channel.".into(),
        };
    }

    LinkDecision {
        mode: Some(TransportLinkMode::ManualHotspot),
        requires_user_confirmation: !cap.user_confirmed_network_switch,
        app_owns_temporary_network: false,
        guidance: if cap.existing_mobile_hotspot_active {
            "Existing hotspot is active; keep it untouched and join manually without tearing it down.".into()
        } else {
            "Wi-Fi Direct Legacy AP unavailable; guide user to enable manual hotspot and connect peer.".into()
        },
    }
}

/// Coordinator tracking scan suppression and teardown ownership.
#[derive(Debug, Clone)]
pub struct NetworkSessionGuard {
    pub state: DiscoveryState,
    pub mode: Option<TransportLinkMode>,
    pub app_owns_temporary_network: bool,
    pub ble_connected: bool,
}

impl Default for NetworkSessionGuard {
    fn default() -> Self {
        Self {
            state: DiscoveryState::Idle,
            mode: None,
            app_owns_temporary_network: false,
            ble_connected: false,
        }
    }
}

impl NetworkSessionGuard {
    pub fn on_transfer_started(&mut self) {
        self.state = DiscoveryState::TransferActiveScansPaused;
    }

    /// Per AGENTS.md §6.4: BLE disconnect MUST NOT interrupt an active authenticated Wi-Fi transfer.
    pub fn on_ble_disconnected(&mut self) -> bool {
        self.ble_connected = false;
        self.state == DiscoveryState::TransferActiveScansPaused
    }

    /// Returns true ONLY if the app created the temporary network and should tear it down.
    /// Never turns off a user's existing hotspot.
    pub fn should_teardown_network_on_close(&self) -> bool {
        self.app_owns_temporary_network && self.mode == Some(TransportLinkMode::WifiDirectLegacyAp)
    }
}
