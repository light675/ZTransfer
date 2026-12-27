// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// One cancellation boundary for the entire pending selection, before any
// native send job is created. Disk preparation is separate from wire bytes.
export class Preparation {
  private cancelled: boolean = false;
  private current: number = 0;
  private count: number = 0;
  private next: number = 0;
  private display: (index: number, count: number, written: number, size: number) => void;

  constructor(display: (index: number, count: number, written: number, size: number) => void) {
    this.display = display;
  }

  stop(): void {
    this.cancelled = true;
  }

  stopped(): boolean {
    return this.cancelled;
  }

  check(): void {
    if (this.cancelled) {
      throw new Error('已停止准备，待发送列表已保留');
    }
  }

  begin(index: number, count: number): void {
    this.current = index;
    this.count = count;
    this.report(0, 0);
  }

  report(written: number, size: number): void {
    this.check();
    const now = Date.now();
    if (now >= this.next || (size > 0 && written === 0)) {
      this.next = now + 160;
      this.display(this.current, this.count, written, size);
    }
  }
}

export const COPY_WINDOW: number = 4 * 1024 * 1024;

// Keep the granted source descriptor open. Reads/writes can complete
// short and do not imply EOF or whole-buffer delivery.
export async function copyBlocks(size: number, job: Preparation,
  read: (buffer: ArrayBuffer, length: number) => Promise<number>,
  write: (buffer: ArrayBuffer, length: number) => Promise<number>): Promise<void> {
  job.check();
  if (!Number.isSafeInteger(size) || size < 0) {
    throw new Error('无法确认文件大小，请重新选择');
  }
  const buffer = new ArrayBuffer(Math.min(COPY_WINDOW, size));
  let done = 0;
  job.report(0, size);
  while (done < size) {
    job.check();
    const ask = Math.min(buffer.byteLength, size - done);
    const length = await read(buffer, ask);
    if (!Number.isSafeInteger(length) || length < 1 || length > ask) {
      throw new Error('源文件读取不完整，请重新选择');
    }
    let offset = 0;
    while (offset < length) {
      job.check();
      const view = offset === 0 ? buffer : buffer.slice(offset, length);
      const written = await write(view, length - offset);
      if (!Number.isSafeInteger(written) || written < 1 || written > length - offset) {
        throw new Error('未能写入发送缓存，请检查可用空间');
      }
      offset += written;
      job.report(done + offset, size);
    }
    done += length;
  }
  job.check();
}
