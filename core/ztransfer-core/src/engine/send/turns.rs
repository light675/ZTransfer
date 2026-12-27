// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! A reverse link has at most two HTTP sockets. Letting two jobs wait
//! for consent on both sockets would prevent either from withdrawing.
//! Reserve in submission order, before acquiring shared worker capacity.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

type Queues = HashMap<Option<String>, VecDeque<Arc<Notify>>>;

#[derive(Clone, Default)]
pub(super) struct Turns(Arc<Mutex<Queues>>);

pub(super) struct Turn {
    owner: Turns,
    // None serializes first-time pairing while a single PIN is visible.
    peer: Option<String>,
    ready: Arc<Notify>,
}

impl Turns {
    pub(super) fn reserve(&self, peer: Option<String>) -> Turn {
        let ready = Arc::new(Notify::new());
        let mut queues = self.0.lock().unwrap();
        let q = queues.entry(peer.clone()).or_default();
        if q.is_empty() {
            ready.notify_one();
        }
        q.push_back(ready.clone());
        Turn {
            owner: self.clone(),
            peer,
            ready,
        }
    }
}

impl Turn {
    pub(super) async fn wait(&self) {
        self.ready.notified().await;
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut queues = self.owner.0.lock().unwrap();
        let Some(q) = queues.get_mut(&self.peer) else {
            return;
        };
        let first = q.front().is_some_and(|v| Arc::ptr_eq(v, &self.ready));
        q.retain(|v| !Arc::ptr_eq(v, &self.ready));
        if q.is_empty() {
            queues.remove(&self.peer);
        } else if first {
            q[0].notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{timeout, Duration};

    #[tokio::test]
    async fn queued_cancellation_never_overtakes_the_front() {
        let turns = Turns::default();
        let first = turns.reserve(None);
        let middle = turns.reserve(None);
        let next = turns.reserve(None);
        let other = turns.reserve(Some("B".into()));
        first.wait().await;
        other.wait().await;
        drop(middle);
        assert!(timeout(Duration::from_millis(20), next.wait())
            .await
            .is_err());
        drop(first);
        timeout(Duration::from_secs(1), next.wait()).await.unwrap();
        drop(next);
        drop(other);
        assert!(turns.0.lock().unwrap().is_empty());
    }
}
