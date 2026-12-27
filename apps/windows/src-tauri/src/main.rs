// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Native desktop shell. LAN, pairing and the persistent queue live in core.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod hotspot;
mod profile;
#[cfg(feature = "radio-prototype")]
#[allow(dead_code)]
mod radio;
mod selection;

use selection::Selection;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tauri::{DragDropEvent, Manager, WindowEvent};
use ztransfer_core::{discovery::DEFAULT_DISCOVERY_PORT, engine::ZTransferEngine};

struct DesktopState {
    // The webview event dispatcher can outlive run_return. It must not
    // keep the transfer queue alive past the native shell's shutdown.
    engine: std::sync::Weak<ZTransferEngine>,
    startup_error: Option<String>,
    selection: Mutex<Selection>,
    ready: Option<std::sync::mpsc::SyncSender<()>>,
}

impl DesktopState {
    fn engine(&self) -> Result<Arc<ZTransferEngine>, String> {
        self.engine.upgrade().ok_or_else(|| {
            self.startup_error
                .clone()
                .unwrap_or_else(|| "传输服务正在关闭".to_owned())
        })
    }
}

fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_DATA_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ZTransfer")
}

fn downloads_dir(data: &std::path::Path) -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|p| PathBuf::from(p).join("Downloads").join("ZTransfer"))
        .unwrap_or_else(|| data.join("Downloads"))
}

fn window_event(window: &tauri::Window, event: &WindowEvent) {
    if let WindowEvent::DragDrop(event) = event {
        let state = window.state::<DesktopState>();
        let mut selection = state.selection.lock().unwrap();
        match event {
            DragDropEvent::Enter { .. } => selection.hover = true,
            DragDropEvent::Leave => selection.hover = false,
            DragDropEvent::Drop { paths, .. } => selection.drop_paths(paths),
            _ => {}
        }
    }
}

fn startup_hint(problem: &str) -> &'static str {
    if problem.contains("[step=sqlite]") {
        "无法打开任务记录，请确认磁盘空间充足且数据目录可写，再重启应用。请保留原有数据。"
    } else if problem.contains("[step=identity]") {
        "无法读取设备身份，请检查数据目录权限或恢复备份，再重启应用。"
    } else if problem.contains("[step=mkdir_recv]") {
        "无法创建接收目录，请检查下载目录是否可写，再重启应用。"
    } else {
        "无法启动传输服务，请检查网络和本地存储权限后重启应用。"
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();
    let probe = std::env::args_os().any(|arg| arg == "--self-check");
    let (data, downloads) = if probe {
        let root = data_dir().join("Diagnostics");
        (root.join("data"), root.join("inbox"))
    } else {
        let data = data_dir();
        let downloads = downloads_dir(&data);
        (data, downloads)
    };
    // Recover paused jobs and rotate temporary credentials only after
    // acquiring exclusive ownership of this desktop profile.
    let (profile, mut startup_error) = match profile::Profile::acquire(&data) {
        Ok(Some(owner)) => (Some(Arc::new(Mutex::new(owner))), None),
        Ok(None) if probe => {
            eprintln!("ZTransfer self-check: diagnostics profile busy");
            std::process::exit(4);
        }
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(%error, "desktop profile unavailable");
            (
                None,
                Some(String::from(
                    "无法打开应用数据目录，请检查磁盘空间和读写权限后重启应用。",
                )),
            )
        }
    };
    let (ready, reported) = std::sync::mpsc::sync_channel(1);
    let nickname = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "我的 Windows 电脑".into());
    let port = if probe || std::env::args_os().any(|arg| arg == "--local-only") {
        0
    } else {
        DEFAULT_DISCOVERY_PORT
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("启动后台服务失败");
    tauri::async_runtime::set(rt.handle().clone());
    let engine = profile.as_ref().and_then(|_| {
        match rt.block_on(ZTransferEngine::start(data, downloads, nickname, port)) {
            Ok(engine) => Some(Arc::new(engine)),
            Err(error) => {
                tracing::warn!(%error, "engine initialization failed");
                startup_error = Some(startup_hint(&error.to_string()).to_owned());
                None
            }
        }
    });
    if probe && engine.is_none() {
        eprintln!("ZTransfer self-check: startup failed");
        std::process::exit(2);
    }
    let guard = rt.enter();
    let wireless = hotspot::Controller::new(port != 0);
    let app = tauri::Builder::default()
        .manage(wireless.clone())
        .plugin(tauri_plugin_dialog::init())
        .manage(DesktopState {
            engine: engine.as_ref().map(Arc::downgrade).unwrap_or_default(),
            startup_error,
            selection: Mutex::default(),
            ready: probe.then_some(ready),
        })
        .on_window_event(window_event)
        .invoke_handler(tauri::generate_handler![
            commands::get_state,
            commands::client_ready,
            commands::set_visibility,
            commands::set_nickname,
            commands::revoke_peer,
            commands::set_peer_auto_accept,
            commands::disconnect_peer,
            hotspot::start_hotspot,
            hotspot::scan_phone_hotspot,
            hotspot::join_hotspot,
            hotspot::hotspot_password,
            hotspot::current_hotspot,
            hotspot::hotspot_status,
            hotspot::answer_hotspot_client,
            hotspot::hotspot_lan_code,
            hotspot::stop_hotspot,
            commands::generate_qr_pairing,
            commands::revoke_qr_pairing,
            commands::connect_via_qr,
            commands::submit_pairing_pin,
            commands::reject_pairing,
            commands::cancel_outbound_pairing,
            commands::decide_incoming_transfer,
            commands::send_paths_to_device,
            commands::pause_transfer,
            commands::resume_transfer,
            commands::cancel_transfer,
            commands::discard_transfer,
            commands::clear_history,
            selection::drain_drag_state,
            selection::forget_paths,
            selection::pick_files,
            selection::pick_folders,
            selection::pick_receive_dir,
            selection::open_received_folder
        ])
        .build(tauri::generate_context!())
        .expect("启动 ZTransfer 窗口失败");
    if probe {
        // Exercise the packaged assets and native IPC with an isolated,
        // loopback-only profile. No input, screenshots or WebView injection.
        let handle = app.handle().clone();
        std::thread::spawn(move || {
            let success = reported.recv_timeout(Duration::from_secs(18)).is_ok();
            if success {
                eprintln!("ZTransfer self-check: startup, state and UI ready");
            } else {
                eprintln!("ZTransfer self-check: webview did not report a rendered state");
            }
            handle.exit(if success { 0 } else { 2 });
        });
    }
    let focus_task = profile.as_ref().filter(|_| !probe).map(|lease| {
        let handle = app.handle().clone();
        let lease = lease.clone();
        rt.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(650)).await;
                let should_focus = lease.lock().is_ok_and(|mut owner| owner.requested());
                if should_focus {
                    if let Some(window) = handle.get_webview_window("main") {
                        let _ = window.unminimize();
                        let _ = window.set_focus();
                    }
                }
            }
        })
    });
    let mut code = app.run_return(|_, _| {});
    wireless.close();
    if let Some(task) = focus_task {
        task.abort();
    }
    drop(guard);
    if let Some(engine) = engine {
        // Let short in-flight snapshot / QR jobs release their strong references.
        let until = std::time::Instant::now() + Duration::from_millis(850);
        while Arc::strong_count(&engine) > 1 && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(15));
        }
        if let Ok(engine) = Arc::try_unwrap(engine) {
            rt.block_on(engine.shutdown());
            if probe {
                eprintln!("ZTransfer self-check: engine shut down");
            }
        } else if probe {
            code = 3;
            eprintln!("ZTransfer self-check: pending command at shutdown");
        }
    }
    rt.shutdown_timeout(Duration::from_secs(4));
    drop(profile);
    if code != 0 {
        std::process::exit(code)
    }
}
