// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Bound request bodies while reading, and keep a small number of authenticated
//! HTTP/1.1 connections per client. Never share connections across peers or pin changes.

use crate::error::{CoreError, Result};
use bytes::{Bytes, BytesMut};
use http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::{Body, Incoming};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

mod return_pool;
use return_pool::ReturnPool;

/// A local wait budget for work on the other device. A resume can require
/// a complete read of tens of GiB before any progress can be acknowledged.
/// This hint never crosses the wire or changes consent/token expiry.
pub(crate) struct Exchange<'a> {
    method: Method,
    path: &'a str,
    headers: HeaderMap,
    body: Bytes,
    resume_bytes: u64,
}

impl<'a> Exchange<'a> {
    pub(crate) fn new(method: Method, path: &'a str, headers: HeaderMap, body: Bytes) -> Self {
        Self {
            method,
            path,
            headers,
            body,
            resume_bytes: 0,
        }
    }

    pub(crate) fn resuming(mut self, bytes: u64) -> Self {
        self.resume_bytes = bytes;
        self
    }

    fn response_timeout(&self) -> Duration {
        let seconds = if self.path.ends_with("/finalize") {
            1800
        } else if self.path == "/api/v1/transfers/propose" && self.resume_bytes > 0 {
            // 32 MiB/s plus the ordinary decision budget, at most 30 minutes.
            (150 + self.resume_bytes.div_ceil(32 * 1024 * 1024)).min(1800)
        } else if self.path.ends_with("/propose") {
            150
        } else if self.path.contains("/chunks/") || self.path.contains("/bundles/") {
            180
        } else {
            15
        };
        Duration::from_secs(seconds)
    }
}

/// A dropped Wi-Fi link should not remain undetected for a long disk check.
/// The platform may decline keepalive tuning. The per-call timeout still applies.
pub(crate) fn configure_stream(stream: &tokio::net::TcpStream) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    let options = socket2::TcpKeepalive::new().with_time(Duration::from_secs(25));
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    let options = options.with_interval(Duration::from_secs(5));
    let _ = socket2::SockRef::from(stream).set_tcp_keepalive(&options);
    Ok(())
}

type Reply = (StatusCode, HeaderMap, Bytes);
const IDLE: Duration = Duration::from_secs(20);
const MAX_IDLE: usize = 2;

pub(crate) async fn read_bounded(mut body: Incoming, limit: usize) -> Result<Bytes> {
    let too_large = || CoreError::InvalidChunkBounds(format!("HTTP body exceeds {limit} bytes"));
    if body.size_hint().lower() > limit as u64 {
        return Err(too_large());
    }
    let mut buf = BytesMut::new();
    while let Some(frame) = timeout(Duration::from_secs(45), body.frame())
        .await
        .map_err(|_| CoreError::Transport("读取数据超时".into()))?
    {
        let frame = frame.map_err(|e| CoreError::Transport(format!("read body: {e}")))?;
        let Ok(bytes) = frame.into_data() else {
            continue;
        };
        if bytes.len() > limit.saturating_sub(buf.len()) {
            return Err(too_large());
        }
        if buf.is_empty() {
            if body.is_end_stream() {
                return Ok(bytes);
            }
            let remaining = body.size_hint().exact().unwrap_or(0).min(limit as u64) as usize;
            buf.reserve((remaining + bytes.len()).min(limit));
        }
        buf.extend_from_slice(&bytes);
    }
    Ok(buf.freeze())
}

mod connect;
pub(crate) use connect::DialFailures;

pub(crate) struct Channel {
    sender: http1::SendRequest<Full<Bytes>>,
    task: tokio::task::JoinHandle<()>,
    used: Instant,
}
impl Drop for Channel {
    fn drop(&mut self) {
        // Dropping a cancelled operation must release its pending request too.
        self.task.abort();
    }
}
impl Channel {
    pub(crate) async fn open<
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    >(
        stream: T,
    ) -> Result<Self> {
        let (sender, conn) = http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|e| CoreError::Transport(e.to_string()))?;
        let task = tokio::spawn(async move {
            let _ = conn.await;
        });
        Ok(Self {
            sender,
            task,
            used: Instant::now(),
        })
    }

    pub(crate) async fn exchange(&mut self, call: Exchange<'_>) -> Result<Reply> {
        let wait = call.response_timeout();
        let Exchange {
            method,
            path,
            headers,
            body,
            ..
        } = call;
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .body(Full::new(body))
            .map_err(|e| CoreError::Transport(format!("构造请求失败，{e}")))?;
        *req.headers_mut() = headers;
        req.headers_mut().insert(
            http::header::HOST,
            http::HeaderValue::from_static("ztransfer.local"),
        );
        let resp = timeout(wait, self.sender.send_request(req))
            .await
            .map_err(|_| CoreError::Transport("等待对端响应超时".into()))?
            .map_err(|e| CoreError::Transport(format!("发送失败，{e}")))?;
        let (parts, incoming) = resp.into_parts();
        let limit = if path.contains("/chunks/") {
            crate::protocol::MAX_CHUNK_SIZE as usize + 4096
        } else if path.contains("/pair/") {
            64 * 1024
        } else {
            8 * 1024 * 1024
        };
        let bytes = read_bounded(incoming, limit).await?;
        self.used = Instant::now();
        Ok((parts.status, parts.headers, bytes))
    }
}

#[derive(Clone, Default)]
pub(crate) struct Connections {
    idle: Arc<Mutex<Vec<Channel>>>,
    reverse: Option<Arc<ReturnPool>>,
}
impl Connections {
    pub(crate) fn over(channel: Channel, group: Option<String>) -> Self {
        Self {
            idle: Default::default(),
            reverse: Some(Arc::new(ReturnPool::new(channel, group))),
        }
    }
    pub(crate) fn is_reverse(&self) -> bool {
        self.reverse.is_some()
    }
    pub(crate) fn width(&self) -> usize {
        self.reverse.as_ref().map_or(MAX_IDLE, |pool| pool.width())
    }
    pub(crate) fn add_return(&self, group: &str, socket: Channel) -> bool {
        self.reverse
            .as_ref()
            .is_some_and(|pool| pool.attach(group, socket))
    }
    pub(crate) fn closed(&self) -> bool {
        self.width() == 0
    }
    pub(crate) fn close(&self) {
        if let Some(link) = &self.reverse {
            link.close();
        }
    }
    pub(crate) async fn request(
        &self,
        addr: SocketAddr,
        tls: &TlsConnector,
        call: Exchange<'_>,
    ) -> Result<Reply> {
        if let Some(link) = &self.reverse {
            return link.request(call).await;
        }
        let idle = {
            let mut channels = self.idle.lock().unwrap();
            channels.retain(|c| !c.sender.is_closed() && c.used.elapsed() < IDLE);
            channels.pop()
        };
        let mut channel = match idle {
            Some(mut c) if !c.sender.is_closed() => {
                if c.sender.ready().await.is_ok() {
                    c
                } else {
                    Channel::connect(addr, tls).await?
                }
            }
            _ => Channel::connect(addr, tls).await?,
        };
        // Only the caller knows which requests can safely be retried following a lost reply.
        let result = channel.exchange(call).await?;
        let mut channels = self.idle.lock().unwrap();
        if channels.len() < MAX_IDLE && !channel.sender.is_closed() {
            channels.push(channel);
        }
        Ok(result)
    }
}

pub(crate) async fn send_raw_with_tls(
    addr: SocketAddr,
    tls: &TlsConnector,
    method: Method,
    path: &str,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Reply> {
    Channel::connect(addr, tls)
        .await?
        .exchange(Exchange::new(method, path, headers, body))
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_known_file_resume_gets_a_bounded_longer_wait() {
        let limit = |path: &str, bytes| {
            Exchange::new(Method::POST, path, HeaderMap::new(), Bytes::new())
                .resuming(bytes)
                .response_timeout()
                .as_secs()
        };
        let propose = "/api/v1/transfers/propose";
        assert_eq!(limit(propose, 0), 150);
        assert_eq!(limit(propose, 1024 * 1024 * 1024), 182);
        assert_eq!(limit(propose, 50 * 1024 * 1024 * 1024), 1750);
        assert_eq!(limit(propose, u64::MAX), 1800);
        assert_eq!(limit("/api/v1/batches/propose", u64::MAX), 150);
        assert_eq!(limit("/api/v1/transfers/job/chunks/2", u64::MAX), 180);
        assert_eq!(limit("/api/v1/pair/qr", u64::MAX), 15);
    }
}
