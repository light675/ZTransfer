// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Bounded synchronous I/O for independent, journaled paths in one bundle.
//! No worker outlives the group lock, including on error. The caller's
//! existing blocking thread handles one partition and joins all the others.

use crate::error::{CoreError, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

// Windows flushes on each file and rename. Keep the stricter mobile
// limit independent, including when the app is using a shared volume.
#[cfg(windows)]
const MAX_WORKERS: usize = 8;
#[cfg(not(windows))]
const MAX_WORKERS: usize = 4;
#[cfg(windows)]
const FILES_PER_WORKER: usize = 8;
#[cfg(not(windows))]
const FILES_PER_WORKER: usize = 24;

pub(super) fn visit<T: Send>(
    items: &mut [T],
    op: impl Fn(usize, &mut T) -> Result<()> + Sync,
) -> Result<()> {
    let n = items.len();
    let workers = (n / FILES_PER_WORKER).clamp(1, MAX_WORKERS);
    let stopped = AtomicBool::new(false);
    let process = |start: usize, entries: &mut [T]| {
        for (offset, item) in entries.iter_mut().enumerate() {
            if stopped.load(Ordering::Acquire) {
                break;
            }
            if let Err(error) = op(start + offset, item) {
                stopped.store(true, Ordering::Release);
                return Err(error);
            }
        }
        Ok(())
    };
    if workers == 1 {
        return process(0, items);
    }
    let width = n.div_ceil(workers);
    thread::scope(|scope| {
        let mut groups = items.chunks_mut(width).enumerate();
        let (_, first) = groups.next().expect("nonempty bundle");
        let mut threads = Vec::with_capacity(workers - 1);
        let process = &process;
        for (i, group) in groups {
            let worker = thread::Builder::new()
                .name("zt-file".into())
                .spawn_scoped(scope, move || process(i * width, group))?;
            threads.push(worker);
        }
        let mut result = process(0, first);
        for worker in threads {
            let joined = worker
                .join()
                .unwrap_or_else(|_| Err(CoreError::InvalidState("文件写入线程意外退出".into())));
            if result.is_ok() {
                result = joined;
            }
        }
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_use_the_original_member_numbers() {
        for count in [
            0, 1, 7, 8, 15, 16, 17, 23, 24, 47, 48, 49, 63, 64, 65, 72, 95, 96, 97, 499, 500,
        ] {
            let mut values = vec![None; count];
            visit(&mut values, |i, slot| {
                assert!(slot.is_none());
                *slot = Some(i);
                Ok(())
            })
            .unwrap();
            assert!(values.into_iter().enumerate().all(|(i, v)| v == Some(i)));
        }
    }

    #[test]
    fn propagate_failure_on_each_of_the_partitions() {
        for i in [1, 63, 126, 189, 251, 315, 376, 441, 499] {
            let mut values = vec![false; 500];
            let result = visit(&mut values, |index, v| {
                *v = true;
                if index == i {
                    return Err(CoreError::Cancelled);
                }
                Ok(())
            });
            assert!(matches!(result, Err(CoreError::Cancelled)));
            assert!(values[i]);
        }
    }
}
