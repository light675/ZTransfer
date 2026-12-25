// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * Bounded-memory async file chunking, 64-bit offset I/O, and streaming SHA-256
 * for HarmonyOS NEXT (`@kit.CoreFileKit` + `@kit.CryptoArchitectureKit`).
 * Never loads large files into memory and never blocks the ArkUI thread.
 */
import { fileIo as fs, picker } from '@kit.CoreFileKit';
import { cryptoFramework } from '@kit.CryptoArchitectureKit';
import {
  bytesToHex,
  computeFileVersionHash,
  computeTotalChunks,
  DEFAULT_CHUNK_SIZE,
  FileManifest,
  sha256Hex,
  VERSION_SAMPLE_BYTES
} from '../protocol/WireProtocol';

const STREAM_BUF_SIZE = 1024 * 1024; // 1 MiB bounded streaming buffer

export interface PickedFile {
  uri: string;
  fileName: string;
}

export async function pickFilesToSend(): Promise<PickedFile[]> {
  const docPicker = new picker.DocumentViewPicker();
  const options = new picker.DocumentSelectOptions();
  options.maxSelectNumber = 10;
  const uris = await docPicker.select(options);
  return uris.map((uri: string): PickedFile => {
    const decoded = decodeURIComponent(uri);
    const slashIdx = decoded.lastIndexOf('/');
    const fileName = slashIdx >= 0 ? decoded.slice(slashIdx + 1) : decoded;
    const item: PickedFile = { uri: uri, fileName: fileName };
    return item;
  });
}

export async function readExactChunkAt(
  fd: number,
  offset: number,
  length: number
): Promise<Uint8Array> {
  const buf = new ArrayBuffer(length);
  let filled = 0;
  while (filled < length) {
    const view = new Uint8Array(buf, filled, length - filled);
    const n = await fs.read(fd, view.buffer, {
      offset: offset + filled,
      length: length - filled
    });
    if (n <= 0) {
      throw new Error(`源文件提前到达 EOF（offset=${offset}, filled=${filled}/${length}）`);
    }
    filled += n;
  }
  return new Uint8Array(buf);
}

export async function writeAllChunkAt(
  fd: number,
  offset: number,
  data: Uint8Array
): Promise<void> {
  let written = 0;
  while (written < data.length) {
    const slice = data.subarray(written);
    const n = await fs.write(fd, slice.buffer, {
      offset: offset + written,
      length: slice.byteLength
    });
    if (n <= 0) {
      throw new Error(`写入临时文件失败（offset=${offset}）`);
    }
    written += n;
  }
}

export async function buildManifestFromUri(
  uri: string,
  relativePath: string,
  chunkSize: number = DEFAULT_CHUNK_SIZE
): Promise<FileManifest> {
  const file = await fs.open(uri, fs.OpenMode.READ_ONLY);
  try {
    const st = await fs.stat(file.fd);
    const sizeBytes = st.size;
    const mtimeUnixNs = st.mtime * 1_000_000_000;
    const totalChunks = computeTotalChunks(sizeBytes, chunkSize);

    const headLen = Math.min(sizeBytes, VERSION_SAMPLE_BYTES);
    const headBytes = headLen > 0 ? await readExactChunkAt(file.fd, 0, headLen) : new Uint8Array(0);
    const headSha = await sha256Hex(headBytes);

    const tailLen = Math.min(sizeBytes, VERSION_SAMPLE_BYTES);
    const tailBytes =
      tailLen > 0
        ? await readExactChunkAt(file.fd, sizeBytes - tailLen, tailLen)
        : new Uint8Array(0);
    const tailSha = await sha256Hex(tailBytes);

    const versionHash = await computeFileVersionHash(
      sizeBytes,
      mtimeUnixNs,
      chunkSize,
      headSha,
      tailSha
    );

    return {
      relative_path: relativePath,
      size_bytes: sizeBytes,
      mtime_unix_ns: mtimeUnixNs,
      chunk_size: chunkSize,
      total_chunks: totalChunks,
      head_sha256: headSha,
      tail_sha256: tailSha,
      file_version_hash: versionHash
    };
  } finally {
    await fs.close(file);
  }
}

export async function computeStreamingSha256(uri: string): Promise<[number, string]> {
  const file = await fs.open(uri, fs.OpenMode.READ_ONLY);
  try {
    const md = cryptoFramework.createMd('SHA256');
    const buf = new ArrayBuffer(STREAM_BUF_SIZE);
    let offset = 0;
    while (true) {
      const n = await fs.read(file.fd, buf, { offset, length: STREAM_BUF_SIZE });
      if (n <= 0) {
        break;
      }
      await md.update({ data: new Uint8Array(buf, 0, n) });
      offset += n;
    }
    const digest = await md.digest();
    return [offset, bytesToHex(digest.data)];
  } finally {
    await fs.close(file);
  }
}
