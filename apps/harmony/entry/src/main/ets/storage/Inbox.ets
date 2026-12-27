// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { fileIo as fs, fileUri } from '@kit.CoreFileKit';
import { BusinessError } from '@kit.BasicServicesKit';
import { ioIssue } from './IoIssue';
import { managedRoot, safeName } from './ManagedPaths';
import { PickedFile } from './FilePicker';

export interface InboxItem {
  name: string;
  path: string;
  folder: boolean;
  size: number;
}

export async function checkedPath(path: string, directory: boolean, allowed: string[]): Promise<string> {
  try {
    const root = managedRoot(path, allowed);
    if (!root || !(await fs.lstat(root)).isDirectory()) {
      throw new Error('接收目录已变化，请重新选择');
    }
    const names = path.substring(root.length + 1).split('/');
    let current = root;
    for (let i = 0; i < names.length; i++) {
      current += '/' + names[i];
      const stat = await fs.lstat(current);
      if ((i + 1 < names.length || directory) ? !stat.isDirectory() : !stat.isFile()) {
        throw new Error('文件已移动或类型已改变，请重新选择');
      }
    }
    return current;
  } catch (err) {
    throw ioIssue(err as BusinessError, '无法打开所选内容');
  }
}

export async function pickInboxItem(item: InboxItem, roots: string[]): Promise<PickedFile> {
  const path = await checkedPath(item.path, item.folder, roots);
  return { uri: fileUri.getUriFromPath(path), fileName: item.name, folder: item.folder, localPath: path };
}

// Use the delivered name (including any collision suffix), never the name
// from the sender. Transferring the item still requires choosing a device.
export async function pickReceipt(path: string, size: number, roots: string[]): Promise<PickedFile> {
  try {
    const checked = await checkedPath(path, false, roots);
    if ((await fs.lstat(checked)).size !== size) {
      throw new Error('收到的文件已修改，请手动重新选择');
    }
    const name = checked.substring(checked.lastIndexOf('/') + 1);
    return { uri: fileUri.getUriFromPath(checked), fileName: name, folder: false, localPath: checked };
  } catch (err) {
    throw ioIssue(err as BusinessError, '文件已移动或无法访问，请重新选择');
  }
}

async function inspect(dir: string, name: string): Promise<InboxItem | undefined> {
  const path = dir + '/' + name;
  try {
    const stat = await fs.lstat(path);
    if (stat.isDirectory() || stat.isFile()) {
      return { name: name, path: path, folder: stat.isDirectory(), size: stat.size };
    }
  } catch {
    // The file may have been moved after enumeration. Continue this page.
  }
  return undefined;
}

export class InboxCursor {
  private names: string[] = [];
  private position: number = 0;
  private dir: string = '';

  async open(root: string, trail: string[]): Promise<void> {
    this.names = [];
    this.position = 0;
    try {
      this.dir = trail.length ? await checkedPath(root + '/' + trail.join('/'), true, [root]) : root;
      if (!this.dir || !(await fs.lstat(this.dir)).isDirectory()) {
        throw new Error('目录不可用');
      }
      this.names = (await fs.listFile(this.dir)).filter((name: string) => safeName(name)).sort();
    } catch (err) {
      throw ioIssue(err as BusinessError, '暂时无法读取这个位置');
    }
  }

  async next(folders: boolean): Promise<InboxItem[]> {
    const items: InboxItem[] = [];
    // Limit both the number of simultaneous syscalls and work per tap.
    const limit = Math.min(this.names.length, this.position + (folders ? 320 : 40));
    while (items.length < 40 && this.position < limit) {
      const count = Math.min(8, limit - this.position, 40 - items.length);
      const reads: Promise<InboxItem | undefined>[] = [];
      for (let j = 0; j < count; j++) {
        reads.push(inspect(this.dir, this.names[this.position++]));
      }
      for (const item of await Promise.all(reads)) {
        if (item && (!folders || item.folder)) {
          items.push(item);
        }
      }
    }
    return items;
  }

  hasMore(): boolean {
    return this.position < this.names.length;
  }
}
