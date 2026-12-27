// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Local-only coordination. Acquire the parent before any child so a
//! newly approved folder member cannot appear during cleanup.

use super::*;
use crate::store::DiscardRequest;
use tokio::time::{timeout, Duration};

fn busy() -> CoreError {
    CoreError::InvalidState("正在保存文件，请稍后再清理".into())
}

impl RunningServer {
    pub(crate) async fn discard_parts(&self, request: DiscardRequest) -> Result<()> {
        let state = &self.inbox;
        let id = request.id.clone();
        crate::batch::validate_id(&id)?;
        let guard = timeout(Duration::from_secs(1), state.store.lock_task(&id))
            .await
            .map_err(|_| busy())?;
        let members = if request.folder {
            state.store.unfinished_members(&id)?
        } else {
            Vec::new()
        };
        let children = timeout(Duration::from_secs(1), async {
            let mut locks = Vec::with_capacity(members.len());
            for child in &members {
                if !child.starts_with(&format!("{id}-f")) {
                    return Err(CoreError::InvalidState("子任务编号无效".into()));
                }
                locks.push(state.store.lock_task(child).await);
            }
            Ok(locks)
        })
        .await
        .map_err(|_| busy())??;
        if state.phases.current(&id).is_some() {
            return Err(busy());
        }
        let store = state.store.clone();
        tokio::task::spawn_blocking(move || {
            let _guards = (guard, children);
            store.discard_receipt(&request, &members)
        })
        .await
        .map_err(|_| CoreError::InvalidState("清理未完成，请重试".into()))?
    }
}
