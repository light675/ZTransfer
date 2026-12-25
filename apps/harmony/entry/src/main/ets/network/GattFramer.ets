// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * BLE GATT framing & AD beacon parsing helpers shared by HarmonyOS Direct-Link modules.
 * Uses 20-byte ATT-minimum-safe chunks so writes/notifications never fail on 23-byte MTU.
 */

import { util } from '@kit.ArkTS';

export const ZTRANSFER_BLE_SERVICE_UUID = '0000fe74-0000-1000-8000-00805f9b34fb';
export const ZTRANSFER_BLE_PAIRING_CHAR_UUID = '7a540002-5a54-4652-8000-00805f9b34fb';
export const ZTRANSFER_BLE_INFO_CHAR_UUID = '7a540003-5a54-4652-8000-00805f9b34fb';
export const BLE_CCCD_UUID = '00002902-0000-1000-8000-00805f9b34fb';
export const ZTRANSFER_BLE_MFR_COMPANY_ID = 0x5A54;
export const SAFE_GATT_CHUNK_BYTES = 20;

const ZTRANSFER_BLE_SERVICE_UUID_16_LO = 0x74;
const ZTRANSFER_BLE_SERVICE_UUID_16_HI = 0xFE;

export class GattFrameBuffer {
  private chunks: Uint8Array[] = [];
  private expectedLen: number = -1;
  private totalReceived: number = 0;

  push(data: Uint8Array): string | undefined {
    if (this.expectedLen < 0) {
      if (data.byteLength < 4 || data[0] !== 0x5A || data[1] !== 0x54) {
        const dec = util.TextDecoder.create('utf-8');
        return dec.decodeToString(data);
      }
      this.expectedLen = (data[2] << 8) | data[3];
      const body = data.slice(4);
      this.chunks = [body];
      this.totalReceived = body.byteLength;
    } else {
      this.chunks.push(data);
      this.totalReceived += data.byteLength;
    }

    if (this.expectedLen >= 0 && this.totalReceived >= this.expectedLen) {
      const merged = new Uint8Array(this.expectedLen);
      let pos = 0;
      for (let i = 0; i < this.chunks.length && pos < this.expectedLen; i++) {
        const part = this.chunks[i];
        const copyLen = Math.min(part.byteLength, this.expectedLen - pos);
        merged.set(part.slice(0, copyLen), pos);
        pos += copyLen;
      }
      this.chunks = [];
      this.expectedLen = -1;
      this.totalReceived = 0;
      const dec = util.TextDecoder.create('utf-8');
      return dec.decodeToString(merged);
    }
    return undefined;
  }
}

export function encodeGattFrames(jsonText: string, maxChunkBytes: number): ArrayBuffer[] {
  const enc = new util.TextEncoder();
  const payload = enc.encodeInto(jsonText);
  if (payload.byteLength > 65535) {
    throw new Error(`GATT payload length ${payload.byteLength} exceeds 16-bit frame limit (65535)`);
  }
  const full = new Uint8Array(4 + payload.byteLength);
  full[0] = 0x5A;
  full[1] = 0x54;
  full[2] = (payload.byteLength >> 8) & 0xFF;
  full[3] = payload.byteLength & 0xFF;
  full.set(payload, 4);

  const out: ArrayBuffer[] = [];
  const step = Math.max(20, maxChunkBytes);
  for (let offset = 0; offset < full.byteLength; offset += step) {
    const end = Math.min(full.byteLength, offset + step);
    const slice = full.slice(offset, end);
    out.push(slice.buffer.slice(slice.byteOffset, slice.byteOffset + slice.byteLength));
  }
  return out;
}

export function stringToArrayBuffer(text: string): ArrayBuffer {
  const enc = new util.TextEncoder();
  const bytes = enc.encodeInto(text);
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
}

export function hexToArrayBuffer(hexStr: string): ArrayBuffer {
  const len = Math.floor(hexStr.length / 2);
  const out = new Uint8Array(len);
  for (let i = 0; i < len; i++) {
    out[i] = parseInt(hexStr.slice(i * 2, i * 2 + 2), 16);
  }
  return out.buffer;
}

export function bytesToHex(bytes: Uint8Array): string {
  let out = '';
  for (let i = 0; i < bytes.byteLength; i++) {
    const b = bytes[i];
    out += (b < 16 ? '0' : '') + b.toString(16);
  }
  return out;
}

/**
 * Parse raw BLE AD structures from `ScanResult.data` looking for:
 * - AD Type `0x16` (16-bit Service Data) with UUID `0xFE74` (Windows 11 GattServiceProvider)
 * - AD Type `0xFF` (Manufacturer Specific Data) with Company ID `0x5A54` (HarmonyOS peer)
 */
export function extractZTransferBeaconHex(advRaw: ArrayBuffer): string | undefined {
  const bytes = new Uint8Array(advRaw);
  const wantMfrLo = ZTRANSFER_BLE_MFR_COMPANY_ID & 0xFF;
  const wantMfrHi = (ZTRANSFER_BLE_MFR_COMPANY_ID >> 8) & 0xFF;
  let i = 0;
  while (i < bytes.byteLength) {
    const fieldLen = bytes[i];
    if (fieldLen === 0 || i + fieldLen >= bytes.byteLength) {
      break;
    }
    const adType = bytes[i + 1];
    if (adType === 0x16 && fieldLen >= 4) {
      const uuidLo = bytes[i + 2];
      const uuidHi = bytes[i + 3];
      if (uuidLo === ZTRANSFER_BLE_SERVICE_UUID_16_LO && uuidHi === ZTRANSFER_BLE_SERVICE_UUID_16_HI) {
        const payload = bytes.slice(i + 4, i + 1 + fieldLen);
        return bytesToHex(payload);
      }
    } else if (adType === 0xFF && fieldLen >= 4) {
      const cidLo = bytes[i + 2];
      const cidHi = bytes[i + 3];
      if (cidLo === wantMfrLo && cidHi === wantMfrHi) {
        const payload = bytes.slice(i + 4, i + 1 + fieldLen);
        return bytesToHex(payload);
      }
    }
    i += fieldLen + 1;
  }
  return undefined;
}
