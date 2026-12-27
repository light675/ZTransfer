// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Paths enter the desktop foreground selection only via a native picker
//! or a real drop event. A webview command cannot select arbitrary files.
use crate::DesktopState;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

const MAX_SELECTION: usize = 4096;

#[derive(Default)]
pub(crate) struct Selection {
    allowed: HashSet<String>,
    pending: Vec<String>,
    pub(crate) hover: bool,
    error: Option<String>,
}

#[derive(serde::Serialize)]
pub(crate) struct DragDelta {
    dropped_paths: Vec<String>,
    drag_hover: bool,
    error: Option<String>,
}

impl Selection {
    fn add(&mut self, paths: &[PathBuf]) -> Result<Vec<String>, String> {
        let mut output = Vec::new();
        let mut unique = HashSet::new();
        for path in paths {
            let text = path
                .to_str()
                .filter(|_| path.is_absolute())
                .ok_or("路径不可用，请移动文件后重试")?;
            if self.allowed.contains(text) || !unique.insert(text) {
                continue;
            }
            if self.allowed.len() + unique.len() > MAX_SELECTION {
                return Err(format!(
                    "一次最多选择 {MAX_SELECTION} 项，也可以直接选择整个文件夹"
                ));
            }
            output.push(text.to_string());
        }
        self.allowed.extend(output.iter().cloned());
        Ok(output)
    }
    pub(crate) fn drop_paths(&mut self, paths: &[PathBuf]) {
        self.hover = false;
        match self.add(paths) {
            Ok(new) => self.pending.extend(new),
            Err(error) => self.error = Some(error),
        }
    }
    fn drain(&mut self) -> DragDelta {
        DragDelta {
            dropped_paths: std::mem::take(&mut self.pending),
            drag_hover: self.hover,
            error: self.error.take(),
        }
    }
    fn forget(&mut self, paths: &[String]) {
        for path in paths {
            self.allowed.remove(path);
        }
        self.pending.retain(|p| self.allowed.contains(p));
    }
    pub(crate) fn checked(&self, paths: Vec<String>) -> Result<Vec<PathBuf>, String> {
        if paths.is_empty() || paths.len() > MAX_SELECTION {
            return Err("请先选择要发送的文件或文件夹".into());
        }
        let mut unique = HashSet::new();
        for p in &paths {
            if !self.allowed.contains(p) || !unique.insert(p) {
                return Err("文件未在待发送列表中，请重新选择".into());
            }
        }
        Ok(paths.into_iter().map(PathBuf::from).collect())
    }
}

#[tauri::command]
pub(crate) fn drain_drag_state(state: State<'_, DesktopState>) -> DragDelta {
    state.selection.lock().unwrap().drain()
}

#[tauri::command]
pub(crate) fn forget_paths(state: State<'_, DesktopState>, paths: Vec<String>) {
    state.selection.lock().unwrap().forget(&paths);
}

async fn pick(
    app: AppHandle,
    state: State<'_, DesktopState>,
    folders: bool,
) -> Result<Vec<String>, String> {
    let selected = tokio::task::spawn_blocking(move || {
        let picker = app.dialog().file();
        let items = if folders {
            picker
                .set_title("选择要发送的文件夹")
                .blocking_pick_folders()
        } else {
            picker.set_title("选择要发送的文件").blocking_pick_files()
        };
        items
            .unwrap_or_default()
            .into_iter()
            .map(|item| item.into_path().map_err(|_| "无法读取所选路径".to_owned()))
            .collect::<Result<Vec<_>, _>>()
    })
    .await
    .map_err(|_| "无法打开文件选择器")??;
    state.selection.lock().unwrap().add(&selected)
}

#[tauri::command]
pub(crate) async fn pick_files(
    app: AppHandle,
    state: State<'_, DesktopState>,
) -> Result<Vec<String>, String> {
    pick(app, state, false).await
}

#[tauri::command]
pub(crate) async fn pick_folders(
    app: AppHandle,
    state: State<'_, DesktopState>,
) -> Result<Vec<String>, String> {
    pick(app, state, true).await
}

pub(crate) async fn pick_destination(
    app: AppHandle,
    title: &'static str,
) -> Result<Option<PathBuf>, String> {
    let picked = tokio::task::spawn_blocking(move || {
        app.dialog().file().set_title(title).blocking_pick_folder()
    })
    .await
    .map_err(|_| "无法打开目录选择器")?;
    picked
        .map(|item| item.into_path().map_err(|_| "保存目录不可用".to_string()))
        .transpose()
}

#[tauri::command]
pub(crate) async fn pick_receive_dir(
    app: AppHandle,
    state: State<'_, DesktopState>,
) -> Result<Option<String>, String> {
    let Some(dir) = pick_destination(app, "设置接收位置").await? else {
        return Ok(None);
    };
    let name = dir.to_str().ok_or("保存目录名称不可用")?.to_string();
    let engine = state.engine()?;
    tokio::task::spawn_blocking(move || engine.set_receive_dir(dir))
        .await
        .map_err(|_| "无法更改接收位置")?
        .map_err(|e| e.to_string())?;
    Ok(Some(name))
}

fn receipt_directory(path: &Path, is_folder: bool) -> Result<&Path, String> {
    let dir = if is_folder {
        path
    } else {
        path.parent().ok_or("文件夹不存在")?
    };
    if !dir.is_absolute() || !dir.is_dir() {
        return Err("文件夹已移动或不可用，请检查保存位置".into());
    }
    for ancestor in dir.ancestors() {
        let meta = ancestor.symlink_metadata().map_err(|_| "目录暂时不可用")?;
        if meta.is_symlink() {
            return Err("目录已重定向，请手动打开".into());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err("目录已重定向，请手动打开".into());
            }
        }
    }
    Ok(dir)
}

#[tauri::command]
pub(crate) async fn open_received_folder(
    state: State<'_, DesktopState>,
    transfer_id: Option<String>,
) -> Result<(), String> {
    let engine = state.engine()?;
    tokio::task::spawn_blocking(move || {
        let snapshot = engine.state_snapshot();
        let (path, is_folder) = match transfer_id {
            Some(id) => {
                let receipt = snapshot
                    .transfers
                    .into_iter()
                    .find(|v| {
                        v.transfer_id == id && v.direction == "receive" && v.status == "completed"
                    })
                    .ok_or("没有对应的接收记录")?;
                (
                    receipt.final_path.ok_or("这条记录没有保存路径")?,
                    receipt.is_folder,
                )
            }
            None => (snapshot.receive_dir, true),
        };
        let dir = receipt_directory(Path::new(&path), is_folder)?;
        // Always open the directory, never execute the received file.
        let explorer = PathBuf::from(std::env::var_os("SystemRoot").ok_or("系统目录不可用")?)
            .join("explorer.exe");
        let arg = dir.to_str().ok_or("目录名称不可用")?;
        let arg = arg.strip_prefix(r"\\?\").unwrap_or(arg);
        std::process::Command::new(explorer)
            .arg(arg)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("无法打开文件夹，{e}"))
    })
    .await
    .map_err(|_| "无法打开接收位置")?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drag_is_consumed_once_and_only_native_paths_are_authorized() {
        let mut state = Selection::default();
        let file = std::env::temp_dir().join("选择的文件.txt");
        state.drop_paths(&[file.clone(), file.clone()]);
        let first = state.drain();
        assert_eq!(first.dropped_paths.len(), 1);
        assert!(state.drain().dropped_paths.is_empty());
        assert!(state.checked(vec!["C:\\not-selected.txt".into()]).is_err());
        assert_eq!(
            state.checked(first.dropped_paths.clone()).unwrap(),
            vec![file]
        );
        state.forget(&first.dropped_paths);
        assert!(state.checked(first.dropped_paths).is_err());
    }
    #[test]
    fn selection_update_is_atomic() {
        let mut state = Selection::default();
        assert!(state
            .add(&[std::env::temp_dir(), PathBuf::from("relative")])
            .is_err());
        assert!(state.allowed.is_empty());
    }
    #[test]
    fn open_directory_never_returns_a_file_or_relative_path() {
        assert!(receipt_directory(Path::new("../foo"), true).is_err());
        let exe = std::env::current_exe().unwrap();
        assert!(receipt_directory(&exe, true).is_err());
        assert_eq!(
            receipt_directory(&exe, false).unwrap(),
            exe.parent().unwrap()
        );
    }
}
