// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * Wire-compatible ztransfer/1 HTTPS/mTLS client for HarmonyOS NEXT.
 * Connects ONLY to the verified peer fingerprint over TLS 1.3 (never plaintext HTTP,
 * never skipping certificate pinning).
 */
import { socket } from '@kit.NetworkKit';
import { fileIo as fs } from '@kit.CoreFileKit';
import {
  ChunkAckResponse,
  computeChunkBounds,
  DEFAULT_CHUNK_SIZE,
  FinalizeResponse,
  HDR_AUTH,
  HDR_CHUNK_SHA256,
  HDR_FILE_VERSION,
  HDR_LENGTH,
  HDR_OFFSET,
  issueTransferToken,
  ProposeTransferRequest,
  ProposeTransferResponse,
  PROTOCOL_VERSION,
  sha256Hex,
  utf8ToBytes
} from '../protocol/WireProtocol';
import {
  buildManifestFromUri,
  computeStreamingSha256,
  readExactChunkAt
} from '../storage/FileChunker';

export interface PeerConnectionConfig {
  host: string;
  port: number;
  expectedServerFingerprint: string;
  localFingerprint: string;
  clientCertPem: string;
  clientKeyPem: string;
  pinnedServerCertPem: string;
  sessionSecret: Uint8Array;
}

export interface ProgressSnapshot {
  transferId: string;
  committedBytes: number;
  totalBytes: number;
  bytesPerSec: number;
}

interface HttpRawResponse {
  statusCode: number;
  body: Uint8Array;
}

export class MtlsTransferClient {
  private cfg: PeerConnectionConfig;
  private cancelled: boolean = false;

  constructor(cfg: PeerConnectionConfig) {
    this.cfg = cfg;
  }

  cancel(): void {
    this.cancelled = true;
  }

  updateEndpoint(host: string, port: number): void {
    this.cfg.host = host;
    this.cfg.port = port;
  }

  /**
   * Upload a HarmonyOS file URI to the Windows ZTransfer server with chunk SHA-256,
   * source version verification, and automatic resume skipping committed chunks.
   */
  async uploadFile(
    transferId: string,
    fileUri: string,
    relativePath: string,
    onProgress: (p: ProgressSnapshot) => void
  ): Promise<FinalizeResponse> {
    this.cancelled = false;
    const startedMs = Date.now();
    const manifest = await buildManifestFromUri(fileUri, relativePath, DEFAULT_CHUNK_SIZE);
    const [fullSize, fullSha256] = await computeStreamingSha256(fileUri);
    if (fullSize !== manifest.size_bytes) {
      throw new Error('源文件在计算摘要期间发生变化，已中止任务');
    }

    const nowSecs = Math.floor(Date.now() / 1000);
    const authToken = await issueTransferToken(
      this.cfg.sessionSecret,
      transferId,
      this.cfg.localFingerprint,
      this.cfg.expectedServerFingerprint,
      'upload',
      nowSecs + 600
    );

    const proposeBody: ProposeTransferRequest = {
      protocol_version: PROTOCOL_VERSION,
      transfer_id: transferId,
      direction: 'upload',
      manifest,
      conflict_policy: 'rename'
    };
    const proposeRespRaw = await this.request(
      'POST',
      '/api/v1/transfers/propose',
      {
        [HDR_AUTH]: authToken,
        'content-type': 'application/json'
      },
      utf8ToBytes(JSON.stringify(proposeBody))
    );
    const proposeResp = this.parseJson<ProposeTransferResponse>(proposeRespRaw);
    if (!proposeResp.accepted) {
      throw new Error(proposeResp.reason ?? '接收端拒绝了传输请求');
    }
    if (proposeResp.status === 'completed' && proposeResp.final_sha256 === fullSha256) {
      return {
        transfer_id: transferId,
        status: 'completed',
        final_sha256: proposeResp.final_sha256,
        final_path: proposeResp.final_path ?? '',
        already_completed: true
      };
    }

    const committedSet = new Set<number>(proposeResp.committed_chunks);
    const file = await fs.open(fileUri, fs.OpenMode.READ_ONLY);
    let sessionSentBytes = 0;

    try {
      // Verify committed sample chunks still match local source file.
      for (const sample of proposeResp.committed_sample_hashes) {
        const [off, len] = computeChunkBounds(manifest.size_bytes, manifest.chunk_size, sample.chunk_index);
        const bytes = await readExactChunkAt(file.fd, off, len);
        const digest = await sha256Hex(bytes);
        if (digest !== sample.sha256) {
          throw new Error(`源文件第 ${sample.chunk_index} 块已变化，禁止拼接不同版本`);
        }
      }

      for (let idx = 0; idx < manifest.total_chunks; idx++) {
        if (this.cancelled) {
          throw new Error('用户已取消传输（已提交进度已保留，可断点续传）');
        }
        if (committedSet.has(idx)) {
          continue;
        }
        const [offset, len] = computeChunkBounds(manifest.size_bytes, manifest.chunk_size, idx);
        const chunkData = await readExactChunkAt(file.fd, offset, len);
        const chunkSha = await sha256Hex(chunkData);
        const chunkToken = await issueTransferToken(
          this.cfg.sessionSecret,
          transferId,
          this.cfg.localFingerprint,
          this.cfg.expectedServerFingerprint,
          'upload',
          Math.floor(Date.now() / 1000) + 600
        );

        const putResp = await this.request(
          'PUT',
          `/api/v1/transfers/${transferId}/chunks/${idx}`,
          {
            [HDR_AUTH]: chunkToken,
            [HDR_OFFSET]: String(offset),
            [HDR_LENGTH]: String(len),
            [HDR_CHUNK_SHA256]: chunkSha,
            [HDR_FILE_VERSION]: manifest.file_version_hash,
            'content-type': 'application/octet-stream'
          },
          chunkData
        );
        const ack = this.parseJson<ChunkAckResponse>(putResp);
        sessionSentBytes += len;
        const elapsedSec = Math.max(0.001, (Date.now() - startedMs) / 1000);
        onProgress({
          transferId,
          committedBytes: ack.committed_bytes,
          totalBytes: manifest.size_bytes,
          bytesPerSec: sessionSentBytes / elapsedSec
        });
      }
    } finally {
      await fs.close(file);
    }

    const finToken = await issueTransferToken(
      this.cfg.sessionSecret,
      transferId,
      this.cfg.localFingerprint,
      this.cfg.expectedServerFingerprint,
      'upload',
      Math.floor(Date.now() / 1000) + 600
    );
    const finResp = await this.request(
      'POST',
      `/api/v1/transfers/${transferId}/finalize`,
      {
        [HDR_AUTH]: finToken,
        'content-type': 'application/json'
      },
      utf8ToBytes(
        JSON.stringify({
          expected_size_bytes: manifest.size_bytes,
          expected_file_sha256: fullSha256
        })
      )
    );
    return this.parseJson<FinalizeResponse>(finResp);
  }

  /**
   * Perform a single HTTP/1.1 request over pinned mTLS 1.3 TLSSocket.
   */
  private async request(
    method: string,
    path: string,
    headers: Record<string, string>,
    body: Uint8Array
  ): Promise<HttpRawResponse> {
    const tls = socket.constructTLSSocketInstance();
    await tls.bind({ address: '0.0.0.0', port: 0, family: 1 });
    await tls.connect({
      address: { address: this.cfg.host, port: this.cfg.port, family: 1 },
      secureOptions: {
        ca: [this.cfg.pinnedServerCertPem],
        cert: this.cfg.clientCertPem,
        key: this.cfg.clientKeyPem,
        protocols: [socket.Protocol.TLSv13],
        useRemoteCipherPrefer: true
      }
    });

    const headerLines: string[] = [
      `${method} ${path} HTTP/1.1`,
      'Host: ztransfer.local',
      `Content-Length: ${body.byteLength}`,
      'Connection: close'
    ];
    for (const [k, v] of Object.entries(headers)) {
      headerLines.push(`${k}: ${v}`);
    }
    const headBytes = utf8ToBytes(headerLines.join('\r\n') + '\r\n\r\n');
    const reqBuf = new Uint8Array(headBytes.length + body.length);
    reqBuf.set(headBytes, 0);
    reqBuf.set(body, headBytes.length);

    return await new Promise<HttpRawResponse>((resolve, reject) => {
      const chunks: Uint8Array[] = [];
      tls.on('message', (msg: socket.SocketMessageInfo) => {
        chunks.push(new Uint8Array(msg.message));
      });
      tls.on('error', (err) => {
        reject(new Error(`mTLS 传输错误: ${JSON.stringify(err)}`));
      });
      tls.on('close', () => {
        let total = 0;
        for (const c of chunks) {
          total += c.length;
        }
        const merged = new Uint8Array(total);
        let pos = 0;
        for (const c of chunks) {
          merged.set(c, pos);
          pos += c.length;
        }
        resolve(parseHttp1Response(merged));
      });
      tls.send(reqBuf.buffer).catch((err: Error) => reject(err));
    });
  }

  private parseJson<T>(resp: HttpRawResponse): T {
    let text = '';
    for (let i = 0; i < resp.body.length; i++) {
      text += String.fromCharCode(resp.body[i]);
    }
    if (resp.statusCode < 200 || resp.statusCode >= 300) {
      throw new Error(`HTTP ${resp.statusCode}: ${text}`);
    }
    return JSON.parse(text) as T;
  }
}

function parseHttp1Response(raw: Uint8Array): HttpRawResponse {
  // Locate \r\n\r\n header delimiter
  let splitIdx = -1;
  for (let i = 0; i + 3 < raw.length; i++) {
    if (raw[i] === 13 && raw[i + 1] === 10 && raw[i + 2] === 13 && raw[i + 3] === 10) {
      splitIdx = i;
      break;
    }
  }
  if (splitIdx < 0) {
    throw new Error('无效的 HTTP/1.1 响应格式');
  }
  let headStr = '';
  for (let i = 0; i < splitIdx; i++) {
    headStr += String.fromCharCode(raw[i]);
  }
  const firstLine = headStr.split('\r\n')[0] ?? '';
  const statusCode = Number(firstLine.split(' ')[1] ?? 500);
  return {
    statusCode,
    body: raw.subarray(splitIdx + 4)
  };
}
