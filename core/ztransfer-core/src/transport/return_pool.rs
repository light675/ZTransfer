// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! The peer opens one HTTP return channel, and optionally a second
//! authenticated channel for the same pairing. Never dial a fallback
//! address from the peer's Hello. Losing a socket reduces the window.

use super::*;
use std::collections::VecDeque;
use tokio::sync::watch;

pub(super) struct ReturnPool {
    group: Option<String>,
    state: Mutex<Slots>,
    // false wakes borrowers, true shuts down queued and pending exchanges.
    change: watch::Sender<bool>,
}

struct Slots {
    idle: VecDeque<Channel>,
    borrowed: usize,
    attached: bool,
    closed: bool,
}
impl Slots {
    fn available(&mut self) -> usize {
        if self.closed {
            return 0;
        }
        self.idle
            .retain(|c| !c.sender.is_closed() && !c.task.is_finished());
        self.idle.len() + self.borrowed
    }
}

fn offline() -> CoreError {
    CoreError::Transport("回传连接已断开".into())
}

struct Lease<'a> {
    pool: &'a ReturnPool,
    channel: Option<Channel>,
    reusable: bool,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let mut state = self.pool.state.lock().unwrap();
        state.borrowed -= 1;
        if !state.closed {
            if self.reusable {
                state.idle.push_back(self.channel.take().unwrap());
            }
            self.pool.change.send_replace(false);
        }
        // A cancelled exchange is dropped with its channel. No other
        // borrower can receive a late HTTP reply for a different request.
    }
}

impl ReturnPool {
    pub(super) fn new(channel: Channel, group: Option<String>) -> Self {
        Self {
            group,
            state: Mutex::new(Slots {
                idle: VecDeque::from([channel]),
                borrowed: 0,
                attached: false,
                closed: false,
            }),
            change: watch::channel(false).0,
        }
    }
    pub(super) fn width(&self) -> usize {
        self.state.lock().unwrap().available()
    }
    pub(super) fn attach(&self, group: &str, channel: Channel) -> bool {
        if self.group.as_deref() != Some(group) {
            return false;
        }
        let mut state = self.state.lock().unwrap();
        if state.attached || state.available() != 1 {
            return false;
        }
        state.attached = true;
        state.idle.push_back(channel);
        self.change.send_replace(false);
        true
    }
    pub(super) fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        state.idle.clear();
        self.change.send_replace(true);
    }
    async fn lease(&self) -> Result<Lease<'_>> {
        let mut notify = self.change.subscribe();
        loop {
            {
                let mut state = self.state.lock().unwrap();
                if state.available() == 0 {
                    return Err(offline());
                }
                if let Some(channel) = state.idle.pop_front() {
                    state.borrowed += 1;
                    return Ok(Lease {
                        pool: self,
                        channel: Some(channel),
                        reusable: false,
                    });
                }
            }
            notify.changed().await.map_err(|_| offline())?;
        }
    }
    pub(super) async fn request(&self, call: Exchange<'_>) -> Result<Reply> {
        let mut notify = self.change.subscribe();
        let mut lease = self.lease().await?;
        let response = tokio::select! {
            biased;
            _ = notify.wait_for(|closed| *closed) => return Err(offline()),
            reply = lease.channel.as_mut().unwrap().exchange(call) => reply?,
        };
        lease.reusable = true;
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{duplex, DuplexStream};
    async fn pair() -> (Channel, DuplexStream) {
        let (stream, other) = duplex(4096);
        (Channel::open(stream).await.unwrap(), other)
    }

    #[tokio::test]
    async fn only_one_extra_socket_and_only_for_the_registered_group() {
        let (first, _a) = pair().await;
        let pool = ReturnPool::new(first, Some("A".into()));
        let (wrong, _b) = pair().await;
        assert!(!pool.attach("B", wrong));
        assert_eq!(pool.width(), 1);
        let (second, _c) = pair().await;
        assert!(pool.attach("A", second));
        let (third, _d) = pair().await;
        assert!(!pool.attach("A", third));
        let one = pool.lease().await.unwrap();
        let mut two = pool.lease().await.unwrap();
        assert_eq!(pool.width(), 2);
        assert!(timeout(Duration::from_millis(10), pool.lease())
            .await
            .is_err());
        drop(one);
        assert_eq!(pool.width(), 1);
        two.reusable = true;
        drop(two);
        assert!(pool.lease().await.is_ok());
        assert_eq!(pool.width(), 0);
    }

    #[tokio::test]
    async fn disconnect_unblocks_both_waiting_and_active_calls() {
        let (first, _a) = pair().await;
        let pool = Arc::new(ReturnPool::new(first, None));
        let (wrong, _b) = pair().await;
        assert!(!pool.attach("A", wrong));
        let mut requests = tokio::task::JoinSet::new();
        for _ in 0..2 {
            let path = pool.clone();
            requests.spawn(async move {
                path.request(Exchange::new(
                    Method::GET,
                    "/api/v1/health",
                    HeaderMap::new(),
                    Bytes::new(),
                ))
                .await
            });
        }
        timeout(Duration::from_secs(1), async {
            while pool.state.lock().unwrap().borrowed == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        pool.close();
        timeout(Duration::from_secs(1), async {
            while let Some(result) = requests.join_next().await {
                assert!(matches!(result.unwrap(), Err(CoreError::Transport(_))));
            }
        })
        .await
        .unwrap();
        assert_eq!(pool.width(), 0);
    }
}
