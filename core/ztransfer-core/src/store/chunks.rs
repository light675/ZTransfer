// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

//! Shared durability boundary for upload and pull. Data has already been
//! authenticated, decompressed, checked against the manifest and hashed.
//! Only one writer per transfer may call this at a time.
use super::*;
use crate::fault::{FaultInjector, FaultPoint};
use crate::storage::{check_disk_space, write_all_at};
use bytes::Bytes;

pub(crate) struct VerifiedChunk {
    pub index: u64,
    pub offset: u64,
    pub raw: Bytes,
    pub sha256: String,
}

impl VerifiedChunk {
    pub(crate) fn commit(
        self,
        store: &StateStore,
        fi: &FaultInjector,
        record: &TransferRecord,
    ) -> Result<(bool, u64)> {
        let ack = self
            .write_receipt(store, fi, record)
            .inspect_err(|err| store.receive_failed(&record.transfer_id, err))?;
        // A lost reply cannot invalidate a durable receipt. The sender is
        // allowed to retry this same chunk even without a new proposal.
        fi.trigger(FaultPoint::AfterDbCommitBeforeAck, Some(self.index))?;
        Ok(ack)
    }

    fn write_receipt(
        &self,
        store: &StateStore,
        fi: &FaultInjector,
        record: &TransferRecord,
    ) -> Result<(bool, u64)> {
        let id = &record.transfer_id;
        let check = |point| fi.trigger(point, Some(self.index));
        check(FaultPoint::SimulatedDiskFull)?;
        check_disk_space(record.stage_root()?, self.raw.len() as u64)?;
        check(FaultPoint::BeforeTempWrite)?;
        let file = store.owned_stage(id, Path::new(&record.temp_path))?;
        write_all_at(&file, self.offset, &self.raw)?;
        check(FaultPoint::AfterTempWriteBeforeFsync)?;
        file.sync_data()?;
        check(FaultPoint::AfterFsyncBeforeDbCommit)?;
        store.record_committed_chunk(
            id,
            self.index,
            self.offset,
            self.raw.len() as u32,
            &self.sha256,
        )
    }
}
