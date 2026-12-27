// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { BusinessError } from '@kit.BasicServicesKit';
import { ioIssue } from './IoIssue';
import { fileIo as fs, fileUri, statfs } from '@kit.CoreFileKit';
import { util } from '@kit.ArkTS';
import { PickedFile } from './FilePicker';
import { checkedPath } from './Inbox';
import { copyBlocks, COPY_WINDOW, Preparation } from './Preparation';
import { acceptedShare } from './ShareGuard';

const CACHE_NAME = '/ztransfer_outbox_v1';
const CACHE_ID = /^[a-fA-F0-9]{8}-[a-fA-F0-9]{4}-[a-fA-F0-9]{4}-[a-fA-F0-9]{4}-[a-fA-F0-9]{12}$/;

async function exists(path: string): Promise<boolean> {
  try {
    return await fs.access(path);
  } catch {
    return false;
  }
}

// A normal picker grant under Documents can be passed to Rust without
// copying the payload. Never convert arbitrary Share authorities to paths.
async function publicPath(uri: string): Promise<string> {
  if (!uri.startsWith('file://docs/')) {
    return '';
  }
  const path = new fileUri.FileUri(uri).path;
  if (!path.startsWith('/storage/Users/currentUser/') || path.includes('/../') ||
    path.endsWith('/..') || path.includes('\\')) {
    return '';
  }
  try {
    const stat = await fs.stat(path);
    if (stat.isFile() || stat.isDirectory()) {
      return path;
    }
  } catch {
    // URI-only grants are copied into the application cache below.
  }
  return '';
}

async function stageFile(fd: number, path: string, size: number, job: Preparation): Promise<void> {
  try {
    job.check();
    if (size < 4 * COPY_WINDOW) {
      await fs.copyFile(fd, path);
      job.check();
      return;
    }
    const output = await fs.open(path, fs.OpenMode.CREATE | fs.OpenMode.WRITE_ONLY);
    try {
      await copyBlocks(size, job,
        (buffer: ArrayBuffer, n: number) => fs.read(fd, buffer, { length: n }),
        (buffer: ArrayBuffer, n: number) => fs.write(output.fd, buffer, { length: n }));
      await fs.fsync(output.fd);
    } finally {
      await fs.close(output);
    }
  } catch (error) {
    throw ioIssue(error as BusinessError, '准备副本失败，原文件仍保留');
  }
}

async function materialize(base: string, item: PickedFile, job: Preparation): Promise<string> {
  try {
    const folder = base + '/' + util.generateRandomUUID(true);
    // Require creation of a fresh directory. Never truncate an earlier job.
    await fs.mkdir(folder);
    const name = item.fileName.replace(/[\\/:*?"<>|\u0000-\u001f\u007f]/g, '_').trim();
    if (!name || name === '.' || name === '..') {
      throw new Error('文件名无效，请在文件管理中重命名后再试');
    }
    const target = folder + '/' + name;
    const source = await fs.open(item.uri, fs.OpenMode.READ_ONLY);
    try {
      const initial = await fs.stat(source.fd);
      if (!initial.isFile()) {
        throw new Error('所选项目无法作为文件读取');
      }
      let free = -1;
      try {
        free = await statfs.getFreeSize(folder);
      } catch {
        // Unknown space is not evidence that there is no space. The file
        // system will still report a write failure if the volume fills.
      }
      if (free >= 0 && initial.size > free) {
        throw new Error('发送缓存不足。需要 ' + Math.ceil(initial.size / 1048576).toString() +
          ' MiB，可用 ' + Math.floor(free / 1048576).toString() + ' MiB。请分批发送或清理手机空间');
      }
      await stageFile(source.fd, target, initial.size, job);
      const copied = await fs.stat(target);
      const after = await fs.stat(source.fd);
      if (initial.size !== copied.size || initial.size !== after.size || initial.mtime !== after.mtime) {
        throw new Error('复制期间原文件有变化，请重新选择');
      }
      return target;
    } finally {
      await fs.close(source);
    }
  } catch (error) {
    throw ioIssue(error as BusinessError, "读取共享文件失败，请重新选择");
  }
}

export async function preparePaths(cacheDir: string, entries: PickedFile[], roots: string[],
  job: Preparation): Promise<string[]> {
  try {
    if (!cacheDir || !cacheDir.startsWith('/')) {
      throw new Error('应用缓存暂不可用');
    }
    const out: string[] = [];
    const base = cacheDir + CACHE_NAME;
    for (let index = 0; index < entries.length; index++) {
      job.begin(index + 1, entries.length);
      const entry = entries[index];
      if (entry.localPath) {
        out.push(await checkedPath(entry.localPath, entry.folder, roots));
        continue;
      }
      if (!acceptedShare(entry.uri)) {
        throw new Error('仅支持系统文件选择器和分享面板提供的文件');
      }
      const direct = await publicPath(entry.uri);
      if (direct) {
        out.push(direct);
      } else if (entry.folder) {
        throw new Error('无法读取此文件夹，请在本机文件管理中选择或多选文件');
      } else {
        if (!await exists(base)) {
          await fs.mkdir(base);
        }
        out.push(await materialize(base, entry, job));
      }
    }
    job.check();
    return Array.from(new Set<string>(out));
  } catch (error) {
    throw ioIssue(error as BusinessError, "无法准备发送目录");
  }
}

// Sweep only our private cache, and only after reading all live/resumable
// descriptors. A missing snapshot, interrupted startup or a failed query
// must leave every source intact.
export async function releaseUnusedCopies(cacheDir: string, retained: string[]): Promise<void> {
  if (!cacheDir || !cacheDir.startsWith('/')) {
    return;
  }
  const base = cacheDir + CACHE_NAME;
  if (!await exists(base)) {
    return;
  }
  const keep = new Set<string>(retained);
  let dirs: string[] = [];
  try {
    dirs = await fs.listFile(base);
  } catch {
    return;
  }
  for (const id of dirs) {
    if (!CACHE_ID.test(id)) {
      continue;
    }
    const dir = base + '/' + id;
    try {
      if (!(await fs.lstat(dir)).isDirectory()) {
        continue;
      }
      const files = await fs.listFile(dir);
      if (files.length === 1 && files[0] !== '.' && files[0] !== '..' && !files[0].includes('/')) {
        const path = dir + '/' + files[0];
        if (!keep.has(path) && (await fs.lstat(path)).isFile()) {
          await fs.unlink(path);
        }
      }
      if ((await fs.listFile(dir)).length === 0) {
        await fs.rmdir(dir);
      }
    } catch {
      // A file in use can safely wait until the next sweep.
    }
  }
}
