// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! An authenticated initiator can accept uploads on a socket it dialed.
//! The TLS roles never change. ALPN selects reversed HTTP roles solely for
//! ZTransfer requests. There is no arbitrary destination or TCP forwarding.
use super::*;
use crate::client::ZTransferClient;
use crate::crypto::{build_mtls_client_config, issue_transfer_token};
use crate::transport::{Channel, Connections};
use serde::Deserialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use tokio_rustls::{server::TlsStream, TlsConnector};

pub(super) const RETURN_ALPN: &[u8] = b"ztransfer-return/1";
const DIAL_TIMEOUT: Duration = Duration::from_secs(6);
const PING: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectedPeer {
    pub peer_fingerprint: String,
    pub nickname: String,
    pub host: String,
    pub port: u16,
    pub transport: String,
    pub trusted: bool,
    pub reverse: bool,
    /// Currently usable sockets for a reverse connection (zero for direct peers).
    #[serde(default)]
    pub return_channels: u8,
}

#[derive(Serialize, Deserialize)]
struct Hello {
    port: u16,
    proof: String,
    // Omitted by legacy clients. A legacy responder always returns 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group: Option<String>,
    #[serde(default)]
    extra: bool,
}

fn return_purpose(session: &str, port: u16, group: Option<&str>, extra: bool) -> Result<String> {
    if port == 0
        || group.is_some_and(|g| g.len() != 32 || !g.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return Err(denied());
    }
    if extra {
        let key = group.ok_or_else(denied)?;
        Ok(format!("return/extra/{session}/{port}/{key}"))
    } else {
        // Keep the original one-socket proof interoperable. The optional
        // group identifier is inside the authenticated TLS connection.
        Ok(format!("return/{session}/{port}"))
    }
}

struct Entry {
    key: u64,
    session: String,
    view: ConnectedPeer,
    client: ZTransferClient,
    _lifetime: watch::Sender<()>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.client.channels.close();
    }
}

#[derive(Default)]
struct Directory {
    next: u64,
    peers: HashMap<String, Entry>,
    dialing: std::collections::HashSet<String>,
}

#[derive(Clone)]
pub(crate) struct Links {
    state: Arc<ServerState>,
    port: u16,
    directory: Arc<Mutex<Directory>>,
    closed: Arc<AtomicBool>,
}

struct Session {
    dir: Arc<Mutex<Directory>>,
    fp: String,
    key: u64,
    end: watch::Receiver<()>,
}

impl Drop for Session {
    fn drop(&mut self) {
        let mut d = self.dir.lock().unwrap();
        if d.peers
            .get(&self.fp)
            .is_some_and(|entry| entry.key == self.key)
        {
            d.peers.remove(&self.fp);
        }
    }
}

fn denied() -> CoreError {
    CoreError::AuthInvalidOrExpired("回传会话未通过校验".into())
}

impl Links {
    pub(super) fn new(state: Arc<ServerState>, port: u16) -> Self {
        Self {
            state,
            port,
            directory: Default::default(),
            closed: Default::default(),
        }
    }
    pub(crate) fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        self.directory.lock().unwrap().peers.clear();
    }
    pub(crate) fn disconnect(&self, fp: &str) {
        self.directory.lock().unwrap().peers.remove(fp);
    }
    pub(crate) fn snapshot(&self) -> Vec<ConnectedPeer> {
        let d = self.directory.lock().unwrap();
        let mut peers: Vec<_> = d
            .peers
            .values()
            .filter(|v| !v.client.channels.closed())
            .map(|e| {
                let mut view = e.view.clone();
                if view.reverse {
                    view.return_channels = e.client.channels.width() as u8;
                }
                view
            })
            .collect();
        peers.sort_by(|a, b| {
            a.nickname
                .cmp(&b.nickname)
                .then(a.peer_fingerprint.cmp(&b.peer_fingerprint))
        });
        peers
    }
    pub(crate) fn client(&self, peer: &PairedPeer) -> Option<ZTransferClient> {
        self.directory
            .lock()
            .unwrap()
            .peers
            .get(&peer.peer_fingerprint)
            .filter(|e| e.session == peer.session_id && !e.client.channels.closed())
            .map(|e| e.client.clone())
    }

    fn register(
        &self,
        addr: SocketAddr,
        peer: &PairedPeer,
        client: ZTransferClient,
        reverse: bool,
    ) -> Result<Session> {
        let fp = peer.peer_fingerprint.clone();
        let latest = self.state.store.get_paired_peer(&fp)?.ok_or_else(denied)?;
        if latest.session_id != peer.session_id {
            return Err(denied());
        }
        let (lifetime, end) = watch::channel(());
        let view = ConnectedPeer {
            peer_fingerprint: fp.clone(),
            nickname: peer.display_name.clone(),
            host: addr.ip().to_string(),
            port: addr.port(),
            transport: "lan".into(),
            trusted: peer.trusted,
            reverse,
            return_channels: 0,
        };
        let mut d = self.directory.lock().unwrap();
        if self.closed.load(Ordering::Acquire) {
            return Err(CoreError::Cancelled);
        }
        d.next = d.next.wrapping_add(1);
        let key = d.next;
        d.peers.insert(
            fp.clone(),
            Entry {
                key,
                session: peer.session_id.clone(),
                view,
                client,
                _lifetime: lifetime,
            },
        );
        Ok(Session {
            dir: self.directory.clone(),
            fp,
            key,
            end,
        })
    }

    /// Called only after a successful PIN/QR handshake or an explicit send to
    /// an already paired device. Failure keeps the normal upload route usable.
    pub(crate) fn dial(&self, addr: SocketAddr, fp: &str) {
        let Ok(Some(peer)) = self.state.store.get_paired_peer(fp) else {
            return;
        };
        if addr.port() == 0 || self.client(&peer).is_some() {
            return;
        }
        let key = format!("{}:{}", fp, peer.session_id);
        if !self.directory.lock().unwrap().dialing.insert(key.clone()) {
            return;
        }
        let links = self.clone();
        tokio::spawn(async move {
            let group = uuid::Uuid::new_v4().simple().to_string();
            let result = timeout(DIAL_TIMEOUT, links.handshake(addr, &peer, &group, false)).await;
            links.directory.lock().unwrap().dialing.remove(&key);
            let Ok(Ok((stream, extra))) = result else {
                return;
            };
            let Ok(client) = links.normal_client(addr, &peer) else {
                return;
            };
            let Ok(mut session) = links.register(addr, &peer, client, false) else {
                return;
            };
            let mut servers = tokio::task::JoinSet::new();
            servers.spawn(
                links
                    .clone()
                    .serve_return(stream, peer.peer_fingerprint.clone()),
            );
            if extra {
                // Only the original dialer opens the additional connection.
                // Lack of a second socket is never a failure of the first.
                servers.spawn(async move {
                    if let Ok(Ok((other, _))) =
                        timeout(DIAL_TIMEOUT, links.handshake(addr, &peer, &group, true)).await
                    {
                        links.serve_return(other, peer.peer_fingerprint).await;
                    }
                });
            }
            while !servers.is_empty() {
                tokio::select! {
                    _=session.end.changed()=>break,
                    _=servers.join_next()=>{}
                }
            }
        });
    }

    async fn serve_return(
        self,
        stream: tokio_rustls::client::TlsStream<TcpStream>,
        fingerprint: String,
    ) {
        let svc = service_fn(move |req: Request<Incoming>| {
            let state = self.state.clone();
            let fp = fingerprint.clone();
            async move {
                let response = if req
                    .uri()
                    .path()
                    .trim_start_matches('/')
                    .starts_with("api/v1/pair/")
                {
                    error_response(&denied())
                } else {
                    handle_request(state, fp, req).await
                };
                Ok::<_, std::convert::Infallible>(response)
            }
        });
        let _ = http1::Builder::new()
            .timer(hyper_util::rt::TokioTimer::new())
            .header_read_timeout(Duration::from_secs(45))
            .serve_connection(TokioIo::new(stream), svc)
            .await;
    }

    fn normal_client(&self, addr: SocketAddr, peer: &PairedPeer) -> Result<ZTransferClient> {
        ZTransferClient::new(
            addr,
            self.state.identity.clone(),
            peer.peer_fingerprint.clone(),
            peer.session_secret,
        )
    }

    async fn handshake(
        &self,
        addr: SocketAddr,
        peer: &PairedPeer,
        group: &str,
        extra: bool,
    ) -> Result<(tokio_rustls::client::TlsStream<TcpStream>, bool)> {
        let id = &self.state.identity;
        let mut cfg = build_mtls_client_config(id, peer.peer_fingerprint.clone())?;
        Arc::make_mut(&mut cfg).alpn_protocols = vec![RETURN_ALPN.to_vec()];
        let tcp = TcpStream::connect(addr).await?;
        crate::transport::configure_stream(&tcp)?;
        let mut stream = TlsConnector::from(cfg)
            .connect(
                rustls_pki_types::ServerName::try_from("ztransfer.local").map_err(|_| denied())?,
                tcp,
            )
            .await?;
        if stream.get_ref().1.alpn_protocol() != Some(RETURN_ALPN) {
            return Err(denied());
        }
        let purpose = return_purpose(&peer.session_id, self.port, Some(group), extra)?;
        let proof = issue_transfer_token(
            &peer.session_secret,
            &purpose,
            &id.fingerprint,
            &peer.peer_fingerprint,
            TransferDirection::Upload,
            now_unix_secs() + 60,
        );
        let data = serde_json::to_vec(&Hello {
            port: self.port,
            proof,
            group: Some(group.to_owned()),
            extra,
        })?;
        stream.write_u16(data.len() as u16).await?;
        stream.write_all(&data).await?;
        stream.flush().await?;
        match stream.read_u8().await? {
            1 => Ok((stream, false)),
            2 if !extra => Ok((stream, true)),
            _ => Err(denied()),
        }
    }

    pub(super) async fn accept(
        &self,
        mut stream: TlsStream<TcpStream>,
        fp: String,
        remote: SocketAddr,
    ) -> Result<()> {
        let peer = self.state.store.get_paired_peer(&fp)?.ok_or_else(denied)?;
        let hello = timeout(DIAL_TIMEOUT, async {
            let len = stream.read_u16().await? as usize;
            if !(1..=512).contains(&len) {
                return Err(denied());
            }
            let mut buf = vec![0u8; len];
            stream.read_exact(&mut buf).await?;
            let hello: Hello = serde_json::from_slice(&buf)?;
            let purpose = return_purpose(
                &peer.session_id,
                hello.port,
                hello.group.as_deref(),
                hello.extra,
            )?;
            verify_transfer_token(
                &peer.session_secret,
                &hello.proof,
                &purpose,
                &fp,
                &self.state.identity.fingerprint,
                TransferDirection::Upload,
                now_unix_secs(),
            )?;
            let capacity = if hello.group.is_some() && !hello.extra {
                2
            } else {
                1
            };
            stream.write_u8(capacity).await?;
            stream.flush().await?;
            Ok::<_, CoreError>(hello)
        })
        .await
        .map_err(|_| denied())??;
        let addr = SocketAddr::new(remote.ip(), hello.port);
        if hello.extra {
            let group = hello.group.as_deref().ok_or_else(denied)?;
            let other = Channel::open(stream).await?;
            // The primary may still be returning from its HTTP handshake.
            for _ in 0..8 {
                if let Some(main) = self.client(&peer) {
                    if main.server_addr != addr || !main.channels.add_return(group, other) {
                        return Err(denied());
                    }
                    return Ok(());
                }
                sleep(Duration::from_millis(12)).await;
            }
            return Err(denied());
        }
        let mut client = self.normal_client(addr, &peer)?;
        client.channels = Connections::over(Channel::open(stream).await?, hello.group);
        let mut session = self.register(addr, &peer, client.clone(), true)?;
        // Re-check live authorization and expire closed sockets. No file, token
        // or control-plane request is sent to an address from the peer's Hello.
        loop {
            tokio::select! {
                _=session.end.changed()=>break,
                _=sleep(PING)=>{
                    if client.channels.closed() || self.state.store.get_paired_peer(&fp)?
                        .is_none_or(|p|p.session_id!=peer.session_id){break;}
                    tokio::select!{
                        _=session.end.changed()=>break,
                        health=client.health()=>if health.is_err(){break;}
                    }
                }
            }
        }
        client.channels.close();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_reverse_hello_and_extra_binding() {
        let old: Hello = serde_json::from_str(r#"{"port":4321,"proof":"test"}"#).unwrap();
        assert!(!old.extra && old.group.is_none());
        assert_eq!(
            return_purpose("hello", old.port, None, false).unwrap(),
            "return/hello/4321"
        );
        assert!(return_purpose("a", 10, None, true).is_err());
        assert!(return_purpose("a", 10, Some("bad/group"), true).is_err());
        let group = "0123456789abcdef0123456789abcdef";
        assert_ne!(
            return_purpose("a", 10, Some(group), true).unwrap(),
            return_purpose("a", 10, Some(group), false).unwrap()
        );
    }
}
