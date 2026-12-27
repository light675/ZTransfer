// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! One queue is shared by QR, PIN and previously paired sends.
//! Only the receiver's verified receipts determine which bytes to skip.
mod turns;
use super::*;
use crate::client::Activity;
use crate::compression::ScannedBatch;
use crate::discovery::DEVICE_STALE_SECS;
use crate::storage::sha256_bytes;
use std::sync::atomic::AtomicU64;
use tokio::sync::{Notify, Semaphore};
use turns::{Turn, Turns};

type Views = Arc<Mutex<HashMap<String, LiveTransferView>>>;

#[derive(Clone, Serialize, Deserialize)]
struct Job {
    id: String,
    address: SocketAddr,
    name: String,
    peer: Option<String>,
    paths: Vec<PathBuf>,
    remember: bool,
    source_version: Option<String>,
    needs_return: bool,
}

fn pairing_needed() -> CoreError {
    CoreError::AuthInvalidOrExpired("请在原设备重新扫码连接，再继续此任务".into())
}

// Data-directory descriptors contain source paths only while useful for
// resuming. Credentials, PINs, QR payloads and private keys are never copied.
impl Job {
    fn checkpoint(&self, store: &StateStore, view: &LiveTransferView, keep: bool) -> Result<()> {
        let descriptor = if keep {
            Some(serde_json::to_string(self)?)
        } else {
            None
        };
        store.checkpoint_job(
            &self.id,
            descriptor.as_deref(),
            &serde_json::to_string(view)?,
        )
    }
    async fn scan(&mut self) -> Result<ScannedBatch> {
        let paths = self.paths.clone();
        let (scanned, version) = tokio::task::spawn_blocking(move || -> Result<_> {
            let scanned = scan_transfer_inputs(&paths)?;
            let plan = crate::batch::BatchPlan::from(&scanned);
            let manifest =
                serde_json::to_vec(&(&scanned.top_level_folder, &scanned.empty_dirs, plan))?;
            if manifest.len() > 7 * 1024 * 1024
                || scanned.total_files > 100_000
                || scanned.empty_dirs.len() > 50_000
            {
                return Err(CoreError::InvalidPath("清单过大，请分成几次发送".into()));
            }
            // Include first/last sample hashes, independent of the system's
            // timestamp resolution. Committed chunks are checked on resume.
            let mut key = sha256_bytes(&manifest);
            for file in &scanned.large_files {
                let m = build_file_manifest(
                    &file.source_path,
                    &file.relative_path,
                    DEFAULT_CHUNK_SIZE,
                )?;
                if m.size_bytes != file.size_bytes || m.mtime_unix_ns != file.mtime_unix_ns {
                    return Err(CoreError::SourceFileChanged(file.relative_path.clone()));
                }
                key.push_str(&m.file_version_hash);
            }
            Ok((scanned, sha256_bytes(key.as_bytes())))
        })
        .await
        .map_err(|e| CoreError::InvalidState(format!("读取文件清单失败，{e}")))??;
        if self.source_version.as_ref().is_some_and(|v| *v != version) {
            return Err(CoreError::SourceFileChanged(
                "原来的文件或目录已经变化，请重新选择后发送".into(),
            ));
        }
        self.source_version = Some(version);
        Ok(scanned)
    }
}

#[derive(Default)]
struct Ticket {
    stop: Arc<AtomicBool>,
    pause: AtomicBool,
    notify: Notify,
    peer: Mutex<Option<String>>,
}
impl Ticket {
    fn interrupt(&self, pause: bool) {
        self.pause.store(pause, Ordering::SeqCst);
        self.stop.store(true, Ordering::SeqCst);
        self.notify.notify_one();
    }
    async fn interrupted(&self) {
        if !self.stop.load(Ordering::SeqCst) {
            self.notify.notified().await;
        }
    }
}

#[derive(Clone)]
pub(super) struct SendQueue {
    rt: tokio::runtime::Handle,
    identity: DeviceIdentity,
    nickname: Arc<RwLock<String>>,
    store: StateStore,
    pin: Arc<Mutex<Option<ActiveOutboundPin>>>,
    turns: Turns,
    links: crate::server::Links,
    nearby: Arc<Mutex<HashMap<String, DiscoveredDevice>>>,
    views: Views,
    tickets: Arc<Mutex<HashMap<String, Arc<Ticket>>>>,
    permits: Arc<Semaphore>,
}
impl SendQueue {
    pub(super) fn new(
        identity: DeviceIdentity,
        nickname: Arc<RwLock<String>>,
        store: StateStore,
        server: &RunningServer,
        discovery: &LanDiscoveryService,
        pin: Arc<Mutex<Option<ActiveOutboundPin>>>,
        views: Views,
    ) -> Result<Self> {
        // Older versions stored only the descriptor's destination. Read
        // just that field at startup, not the source paths on every poll.
        #[derive(Deserialize)]
        struct Binding {
            peer: Option<String>,
        }
        for (descriptor, json) in store.job_views()? {
            let mut v: LiveTransferView = serde_json::from_str(&json)?;
            if let Some(raw) = descriptor {
                v.reconnect_to = serde_json::from_str::<Binding>(&raw)
                    .ok()
                    .and_then(|b| b.peer);
                if !v.can_resume {
                    v.last_error = Some("应用曾经退出。连接原设备后可以继续".into());
                    v.status = "paused".into();
                }
                v.can_resume = true;
                v.bytes_per_sec = 0.0;
            }
            views.lock().unwrap().insert(v.transfer_id.clone(), v);
        }
        Ok(Self {
            rt: tokio::runtime::Handle::current(),
            identity,
            nickname,
            store,
            pin,
            views,
            nearby: discovery.devices_handle(),
            turns: Default::default(),
            links: server.links.clone(),
            tickets: Default::default(),
            permits: Arc::new(Semaphore::new(2)),
        })
    }

    pub(super) fn submit(
        &self,
        host: String,
        port: u16,
        name: String,
        peer: Option<String>,
        paths: Vec<PathBuf>,
        remember: bool,
    ) -> Result<String> {
        if paths.is_empty() || paths.len() > 100_000 {
            return Err(CoreError::InvalidPath("请选择要发送的文件或文件夹".into()));
        }
        let address: SocketAddr = format!("{host}:{port}")
            .parse()
            .map_err(|_| CoreError::InvalidState("设备地址无效，请重新连接".into()))?;
        if let Some(fp) = peer.as_deref() {
            self.store.get_paired_peer(fp)?.ok_or_else(pairing_needed)?;
        }
        // A paired device can have no dialable port and still be online
        // through its authenticated return stream. Never dial port zero.
        if (port == 0 && peer.is_none()) || !crate::discovery::local_unicast(address.ip()) {
            return Err(CoreError::InvalidState("请使用有效的局域网设备地址".into()));
        }
        let name = crate::discovery::device_name(&name);
        let title = if paths.len() == 1 {
            paths[0]
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("传输任务")
                .to_owned()
        } else {
            format!("{} 个项目", paths.len())
        };
        let id = Uuid::new_v4().to_string();
        let view = LiveTransferView {
            transfer_id: id.clone(),
            direction: "upload".into(),
            title,
            peer_name: Some(name.clone()),
            ..Default::default()
        };
        let job = Job {
            id: id.clone(),
            address,
            name,
            peer,
            paths,
            remember,
            source_version: None,
            needs_return: false,
        };
        self.launch(job, view)?;
        Ok(id)
    }
    pub(super) fn retained_sources(&self) -> Result<Vec<PathBuf>> {
        let mut paths = Vec::new();
        for json in self.store.active_descriptors()? {
            let job: Job = serde_json::from_str(&json)?;
            paths.extend(job.paths);
        }
        paths.sort_unstable();
        paths.dedup();
        Ok(paths)
    }

    pub(super) fn resume(&self, id: &str) -> Result<()> {
        let (desc, json) = self
            .store
            .job(id)?
            .ok_or_else(|| CoreError::TransferNotFound(id.into()))?;
        let job: Job = serde_json::from_str(
            desc.as_deref()
                .ok_or_else(|| CoreError::InvalidState("此任务已经结束".into()))?,
        )?;
        let view: LiveTransferView = serde_json::from_str(&json)?;
        if job.id != id || view.transfer_id != id || self.tickets.lock().unwrap().contains_key(id) {
            return Err(CoreError::InvalidState("该任务正在运行".into()));
        }
        if let Some(fp) = &job.peer {
            self.store.get_paired_peer(fp)?.ok_or_else(pairing_needed)?;
        }
        self.launch(job, view)
    }
    fn launch(&self, job: Job, mut view: LiveTransferView) -> Result<()> {
        let mut active = self.tickets.lock().unwrap();
        if active.contains_key(&job.id) || active.len() >= 32 || self.permits.is_closed() {
            return Err(CoreError::InvalidState("发送队列繁忙，请稍后重试".into()));
        }
        view.status = "queued".into();
        view.updated_at = now_unix_secs();
        view.can_resume = false;
        view.bytes_per_sec = 0.0;
        view.last_error = None;
        job.checkpoint(&self.store, &view, true)?;
        let ticket = Arc::new(Ticket {
            peer: Mutex::new(job.peer.clone()),
            ..Default::default()
        });
        active.insert(job.id.clone(), ticket.clone());
        self.views.lock().unwrap().insert(job.id.clone(), view);
        let queue = self.clone();
        let turn = self.turns.reserve(job.peer.clone());
        self.rt.spawn(async move {
            queue.run(job, ticket, turn).await;
        });
        Ok(())
    }

    pub(super) fn stop(&self, id: &str, pause: bool) -> Result<()> {
        let active = self.tickets.lock().unwrap();
        if let Some(t) = active.get(id) {
            t.interrupt(pause);
        } else if !pause {
            if let Some((Some(desc), text)) = self.store.job(id)? {
                let job: Job = serde_json::from_str(&desc)?;
                let mut view: LiveTransferView = serde_json::from_str(&text)?;
                view.last_error = None;
                view.can_resume = false;
                view.status = "cancelled".into();
                view.updated_at = now_unix_secs();
                job.checkpoint(&self.store, &view, false)?;
                self.views.lock().unwrap().insert(id.to_string(), view);
            }
        }
        Ok(())
    }
    pub(super) fn detach(&self, fp: &str) {
        for t in self.tickets.lock().unwrap().values() {
            if t.peer.lock().unwrap().as_deref() == Some(fp) {
                t.interrupt(true);
            }
        }
    }
    pub(super) fn clear_finished(&self) -> Result<()> {
        let active = self.tickets.lock().unwrap();
        self.store.clear_history()?;
        self.views
            .lock()
            .unwrap()
            .retain(|id, v| active.contains_key(id) || v.can_resume || v.status == "preparing");
        Ok(())
    }
    pub(super) async fn shutdown(&self) {
        self.permits.close();
        for ticket in self.tickets.lock().unwrap().values() {
            ticket.interrupt(true);
        }
        let _ = tokio::time::timeout(Duration::from_secs(4), async {
            while !self.tickets.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
    }

    fn clear_pin(&self, id: &str) {
        let mut pin = self.pin.lock().unwrap();
        if pin.as_ref().and_then(|p| p.transfer_id.as_deref()) == Some(id) {
            *pin = None;
        }
    }
    fn update(&self, id: &str, f: impl FnOnce(&mut LiveTransferView)) -> LiveTransferView {
        let mut map = self.views.lock().unwrap();
        let v = map
            .get_mut(id)
            .expect("live task retained until completion");
        f(v);
        v.updated_at = now_unix_secs();
        v.clone()
    }
    fn phase(&self, id: &str, state: &str) {
        self.update(id, |v| v.status = state.to_owned());
    }

    async fn admit(
        &self,
        turn: &Turn,
        ticket: &Ticket,
    ) -> Result<tokio::sync::OwnedSemaphorePermit> {
        tokio::select! {
            biased;
            _=ticket.interrupted()=>Err(CoreError::Cancelled),
            slot=async {
                turn.wait().await;
                self.permits.clone().acquire_owned().await
            }=>slot.map_err(|_|CoreError::Cancelled),
        }
    }

    async fn run(&self, mut job: Job, ticket: Arc<Ticket>, turn: Turn) {
        let id = job.id.clone();
        let outcome = async {
            let capacity = self.admit(&turn, &ticket).await?;
            self.phase(&id, "preparing");
            let scanned = tokio::select! {
                _=ticket.interrupted()=>return Err(CoreError::Cancelled),
                res=job.scan()=>res?,
            };
            let view = self.update(&id, |v| {
                v.total_bytes = scanned.total_bytes;
                v.is_folder = !scanned.is_standalone_file();
                if v.is_folder {
                    v.total_files = scanned.total_files;
                }
            });
            job.checkpoint(&self.store, &view, true)?;
            let (_turn, _slot) = if job.peer.is_none() {
                self.authenticate(&mut job, &ticket, &view.title, &scanned)
                    .await?;
                // The ID is now known. Don't hold shared capacity while
                // waiting behind another job addressed to that peer.
                let current = self.update(&id, |v| v.status = "queued".into());
                job.checkpoint(&self.store, &current, true)?;
                let paired = self.turns.reserve(job.peer.clone());
                drop(turn);
                drop(capacity);
                let slot = self.admit(&paired, &ticket).await?;
                (paired, slot)
            } else {
                (turn, capacity)
            };
            let mut repair = false;
            let mut attempts = 0;
            loop {
                if ticket.stop.load(Ordering::SeqCst) {
                    return Err(CoreError::Cancelled);
                }
                let outcome = self.transfer(&mut job, &ticket, &scanned).await;
                let err = match outcome {
                    Ok(summary) => return Ok(summary),
                    Err(err) => err,
                };
                match &err {
                    CoreError::TempFileCorrupted(_) if !repair => repair = true,
                    CoreError::Transport(_) if attempts < 4 => attempts += 1,
                    _ => return Err(err),
                }
                self.update(&id, |v| {
                    v.bytes_per_sec = 0.0;
                    v.status = "reconnecting".into();
                });
                tokio::select! {
                    _=ticket.interrupted()=>return Err(CoreError::Cancelled),
                    _=tokio::time::sleep(Duration::from_millis(300u64 << attempts))=>{},
                }
            }
        }
        .await;
        self.clear_pin(&id);
        // Serialize the final checkpoint with resume/cancel and publish it
        // before releasing the ticket. A second run can never race this one.
        let mut active = self.tickets.lock().unwrap();
        let view = self.update(&id, |v| {
            v.bytes_per_sec = 0.0;
            match outcome {
                Ok(s) => {
                    v.committed_bytes = s.total_bytes;
                    v.total_bytes = s.total_bytes;
                    v.files_done = v.total_files;
                    v.compression_saved_bytes = s.compression_saved_bytes;
                    v.status = "completed".into();
                    v.final_path = s.resolved_root_folder;
                    v.last_error = None;
                }
                Err(e) => {
                    let (state, retry) = match &e {
                        CoreError::Cancelled if ticket.pause.load(Ordering::SeqCst) => {
                            ("paused", true)
                        }
                        CoreError::Cancelled => ("cancelled", false),
                        CoreError::TransferRejected(_) => ("rejected", false),
                        CoreError::SourceFileChanged(_) => ("source_changed", false),
                        CoreError::InsufficientStorage { .. } => {
                            ("paused_insufficient_storage", true)
                        }
                        CoreError::InvalidPath(_) | CoreError::InvalidChunkBounds(_) => {
                            ("failed", false)
                        }
                        CoreError::Transport(_) => ("paused_network", job.peer.is_some()),
                        _ => ("failed", job.peer.is_some()),
                    };
                    v.status = if state == "paused_network" && !retry {
                        "failed"
                    } else {
                        state
                    }
                    .into();
                    v.can_resume = retry;
                    if retry {
                        v.reconnect_to = job.peer.clone();
                    }
                    v.last_error = if matches!(e, CoreError::Cancelled) {
                        None
                    } else {
                        Some(e.to_string())
                    };
                }
            }
        });
        if let Err(e) = job.checkpoint(&self.store, &view, view.can_resume) {
            self.update(&id, |v| {
                v.last_error = Some(format!("无法保存本机任务记录，{e}"))
            });
        }
        active.remove(&id);
    }

    async fn authenticate(
        &self,
        job: &mut Job,
        ticket: &Ticket,
        title: &str,
        scan: &ScannedBatch,
    ) -> Result<()> {
        let pin = generate_6_digit_pin();
        let display = format_pin(&pin);
        let preview = TransferPreview {
            summary: title.to_owned(),
            file_count: scan.total_files,
            total_bytes: scan.total_bytes,
        };
        let nickname = self.nickname.read().unwrap().clone();
        self.phase(&job.id, "connecting");
        let (pake, response, fp) = tokio::select! {
            _=ticket.interrupted()=>return Err(CoreError::Cancelled),
            res=initiate_pin_pairing(job.address,&self.identity,&nickname,preview,Some(pin))=>res?,
        };
        *self.pin.lock().unwrap() = Some(ActiveOutboundPin {
            transfer_id: Some(job.id.clone()),
            session_id: response.session_id.clone(),
            pin_display: display,
            target_nickname: job.name.clone(),
            expires_at_unix: now_unix_secs() + PAIRING_PIN_TTL_SECS,
            status: "请在接收设备输入此 6 位配对码".into(),
        });
        self.phase(&job.id, "awaiting_pin");
        let paired = tokio::select! {
            biased;
            _=ticket.interrupted()=>Err(CoreError::Cancelled),
            pair=complete_pin_pairing(job.address,&self.identity,pake,&fp,Duration::from_secs(PAIRING_PIN_TTL_SECS as u64),
                &self.store,job.remember)=>pair,
        };
        self.clear_pin(&job.id);
        if paired.is_err() {
            crate::client::cancel_pin_pairing(
                job.address,
                &self.identity,
                &fp,
                &response.session_id,
            )
            .await;
        }
        let (_, peer) = paired?;
        job.peer = Some(peer.peer_fingerprint.clone());
        *ticket.peer.lock().unwrap() = job.peer.clone();
        self.links.dial(job.address, &peer.peer_fingerprint);
        Ok(())
    }
    fn route(&self, job: &mut Job) -> Result<ZTransferClient> {
        let fp = job.peer.as_deref().ok_or_else(pairing_needed)?;
        let peer = self.store.get_paired_peer(fp)?.ok_or_else(pairing_needed)?;
        if let Some(client) = self.links.client(&peer) {
            job.needs_return = client.channels.is_reverse();
            if !job.needs_return {
                job.address = client.server_addr;
            }
            return Ok(client);
        }
        let host = self
            .nearby
            .lock()
            .unwrap()
            .values()
            .find(|d| {
                d.trusted_fingerprint.as_deref() == Some(fp)
                    && now_unix_secs() - d.last_seen_unix <= DEVICE_STALE_SECS
            })
            .and_then(|d| format!("{}:{}", d.host, d.port).parse::<SocketAddr>().ok());
        if let Some(addr) = host {
            job.address = addr;
            job.needs_return = false;
        }
        if job.needs_return || job.address.port() == 0 {
            return Err(CoreError::Transport(
                "回传连接已断开，请在原设备重新扫码".into(),
            ));
        }
        self.links.dial(job.address, fp);
        ZTransferClient::new(
            job.address,
            self.identity.clone(),
            peer.peer_fingerprint,
            peer.session_secret,
        )
    }

    async fn transfer(
        &self,
        job: &mut Job,
        ticket: &Ticket,
        scan: &ScannedBatch,
    ) -> Result<crate::client::BatchUploadSummary> {
        let mut client = self.route(job)?;
        let id = job.id.clone();
        let view = self.update(&id, |v| {
            v.status = "connecting".into();
            v.resumed_bytes = 0;
            v.payload_bytes = 0;
        });
        job.checkpoint(&self.store, &view, true)?;
        let queue = self.clone();
        let snapshot = job.clone();
        let checkpoint = AtomicU64::new(view.committed_bytes);
        let progress = Arc::new(move |p: TransferProgress| {
            let v = queue.update(&snapshot.id, |v| {
                v.committed_bytes = p.committed_bytes.min(v.total_bytes);
                v.bytes_per_sec = p.bytes_per_sec;
            });
            // UI progress is advisory. On restart the remote commit log is
            // authoritative even if the local UI checkpoint was interrupted.
            if v.committed_bytes
                .saturating_sub(checkpoint.load(Ordering::Relaxed))
                >= 32 * 1024 * 1024
            {
                checkpoint.store(v.committed_bytes, Ordering::Relaxed);
                if snapshot.checkpoint(&queue.store, &v, true).is_err() {
                    tracing::warn!("Failed to checkpoint send progress");
                }
            }
        });
        let queue = self.clone();
        let activity_id = id.clone();
        client.observe(move |event| {
            queue.update(&activity_id, |v| match event {
                Activity::Phase(phase) => v.status = phase.into(),
                Activity::Reused(bytes) => v.resumed_bytes = v.resumed_bytes.saturating_add(bytes),
                Activity::Payload(bytes) => v.payload_bytes = v.payload_bytes.saturating_add(bytes),
                Activity::Confirmed { files, bytes } => {
                    v.files_done = files.min(v.total_files);
                    v.committed_bytes = bytes.min(v.total_bytes);
                }
            });
        });
        let batch = !scan.is_standalone_file();
        if !batch {
            client.expect_resume(view.committed_bytes);
        }
        let upload = client.upload_scanned(
            id.clone(),
            scan,
            DEFAULT_CHUNK_SIZE,
            ConflictPolicy::Rename,
            ticket.stop.clone(),
            Some(progress),
        );
        tokio::pin!(upload);
        tokio::select! {
            biased;
            _=ticket.interrupted()=>{},
            result=&mut upload=> {
                if matches!(result, Ok(_) | Err(CoreError::Cancelled | CoreError::SourceFileChanged(_))) || !ticket.stop.load(Ordering::Acquire) {
                    return result;
                }
                if batch {
                    let _ = tokio::time::timeout(Duration::from_secs(1), client.notify_stop(&id,true,false)).await;
                }
                return Err(CoreError::Cancelled);
            }
        }
        // Keep polling the exchange while its cancellation flag is set.
        // During consent we need a separate request: the receiver is
        // waiting for the user and holds the task guard. During data flow
        // the pipeline drains its own requests and pauses each active file.
        let awaiting =
            self.views.lock().unwrap().get(&id).is_some_and(|v| {
                matches!(v.status.as_str(), "awaiting_accept" | "checking_resume")
            });
        let settle = async {
            if awaiting {
                let (outcome, _) = tokio::join!(&mut upload, client.notify_stop(&id, batch, false));
                outcome
            } else {
                let result = upload.await;
                if batch
                    && !matches!(
                        result,
                        Ok(_) | Err(CoreError::Cancelled | CoreError::SourceFileChanged(_))
                    )
                {
                    let _ = client.notify_stop(&id, true, false).await;
                }
                result
            }
        };
        match tokio::time::timeout(Duration::from_secs(3), settle).await {
            // A completed delivery wins a last-moment cancellation.
            Ok(Ok(done)) => Ok(done),
            _ => Err(CoreError::Cancelled),
        }
    }
}
