// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Expensive receive operations have a scope, not a persistent protocol
//! status. Dropping a guard on cancellation, error or panic clears it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy)]
pub(super) enum Phase {
    Checking,
    Verifying,
    Extracting,
    Member,
}

impl Phase {
    /// Retain the busy guard so discard remains serialized, even when
    /// the member verification is too short for a separate UI state.
    pub(super) fn for_file(self, in_batch: bool, bytes: u64) -> Self {
        if in_batch && bytes <= u64::from(crate::protocol::DEFAULT_CHUNK_SIZE) {
            Self::Member
        } else {
            self
        }
    }
}

#[derive(Default)]
struct Activity {
    active: [usize; 4],
    // Transient writes are not durable acknowledgements. One batch task
    // lock permits only one group to publish under this id at a time.
    written: usize,
    group: usize,
    inspected: u64,
    expected: u64,
}

#[derive(Default, Clone)]
pub(crate) struct Phases(Arc<Mutex<HashMap<String, Activity>>>);

pub(super) struct Work {
    table: Phases,
    id: String,
    phase: Phase,
}

impl Phases {
    pub(super) fn start(&self, id: &str, phase: Phase) -> Work {
        let id = id.to_owned();
        let mut active = self.0.lock().unwrap();
        active.entry(id.clone()).or_default().active[phase as usize] += 1;
        Work {
            table: self.clone(),
            id,
            phase,
        }
    }

    pub(super) fn saving(&self, id: &str, files: usize) -> Work {
        let work = self.start(id, Phase::Extracting);
        if let Some(row) = self.0.lock().unwrap().get_mut(id) {
            row.written = 0;
            row.group = files;
        }
        work
    }

    pub(crate) fn writes(&self, id: &str) -> (usize, usize) {
        self.0
            .lock()
            .unwrap()
            .get(id)
            .map_or((0, 0), |a| (a.written, a.group))
    }

    pub(crate) fn reading(&self, id: &str) -> Option<(u64, u64)> {
        let table = self.0.lock().unwrap();
        let row = table.get(id)?;
        (row.expected > 0).then_some((row.inspected, row.expected))
    }

    pub(crate) fn current(&self, id: &str) -> Option<&'static str> {
        self.0.lock().unwrap().get(id).map(|c| {
            if c.active[Phase::Checking as usize] != 0 {
                "checking_resume"
            } else if c.active[Phase::Extracting as usize] != 0 {
                "saving_files"
            } else if c.active[Phase::Verifying as usize] != 0 {
                "verifying"
            } else {
                "in_progress"
            }
        })
    }
}

impl Work {
    /// Bytes read from disk in this phase only. Never advance the receipt
    /// log or turn a completed read into a completed transfer.
    pub(super) fn read_bytes(&self, done: u64, total: u64) {
        if total < 8 * 1024 * 1024 {
            return;
        }
        if let Some(row) = self.table.0.lock().unwrap().get_mut(&self.id) {
            row.expected = total;
            row.inspected = done.min(total);
        }
    }

    pub(super) fn wrote_file(&self) {
        if let Some(row) = self.table.0.lock().unwrap().get_mut(&self.id) {
            row.written = (row.written + 1).min(row.group);
        }
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let mut active = self.table.0.lock().unwrap();
        if let Some(row) = active.get_mut(&self.id) {
            row.active[self.phase as usize] -= 1;
            if matches!(self.phase, Phase::Checking | Phase::Verifying) {
                row.expected = 0;
                row.inspected = 0;
            }
            if row.active[Phase::Extracting as usize] == 0 {
                row.written = 0;
                row.group = 0;
            }
            if row.active.iter().all(|n| *n == 0) {
                active.remove(&self.id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disk_verification_has_its_own_progress_and_lifetime() {
        const MIB: u64 = 1024 * 1024;
        let table = Phases::default();
        let step = table.start("one", Phase::Checking);
        assert!(table.reading("one").is_none());
        step.read_bytes(4 * MIB, 12 * MIB);
        assert_eq!(table.reading("one"), Some((4 * MIB, 12 * MIB)));
        assert!(table.reading("another").is_none());
        drop(step);
        assert!(table.reading("one").is_none());
        let step = table.start("one", Phase::Verifying);
        step.read_bytes(21 * MIB, 20 * MIB);
        assert_eq!(table.reading("one"), Some((20 * MIB, 20 * MIB)));
        drop(step);
        assert!(table.reading("one").is_none());
    }
    #[test]
    fn one_chunk_members_keep_the_parent_active_without_masking_long_verification() {
        let phases = Phases::default();
        let len = u64::from(crate::protocol::DEFAULT_CHUNK_SIZE);
        let a = phases.start("album", Phase::Verifying.for_file(true, len));
        let b = phases.start("album", Phase::Checking.for_file(true, len - 1));
        assert_eq!(phases.current("album"), Some("in_progress"));
        let big = phases.start("album", Phase::Verifying.for_file(true, len + 1));
        assert_eq!(phases.current("album"), Some("verifying"));
        drop(big);
        drop(a);
        assert_eq!(phases.current("album"), Some("in_progress"));
        drop(b);
        assert_eq!(phases.current("album"), None);
        let _standalone = phases.start("solo", Phase::Checking.for_file(false, len));
        assert_eq!(phases.current("solo"), Some("checking_resume"));
    }
    #[test]
    fn publication_progress_is_scoped_to_one_group() {
        let phases = Phases::default();
        let _other = phases.start("job", Phase::Verifying);
        let saving = phases.saving("job", 500);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..64 {
                        saving.wrote_file();
                    }
                });
            }
        });
        assert_eq!(phases.writes("job"), (256, 500));
        assert_eq!(phases.writes("other"), (0, 0));
        drop(saving);
        assert_eq!(phases.writes("job"), (0, 0));
        let _next = phases.saving("job", 3);
        assert_eq!(phases.writes("job"), (0, 3));
    }
    #[test]
    fn independent_folder_members_share_the_activity_lifetime() {
        let phases = Phases::default();
        let one = phases.start("folder", Phase::Verifying);
        let two = phases.start("folder", Phase::Verifying);
        let three = phases.start("folder", Phase::Checking);
        assert_eq!(phases.current("folder"), Some("checking_resume"));
        drop(three);
        drop(one);
        assert_eq!(phases.current("folder"), Some("verifying"));
        let four = phases.start("folder", Phase::Extracting);
        assert_eq!(phases.current("folder"), Some("saving_files"));
        assert_eq!(phases.current("other"), None);
        drop(four);
        drop(two);
        assert_eq!(phases.current("folder"), None);
    }
}
