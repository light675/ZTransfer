// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

use crate::error::{CoreError, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Deterministic fault injection points used exclusively in tests and CLI
/// recovery harnesses to verify crash consistency and disk-full behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultPoint {
    BeforeTempWrite,
    AfterTempWriteBeforeFsync,
    AfterFsyncBeforeDbCommit,
    AfterDbCommitBeforeAck,
    AfterFileCommitBeforeFinalizeDb,
    AfterFinalizeDbBeforeAck,
    SimulatedDiskFull,
}

impl FaultPoint {
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "before_temp_write" => Ok(Self::BeforeTempWrite),
            "after_temp_write_before_fsync" => Ok(Self::AfterTempWriteBeforeFsync),
            "after_fsync_before_db_commit" => Ok(Self::AfterFsyncBeforeDbCommit),
            "after_db_commit_before_ack" => Ok(Self::AfterDbCommitBeforeAck),
            "after_file_commit_before_finalize_db" => Ok(Self::AfterFileCommitBeforeFinalizeDb),
            "after_finalize_db_before_ack" => Ok(Self::AfterFinalizeDbBeforeAck),
            "simulated_disk_full" => Ok(Self::SimulatedDiskFull),
            _ => Err(CoreError::InvalidState(format!("unknown fault point: {s}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultAction {
    /// Terminate the OS process immediately (simulating power loss / SIGKILL).
    ExitProcess(i32),
    /// Return a simulated error (e.g., disk full or transport drop) without exiting.
    ReturnError,
}

#[derive(Debug, Clone)]
pub struct FaultRule {
    pub point: FaultPoint,
    /// Optional chunk index to trigger on (`None` matches finalize / any chunk).
    pub target_chunk: Option<u64>,
    pub action: FaultAction,
    fired: Arc<AtomicBool>,
}

impl FaultRule {
    pub fn new(point: FaultPoint, target_chunk: Option<u64>, action: FaultAction) -> Self {
        Self {
            point,
            target_chunk,
            action,
            fired: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn parse_cli_spec(spec: &str) -> Result<Self> {
        // Format: <point>[:<chunk_index>][:error]
        let parts: Vec<&str> = spec.split(':').collect();
        let point = FaultPoint::parse(parts[0])?;
        let mut target_chunk = None;
        let mut action = if point == FaultPoint::SimulatedDiskFull {
            FaultAction::ReturnError
        } else {
            FaultAction::ExitProcess(86)
        };
        for part in &parts[1..] {
            if *part == "error" {
                action = FaultAction::ReturnError;
            } else if *part == "exit" {
                action = FaultAction::ExitProcess(86);
            } else if let Ok(idx) = part.parse::<u64>() {
                target_chunk = Some(idx);
            } else {
                return Err(CoreError::InvalidState(format!(
                    "invalid fault spec token '{part}' in '{spec}'"
                )));
            }
        }
        Ok(Self::new(point, target_chunk, action))
    }
}

#[derive(Debug, Clone, Default)]
pub struct FaultInjector {
    rules: Vec<FaultRule>,
}

impl FaultInjector {
    pub fn none() -> Self {
        Self { rules: Vec::new() }
    }

    pub fn with_rule(rule: FaultRule) -> Self {
        Self { rules: vec![rule] }
    }

    pub fn trigger(&self, point: FaultPoint, chunk_index: Option<u64>) -> Result<()> {
        for rule in &self.rules {
            if rule.point != point {
                continue;
            }
            if let Some(expected_chunk) = rule.target_chunk {
                if chunk_index != Some(expected_chunk) {
                    continue;
                }
            }
            if rule
                .fired
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                match rule.action {
                    FaultAction::ExitProcess(code) => {
                        tracing::warn!(
                            ?point,
                            ?chunk_index,
                            code,
                            "fault injector terminating process"
                        );
                        std::process::exit(code);
                    }
                    FaultAction::ReturnError => {
                        if point == FaultPoint::SimulatedDiskFull {
                            return Err(CoreError::InsufficientStorage {
                                needed_bytes: 1,
                                available_bytes: 0,
                            });
                        }
                        return Err(CoreError::Transport(format!(
                            "injected fault at {point:?} (chunk {chunk_index:?})"
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}
