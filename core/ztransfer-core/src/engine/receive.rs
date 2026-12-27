// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Sample durable receiver receipts on the UI polling cadence. No extra DB
//! writes or timer thread. A restart, repair or reconnect starts a new
//! measurement and never treats recovered bytes as network throughput.

use super::LiveTransferView;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(3);
const SAMPLE: Duration = Duration::from_millis(200);
const IDLE: Duration = Duration::from_secs(25);

struct Window {
    samples: VecDeque<(Instant, u64)>,
    advanced: Instant,
    bytes: u64,
}

impl Window {
    fn new(now: Instant, bytes: u64) -> Self {
        Self {
            samples: VecDeque::from([(now, bytes)]),
            advanced: now,
            bytes,
        }
    }

    fn update(&mut self, now: Instant, bytes: u64) -> (f64, bool) {
        let idle = now.saturating_duration_since(self.advanced);
        if bytes < self.bytes || (bytes != self.bytes && idle >= IDLE) {
            *self = Self::new(now, bytes);
            return (0.0, false);
        }
        if bytes > self.bytes {
            self.advanced = now;
            self.bytes = bytes;
        }
        if now.saturating_duration_since(self.advanced) >= WINDOW {
            self.samples.clear();
            self.samples.push_back((now, bytes));
            return (0.0, idle >= IDLE);
        }
        // Many callers may poll concurrently. Bound each series and avoid
        // dividing an 8 MiB commit by one very short poll interval.
        if self
            .samples
            .back()
            .is_none_or(|(t, _)| now.saturating_duration_since(*t) >= SAMPLE)
        {
            self.samples.push_back((now, bytes));
        }
        while self.samples.len() > 1 && now.saturating_duration_since(self.samples[1].0) >= WINDOW {
            self.samples.pop_front();
        }
        let (first, start) = self.samples[0];
        let elapsed = now.saturating_duration_since(first);
        let rate = if elapsed < SAMPLE || elapsed > WINDOW + WINDOW {
            0.0
        } else {
            (bytes - start) as f64 / elapsed.as_secs_f64()
        };
        (rate, false)
    }
}

#[derive(Default)]
pub(super) struct ReceiveRates(HashMap<String, Window>);

impl ReceiveRates {
    pub(super) fn update(&mut self, now: Instant, items: &mut [LiveTransferView]) {
        let mut active = HashMap::with_capacity(self.0.len());
        for item in items {
            if item.direction != "receive" || item.status != "in_progress" {
                continue;
            }
            let id = &item.transfer_id;
            let mut window = self
                .0
                .remove(id)
                .unwrap_or_else(|| Window::new(now, item.committed_bytes));
            let (rate, idle) = window.update(now, item.committed_bytes);
            item.bytes_per_sec = rate;
            if idle {
                // A slow or disconnected sender may later resume. Leave
                // the receipt untouched until an authenticated operation.
                item.status = "waiting_data".to_owned();
            }
            active.insert(id.clone(), window);
        }
        self.0 = active;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes_resumed_bytes_and_restarts_after_repair() {
        let t = Instant::now();
        let mut meter = Window::new(t, 1024);
        assert_eq!(meter.update(t, 1024), (0.0, false));
        assert_eq!(
            meter.update(t + Duration::from_secs(1), 1044),
            (20.0, false)
        );
        assert_eq!(
            meter.update(t + Duration::from_secs(2), 1064),
            (20.0, false)
        );
        assert_eq!(meter.update(t + Duration::from_secs(3), 8), (0.0, false));
        assert_eq!(meter.update(t + Duration::from_secs(4), 18), (10.0, false));
    }

    #[test]
    fn idle_has_no_phantom_rate_and_new_activity_is_seen() {
        let t = Instant::now();
        let mut meter = Window::new(t, 0);
        for n in 1..=5000 {
            meter.update(t + Duration::from_millis(n), n);
        }
        assert!(meter.samples.len() < 18);
        assert_eq!(meter.update(t + Duration::from_secs(9), 5000), (0.0, false));
        assert_eq!(meter.update(t + Duration::from_secs(40), 5000), (0.0, true));
        assert_eq!(
            meter.update(t + Duration::from_secs(41), 9000),
            (0.0, false)
        );
        assert_eq!(
            meter.update(t + Duration::from_secs(42), 9100),
            (100.0, false)
        );
    }

    #[test]
    fn terminal_and_checking_rows_retire_windows_without_touching_uploads() {
        let t = Instant::now();
        let mut meter = ReceiveRates::default();
        let mut rows = [
            LiveTransferView {
                transfer_id: "rx".into(),
                direction: "receive".into(),
                status: "in_progress".into(),
                ..Default::default()
            },
            LiveTransferView {
                transfer_id: "tx".into(),
                direction: "upload".into(),
                status: "in_progress".into(),
                bytes_per_sec: 345.0,
                ..Default::default()
            },
        ];
        meter.update(t, &mut rows);
        rows[0].committed_bytes = 100;
        meter.update(t + Duration::from_secs(1), &mut rows);
        assert_eq!(rows[0].bytes_per_sec, 100.0);
        assert_eq!(rows[1].bytes_per_sec, 345.0);
        rows[0].status = "checking_resume".into();
        meter.update(t + Duration::from_secs(3), &mut rows);
        assert!(meter.0.is_empty());
        rows[0].status = "in_progress".into();
        rows[0].committed_bytes = 1000;
        meter.update(t + Duration::from_secs(4), &mut rows);
        assert_eq!(rows[0].bytes_per_sec, 0.0);
    }
}
