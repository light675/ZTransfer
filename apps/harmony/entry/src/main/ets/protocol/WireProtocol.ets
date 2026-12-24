// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * Wire-compatible ztransfer/1 protocol definitions for HarmonyOS NEXT.
 * Mirrors `core/ztransfer-core/src/protocol.rs` and `crypto.rs` token scoping.
 */
import { cryptoFramework } from '@kit.CryptoArchitectureKit';

export const PROTOCOL_VERSION: number = 1;
export const DEFAULT_CHUNK_SIZE: number = 8 * 1024 * 1024; // 8 MiB
export const VERSION_SAMPLE_BYTES: number = 1024 * 1024;   // 1 MiB

export const HDR_AUTH = 'x-ztransfer-auth';
export const HDR_OFFSET = 'x-ztransfer-offset';
export const HDR_LENGTH = 'x-ztransfer-length';
export const HDR_CHUNK_SHA256 = 'x-ztransfer-chunk-sha256';
export const HDR_FILE_VERSION = 'x-ztransfer-file-version-hash';

export type TransferDirection = 'upload' | 'pull';
export type ConflictPolicy = 'rename' | 'reject';
export type TransferStatus =
  | 'proposed'
  | 'in_progress'
  | 'paused_insufficient_storage'
  | 'paused_cancelled'
  | 'rejected'
  | 'source_changed'
  | 'corrupted_temp'
  | 'completed';

export interface FileManifest {
  relative_path: string;
  size_bytes: number;
  mtime_unix_ns: number;
  chunk_size: number;
  total_chunks: number;
  head_sha256: string;
  tail_sha256: string;
  file_version_hash: string;
}

export interface ChunkDigest {
  chunk_index: number;
  sha256: string;
}

export interface ProposeTransferRequest {
  protocol_version: number;
  transfer_id: string;
  direction: TransferDirection;
  manifest: FileManifest;
  conflict_policy: ConflictPolicy;
}

export interface ProposeTransferResponse {
  accepted: boolean;
  transfer_id: string;
  status: TransferStatus;
  negotiated_chunk_size: number;
  committed_chunks: number[];
  committed_bytes: number;
  committed_sample_hashes: ChunkDigest[];
  final_sha256?: string;
  final_path?: string;
  reason?: string;
}

export interface TransferStatusResponse {
  transfer_id: string;
  status: TransferStatus;
  file_version_hash: string;
  size_bytes: number;
  chunk_size: number;
  total_chunks: number;
  committed_chunks: number[];
  committed_bytes: number;
  committed_sample_hashes: ChunkDigest[];
  final_sha256?: string;
  final_path?: string;
  last_error?: string;
}

export interface ChunkAckResponse {
  transfer_id: string;
  chunk_index: number;
  committed: boolean;
  already_committed: boolean;
  committed_bytes: number;
}

export interface FinalizeResponse {
  transfer_id: string;
  status: TransferStatus;
  final_sha256: string;
  final_path: string;
  already_completed: boolean;
}

export interface PullOffer {
  transfer_id: string;
  sender_fingerprint: string;
  receiver_fingerprint: string;
  manifest: FileManifest;
  expected_file_sha256: string;
  status: TransferStatus;
}

export function computeTotalChunks(sizeBytes: number, chunkSize: number): number {
  if (sizeBytes === 0) {
    return 0;
  }
  return Math.ceil(sizeBytes / chunkSize);
}

export function computeChunkBounds(
  sizeBytes: number,
  chunkSize: number,
  chunkIndex: number
): [number, number] {
  const offset = chunkIndex * chunkSize;
  const remaining = sizeBytes - offset;
  const len = Math.min(remaining, chunkSize);
  return [offset, len];
}

export function bytesToHex(bytes: Uint8Array): string {
  let out = '';
  for (let i = 0; i < bytes.length; i++) {
    out += bytes[i].toString(16).padStart(2, '0');
  }
  return out;
}

export function hexToBytes(hex: string): Uint8Array {
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) {
    out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

export function utf8ToBytes(text: string): Uint8Array {
  const arr: number[] = [];
  for (let i = 0; i < text.length; i++) {
    let c = text.charCodeAt(i);
    if (c < 0x80) {
      arr.push(c);
    } else if (c < 0x800) {
      arr.push(0xc0 | (c >> 6), 0x80 | (c & 0x3f));
    } else {
      arr.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 0x3f), 0x80 | (c & 0x3f));
    }
  }
  return new Uint8Array(arr);
}

function u64LeBytes(value: number): Uint8Array {
  const big = BigInt(Math.trunc(value));
  const out = new Uint8Array(8);
  for (let i = 0; i < 8; i++) {
    out[i] = Number((big >> BigInt(i * 8)) & 0xffn);
  }
  return out;
}

function u32LeBytes(value: number): Uint8Array {
  const out = new Uint8Array(4);
  out[0] = value & 0xff;
  out[1] = (value >>> 8) & 0xff;
  out[2] = (value >>> 16) & 0xff;
  out[3] = (value >>> 24) & 0xff;
  return out;
}

function concatBytes(parts: Uint8Array[]): Uint8Array {
  let total = 0;
  for (const p of parts) {
    total += p.length;
  }
  const merged = new Uint8Array(total);
  let pos = 0;
  for (const p of parts) {
    merged.set(p, pos);
    pos += p.length;
  }
  return merged;
}

export async function sha256Hex(data: Uint8Array): Promise<string> {
  const md = cryptoFramework.createMd('SHA256');
  if (data.length > 0) {
    await md.update({ data });
  }
  const digest = await md.digest();
  return bytesToHex(digest.data);
}

/**
 * Matches `FileManifest::compute_version_hash` in Rust `ztransfer-core`.
 */
export async function computeFileVersionHash(
  sizeBytes: number,
  mtimeUnixNs: number,
  chunkSize: number,
  headSha256: string,
  tailSha256: string
): Promise<string> {
  const payload = concatBytes([
    utf8ToBytes('ztransfer-file-version-v1\0'),
    u64LeBytes(sizeBytes),
    u64LeBytes(mtimeUnixNs),
    u32LeBytes(chunkSize),
    utf8ToBytes(headSha256),
    new Uint8Array([0]),
    utf8ToBytes(tailSha256)
  ]);
  return await sha256Hex(payload);
}

/**
 * Matches `derive_session_secret` in Rust `ztransfer-core`.
 */
export async function deriveSessionSecret(
  pairingNonce: string,
  sessionId: string,
  fpA: string,
  fpB: string
): Promise<Uint8Array> {
  const first = fpA <= fpB ? fpA : fpB;
  const second = fpA <= fpB ? fpB : fpA;
  const payload = concatBytes([
    utf8ToBytes('ztransfer-session-secret-v1\0'),
    utf8ToBytes(pairingNonce),
    new Uint8Array([0]),
    utf8ToBytes(sessionId),
    new Uint8Array([0]),
    utf8ToBytes(first),
    new Uint8Array([0]),
    utf8ToBytes(second)
  ]);
  const md = cryptoFramework.createMd('SHA256');
  await md.update({ data: payload });
  const digest = await md.digest();
  return digest.data;
}

/**
 * Matches `issue_transfer_token` (HMAC-SHA256) in Rust `ztransfer-core`.
 */
export async function issueTransferToken(
  sessionSecret: Uint8Array,
  transferId: string,
  senderFp: string,
  receiverFp: string,
  direction: TransferDirection,
  expiresAtUnix: number
): Promise<string> {
  const symGen = cryptoFramework.createSymKeyGenerator('HMAC');
  const symKey = await symGen.convertKey({ data: sessionSecret });
  const mac = cryptoFramework.createMac('SHA256');
  await mac.init(symKey);
  const msg = concatBytes([
    utf8ToBytes('ztransfer-token-v1\0'),
    utf8ToBytes(transferId),
    new Uint8Array([0]),
    utf8ToBytes(senderFp),
    new Uint8Array([0]),
    utf8ToBytes(receiverFp),
    new Uint8Array([0]),
    utf8ToBytes(direction),
    new Uint8Array([0]),
    u64LeBytes(expiresAtUnix)
  ]);
  await mac.update({ data: msg });
  const out = await mac.doFinal();
  return `v1.${expiresAtUnix}.${bytesToHex(out.data)}`;
}
