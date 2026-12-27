// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Short-lived commands for the user's explicit hotspot workflow.
//! Wi-Fi setup lives here. Pairing and file permissions stay in core.
use crate::DesktopState;
use serde::Serialize;
use std::sync::{Arc, Mutex};
use tauri::State;
use ztransfer_core::{
    crypto::now_unix_secs,
    engine::ZTransferEngine,
    qr_pair::hotspot::{Host, Invitation, Network},
};

#[cfg(windows)]
#[path = "hotspot_clients.rs"]
mod clients;

#[cfg(windows)]
#[path = "hotspot_events.rs"]
mod events;

#[cfg(windows)]
#[path = "hotspot_scan.rs"]
mod scan;

#[cfg(windows)]
#[path = "hotspot_wlan.rs"]
mod wlan;

#[derive(Clone)]
pub(crate) struct Controller {
    enabled: bool,
    current: Arc<Mutex<Option<Session>>>,
}
struct Session {
    network: Arc<Network>,
    role: Host,
    id: String,
    paired: bool,
    manual: bool,
    remember: bool,
    offer: Invitation,
    #[cfg(windows)]
    owner: Option<wlan::Hosted>,
    #[cfg(windows)]
    join: Option<wlan::Join>,
    #[cfg(windows)]
    before: Option<ztransfer_core::qr_pair::hotspot::WifiJoin>,
}

#[derive(Serialize)]
pub(crate) struct View {
    host: Host,
    ssid: String,
    session_id: String,
    code_id: String,
    manual: bool,
    paired: bool,
    remember: bool,
    qr_svg: String,
    expires_at_unix: i64,
}

impl Session {
    fn can_join(&self, engine: &ZTransferEngine) -> bool {
        self.role == Host::Phone
            && !self.paired
            && !self.manual
            && !self.offer.qr_svg.is_empty()
            && !self.expired(now_unix_secs())
            && engine.qr_is_pending(&self.offer.session_id)
    }

    fn view(&self) -> View {
        View {
            host: self.role,
            ssid: self.network.ssid().into(),
            session_id: self.id.clone(),
            code_id: self.offer.session_id.clone(),
            manual: self.manual,
            paired: self.paired,
            remember: self.remember,
            qr_svg: self.offer.qr_svg.clone(),
            expires_at_unix: self.offer.expires_at_unix,
        }
    }
    fn refresh(&mut self, engine: &ZTransferEngine) {
        if self.paired || engine.qr_is_pending(&self.offer.session_id) {
            return;
        }
        self.offer.qr_svg.clear();
        #[cfg(windows)]
        self.join.take();
        // The server consumes the token before finalizing the pairing record.
        // Retired codes also arise from changing visibility or identity.
        self.paired = engine
            .paired_with_invitation(&self.offer.session_id)
            .unwrap_or(false);
        #[cfg(windows)]
        if self.paired {
            if let Some(owner) = &self.owner {
                owner.consent.disable();
            }
        }
    }
    fn expired(&self, now: i64) -> bool {
        !self.paired && now >= self.offer.expires_at_unix
    }
    fn running(&self) -> bool {
        #[cfg(windows)]
        {
            self.owner.as_ref().is_none_or(wlan::Hosted::running)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}

const OLD: &str = "这次热点连接已结束，请重新发起";
const UNAVAILABLE: &str = "当前运行模式不支持操作无线网卡";

impl Controller {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            current: Default::default(),
        }
    }
    pub(crate) fn close(&self) {
        self.current.lock().unwrap().take();
    }
    fn require(&self) -> Result<(), String> {
        if !self.enabled || !cfg!(windows) {
            return Err(UNAVAILABLE.into());
        }
        Ok(())
    }
    fn access<T>(
        &self,
        id: &str,
        op: impl FnOnce(&Session) -> Result<T, String>,
    ) -> Result<T, String> {
        self.require()?;
        let guard = self.current.lock().unwrap();
        let current = guard.as_ref().filter(|s| s.id == id).ok_or(OLD)?;
        op(current)
    }
    // Retire an unused AP even if WebView has been minimized or restarted.
    fn monitor(&self, id: &str, engine: &ZTransferEngine) -> bool {
        let mut lock = self.current.lock().unwrap();
        let Some(s) = lock.as_mut().filter(|s| s.id == id) else {
            return false;
        };
        s.refresh(engine);
        if !s.running() || s.expired(now_unix_secs()) {
            if engine.qr_is_pending(&s.offer.session_id) {
                engine.revoke_qr_pairing();
            }
            lock.take();
            return false;
        }
        #[cfg(windows)]
        if !s.manual && !s.paired && !s.offer.qr_svg.is_empty() {
            if let Some(join) = &mut s.join {
                join.notify(&s.network, engine.listen_port());
            }
        }
        !s.paired || s.role == Host::Pc
    }
    fn start(
        &self,
        engine: &ztransfer_core::engine::ZTransferEngine,
        host: Host,
        remember: bool,
    ) -> Result<View, String> {
        self.require()?;
        let mut guard = self.current.lock().unwrap();
        if guard.is_some() {
            return Err("请先结束上一次热点连接".into());
        }
        let network = Arc::new(Network::fresh());
        #[cfg(windows)]
        let owner = match host {
            Host::Pc => Some(wlan::Hosted::start(network.clone())?),
            Host::Phone => None,
        };
        let offer = engine
            .generate_hotspot_pairing(&network, host, remember)
            .map_err(|e| e.to_string())?;
        let session = Session {
            network,
            role: host,
            id: offer.session_id.clone(),
            paired: false,
            manual: false,
            remember,
            offer,
            #[cfg(windows)]
            owner,
            #[cfg(windows)]
            join: None,
            #[cfg(windows)]
            before: None,
        };
        let view = session.view();
        guard.replace(session);
        Ok(view)
    }
}

#[tauri::command]
pub(crate) async fn start_hotspot(
    state: State<'_, DesktopState>,
    wireless: State<'_, Controller>,
    host: Host,
    remember: bool,
) -> Result<View, String> {
    let ctrl = wireless.inner().clone();
    let engine = state.engine()?;
    let weak = Arc::downgrade(&engine);
    let view = tokio::task::spawn_blocking(move || ctrl.start(&engine, host, remember))
        .await
        .map_err(|_| "创建临时热点失败")??;
    let id = view.session_id.clone();
    let ctrl = wireless.inner().clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            let Some(engine) = weak.upgrade() else { break };
            let ctrl = ctrl.clone();
            let current = id.clone();
            if !tokio::task::spawn_blocking(move || ctrl.monitor(&current, &engine))
                .await
                .unwrap_or(false)
            {
                break;
            }
        }
    });
    Ok(view)
}

/// A search is read-only and bound to the live phone-host invitation.
/// No external SSID, profile or network key can be supplied by the caller.
#[tauri::command]
pub(crate) async fn scan_phone_hotspot(
    state: State<'_, DesktopState>,
    wireless: State<'_, Controller>,
    session_id: String,
) -> Result<serde_json::Value, String> {
    let ctrl = wireless.inner().clone();
    let engine = state.engine()?;
    tokio::task::spawn_blocking(move || {
        ctrl.require()?;
        #[cfg(windows)]
        {
            let name = {
                let mut guard = ctrl.current.lock().unwrap();
                let s = guard
                    .as_mut()
                    .filter(|s| s.id == session_id && s.can_join(&engine))
                    .ok_or(OLD)?;
                s.before
                    .get_or_insert_with(ztransfer_core::qr_pair::hotspot::WifiJoin::begin);
                s.network.ssid().to_owned()
            };
            let outcome = scan::find(&name);
            ctrl.access(&session_id, |s| {
                if !s.can_join(&engine) {
                    return Err(OLD.into());
                }
                Ok(serde_json::json!(outcome))
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (session_id, engine);
            Err(UNAVAILABLE.into())
        }
    })
    .await
    .map_err(|_| "无法查找手机热点")?
}

#[tauri::command]
pub(crate) async fn join_hotspot(
    state: State<'_, DesktopState>,
    wireless: State<'_, Controller>,
    session_id: String,
    automatic: Option<bool>,
) -> Result<serde_json::Value, String> {
    let ctrl = wireless.inner().clone();
    let engine = state.engine()?;
    tokio::task::spawn_blocking(move || {
        ctrl.require()?;
        let mut guard = ctrl.current.lock().unwrap();
        let s = guard
            .as_mut()
            .filter(|s| s.id == session_id && s.can_join(&engine))
            .ok_or(OLD)?;
        #[cfg(windows)]
        {
            let auto = automatic.unwrap_or_default();
            if auto && s.before.is_none() {
                return Err(OLD.into());
            }
            let result = wlan::Join::request(&mut s.join, &s.network, auto, &mut s.before)?;
            Ok(serde_json::json!(result))
        }
        #[cfg(not(windows))]
        {
            let _ = (s, automatic);
            Err(UNAVAILABLE.into())
        }
    })
    .await
    .map_err(|_| "请求连接失败，请手动选择手机热点")?
}

#[tauri::command]
pub(crate) fn hotspot_password(
    wireless: State<'_, Controller>,
    session_id: String,
) -> Result<String, String> {
    wireless.access(&session_id, |s| {
        if !s.running() || s.expired(now_unix_secs()) {
            return Err(OLD.into());
        }
        Ok(s.network.password().into())
    })
}

#[derive(Serialize)]
pub(crate) struct Progress {
    #[cfg(windows)]
    request: Option<clients::Notice>,
    #[cfg(windows)]
    join: Option<wlan::Progress>,
    paired: bool,
    pending: bool,
}

#[tauri::command]
pub(crate) async fn hotspot_status(
    state: State<'_, DesktopState>,
    wireless: State<'_, Controller>,
    session_id: String,
) -> Result<Option<Progress>, String> {
    let engine = state.engine()?;
    let ctrl = wireless.inner().clone();
    tokio::task::spawn_blocking(move || {
        let mut guard = ctrl.current.lock().unwrap();
        let s = guard.as_mut().filter(|s| s.id == session_id)?;
        s.refresh(&engine);
        Some(Progress {
            #[cfg(windows)]
            request: s.owner.as_ref().and_then(|o| o.consent.view()),
            #[cfg(windows)]
            join: s.join.as_ref().map(wlan::Join::progress),
            paired: s.paired,
            pending: !s.offer.qr_svg.is_empty(),
        })
    })
    .await
    .map_err(|_| "无法读取临时热点状态".into())
}

#[tauri::command]
pub(crate) fn answer_hotspot_client(
    state: State<'_, DesktopState>,
    wireless: State<'_, Controller>,
    session_id: String,
    request_id: u32,
    allow: bool,
) -> Result<(), String> {
    wireless.access(&session_id, |s| {
        #[cfg(windows)]
        {
            if s.paired
                || !s.running()
                || s.expired(now_unix_secs())
                || (allow && !state.engine()?.qr_is_pending(&s.offer.session_id))
            {
                return Err(OLD.into());
            }
            s.owner
                .as_ref()
                .ok_or(OLD)?
                .consent
                .decide(request_id, allow)
        }
        #[cfg(not(windows))]
        {
            let _ = (state, s, request_id, allow);
            Err(UNAVAILABLE.into())
        }
    })
}

#[tauri::command]
pub(crate) async fn current_hotspot(
    state: State<'_, DesktopState>,
    wireless: State<'_, Controller>,
) -> Result<Option<View>, String> {
    let engine = state.engine()?;
    let ctrl = wireless.inner().clone();
    tokio::task::spawn_blocking(move || {
        let mut guard = ctrl.current.lock().unwrap();
        let s = guard.as_mut()?;
        s.refresh(&engine);
        Some(s.view())
    })
    .await
    .map_err(|_| "无法恢复热点管理".into())
}

/// After radio association, offer an ordinary LAN QR without dropping the group.
#[tauri::command]
pub(crate) async fn hotspot_lan_code(
    state: State<'_, DesktopState>,
    wireless: State<'_, Controller>,
    session_id: String,
) -> Result<View, String> {
    let engine = state.engine()?;
    let ctrl = wireless.inner().clone();
    tokio::task::spawn_blocking(move || {
        let mut guard = ctrl.current.lock().unwrap();
        let s = guard.as_mut().filter(|s| s.id == session_id).ok_or(OLD)?;
        s.refresh(&engine);
        if s.paired {
            return Ok(s.view());
        }
        if !s.running() || s.expired(now_unix_secs()) {
            return Err(OLD.into());
        }
        let lan = engine.generate_qr_pairing(Some(120), s.remember);
        #[cfg(windows)]
        s.join.take();
        s.manual = true;
        s.offer = Invitation {
            session_id: lan.session_id,
            qr_svg: lan.qr_svg,
            expires_at_unix: lan.expires_at_unix,
        };
        if !lan.addrs.iter().any(|ip| !ip.starts_with("127.")) {
            engine.revoke_qr_pairing();
            s.offer.qr_svg.clear();
            return Err("还没有可用的网络地址。请先确认电脑已经加入热点，再重试".into());
        }
        Ok(s.view())
    })
    .await
    .map_err(|_| "普通连接码生成失败")?
}

#[tauri::command]
pub(crate) fn stop_hotspot(
    state: State<'_, DesktopState>,
    wireless: State<'_, Controller>,
    session_id: String,
) -> Result<(), String> {
    let mut guard = wireless.current.lock().unwrap();
    if !guard.as_ref().is_some_and(|s| s.id == session_id) {
        return Err(OLD.into());
    }
    let session = guard.take().ok_or(OLD)?;
    if let Ok(engine) = state.engine() {
        if engine.qr_is_pending(&session.offer.session_id) {
            engine.revoke_qr_pairing();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diagnostics_cannot_select_an_adapter_or_obtain_a_key() {
        let ctrl = Controller::new(false);
        assert!(ctrl.require().is_err());
        assert!(ctrl.access("stale", |_| Ok(())).is_err());
        ctrl.close();
    }
    #[test]
    fn only_matching_current_invitations_can_be_used() {
        let ctrl = Controller::new(true);
        let mut guard = ctrl.current.lock().unwrap();
        let item = Session {
            network: Arc::new(Network::fresh()),
            role: Host::Phone,
            id: "one".into(),
            paired: false,
            manual: false,
            remember: false,
            offer: Invitation {
                qr_svg: "sample".into(),
                session_id: "one".into(),
                expires_at_unix: now_unix_secs() + 30,
            },
            #[cfg(windows)]
            owner: None,
            #[cfg(windows)]
            join: None,
            #[cfg(windows)]
            before: None,
        };
        let mut item = item;
        assert!(item.expired(item.offer.expires_at_unix));
        item.paired = true;
        assert!(!item.expired(item.offer.expires_at_unix + 1800));
        let fields = serde_json::to_string(&item.view()).unwrap();
        assert!(!fields.contains(item.network.password()));
        assert!(!fields.contains("qr_uri"));
        guard.replace(item);
        drop(guard);
        assert!(ctrl.access("old", |_| Ok(())).is_err());
        #[cfg(windows)]
        assert!(ctrl.access("one", |_| Ok(())).is_ok());
        ctrl.close();
        assert!(ctrl.access("one", |_| Ok(())).is_err());
    }
}
