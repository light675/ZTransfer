// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * HarmonyOS NEXT smart storage router (Option A):
 * - Non-media files AND folder transfers (including images inside folders) are preserved
 *   verbatim in the system File Manager public Download folder (`Download/<bundleName>/`)
 *   via `DocumentViewPicker(DocumentPickerMode.DOWNLOAD)` (zero restricted permissions).
 * - Standalone received images & videos (top-level files without folder prefix) are saved
 *   to the system Gallery under the automatic `ZTransfer` source album via
 *   `photoAccessHelper.showAssetsCreationDialog` (batch prompt) or `SaveButton` (zero-dialog),
 *   streaming in bounded 1 MiB chunks so large 4K videos never spike memory.
 */

import { common } from '@kit.AbilityKit';
import { fileIo as fs, fileUri, picker } from '@kit.CoreFileKit';
import { photoAccessHelper } from '@kit.MediaLibraryKit';

const IMAGE_EXTS: Set<string> = new Set<string>([
  'jpg', 'jpeg', 'png', 'webp', 'gif', 'heic', 'heif', 'bmp', 'avif'
]);

const VIDEO_EXTS: Set<string> = new Set<string>([
  'mp4', 'mov', 'mkv', 'webm', '3gp', 'm4v', 'avi'
]);

export interface MediaClassification {
  photoType: photoAccessHelper.PhotoType;
  extension: string;
  title: string;
}

export interface PendingMediaItem {
  transferId: string;
  relativePath: string;
  localPath: string;
  media: MediaClassification;
}

function sanitizeMediaTitle(rawTitle: string): string {
  const cleaned = rawTitle.replace(/[\\/:*?"'`<>|{}\[\]]/g, '_').trim();
  if (cleaned.length === 0) {
    return `ZTransfer_${Date.now()}`;
  }
  return cleaned.length > 180 ? cleaned.slice(0, 180) : cleaned;
}

/**
 * Option A classifier:
 * - Folder items (`relativePath` contains `/` or `\`) return `undefined` so the entire folder
 *   structure stays intact inside File Manager's Download directory.
 * - Standalone top-level images & videos return their `MediaClassification` for Gallery routing.
 */
export function classifyStandaloneMedia(relativePath: string): MediaClassification | undefined {
  if (!relativePath || relativePath.includes('/') || relativePath.includes('\\')) {
    return undefined;
  }
  const dot = relativePath.lastIndexOf('.');
  if (dot <= 0 || dot >= relativePath.length - 1) {
    return undefined;
  }
  const ext = relativePath.slice(dot + 1).toLowerCase();
  const rawTitle = relativePath.slice(0, dot);
  if (IMAGE_EXTS.has(ext)) {
    return {
      photoType: photoAccessHelper.PhotoType.IMAGE,
      extension: ext,
      title: sanitizeMediaTitle(rawTitle)
    };
  }
  if (VIDEO_EXTS.has(ext)) {
    return {
      photoType: photoAccessHelper.PhotoType.VIDEO,
      extension: ext,
      title: sanitizeMediaTitle(rawTitle)
    };
  }
  return undefined;
}

/**
 * Acquire the system File Manager public Download app directory (`Download/<bundleName>/`)
 * via HarmonyOS official `DocumentPickerMode.DOWNLOAD` without restricted permissions.
 */
export async function acquirePublicDownloadDir(
  context: common.UIAbilityContext
): Promise<string | undefined> {
  const opts = new picker.DocumentSaveOptions();
  opts.pickerMode = picker.DocumentPickerMode.DOWNLOAD;
  const viewPicker = new picker.DocumentViewPicker(context);
  const uris = await viewPicker.save(opts);
  if (!uris || uris.length === 0) {
    return undefined;
  }
  const rootPath = new fileUri.FileUri(uris[0]).path;
  if (!rootPath || rootPath.length === 0) {
    return undefined;
  }
  return rootPath;
}

async function writeAllToFd(fd: number, buf: ArrayBuffer, offset: number, length: number): Promise<void> {
  let written = 0;
  while (written < length) {
    const slice = written === 0 ? buf : buf.slice(written, length);
    const n = await fs.write(fd, slice, { offset: offset + written, length: length - written });
    if (n <= 0) {
      throw new Error(`写入相册文件失败：短写中断 (${written}/${length})`);
    }
    written += n;
  }
}

async function streamCopyPathToUri(srcPath: string, destUri: string): Promise<void> {
  const srcStat = await fs.stat(srcPath);
  const expectedSize = srcStat.size;
  const src = await fs.open(srcPath, fs.OpenMode.READ_ONLY);
  const dst = await fs.open(destUri, fs.OpenMode.READ_WRITE | fs.OpenMode.CREATE | fs.OpenMode.TRUNC);
  let totalWritten = 0;
  try {
    const buf = new ArrayBuffer(1024 * 1024);
    while (true) {
      const n = await fs.read(src.fd, buf, { offset: totalWritten, length: buf.byteLength });
      if (n <= 0) {
        break;
      }
      await writeAllToFd(dst.fd, buf, totalWritten, n);
      totalWritten += n;
    }
    await fs.fsync(dst.fd);
    if (totalWritten !== expectedSize) {
      throw new Error(`相册文件写入不完整 (${totalWritten}/${expectedSize} 字节)，已保留原文件`);
    }
  } finally {
    await fs.close(src);
    await fs.close(dst);
  }
}

/**
 * Batch-save newly received standalone images/videos into HarmonyOS system Gallery
 * (automatically grouped into Gallery -> 来源相册 -> ZTransfer) using `showAssetsCreationDialog`.
 * Removes the staging/download duplicate ONLY after verified full write.
 */
export async function saveStandaloneMediaBatchViaDialog(
  context: common.UIAbilityContext,
  items: PendingMediaItem[]
): Promise<string[]> {
  if (items.length === 0) {
    return [];
  }
  const srcUris: string[] = [];
  const configs: photoAccessHelper.PhotoCreationConfig[] = [];
  const validItems: PendingMediaItem[] = [];

  for (let i = 0; i < items.length; i++) {
    const item = items[i];
    try {
      if (!fs.accessSync(item.localPath)) {
        continue;
      }
    } catch {
      continue;
    }
    validItems.push(item);
    srcUris.push(fileUri.getUriFromPath(item.localPath));
    const cfg: photoAccessHelper.PhotoCreationConfig = {
      title: item.media.title,
      fileNameExtension: item.media.extension,
      photoType: item.media.photoType,
      subtype: photoAccessHelper.PhotoSubtype.DEFAULT
    };
    configs.push(cfg);
  }

  if (validItems.length === 0) {
    return [];
  }

  const helper = photoAccessHelper.getPhotoAccessHelper(context);
  const destUris = await helper.showAssetsCreationDialog(srcUris, configs);
  const savedIds: string[] = [];

  for (let i = 0; i < validItems.length && i < destUris.length; i++) {
    const destUri = destUris[i];
    if (!destUri || destUri.length === 0) {
      continue;
    }
    const item = validItems[i];
    await streamCopyPathToUri(item.localPath, destUri);
    savedIds.push(item.transferId);
    // Clean up redundant non-gallery copy so standalone media lives cleanly in Gallery -> ZTransfer.
    try {
      await fs.unlink(item.localPath);
    } catch {
      // Non-fatal if already moved or locked.
    }
  }
  return savedIds;
}

/**
 * Save a single standalone image/video inside a HarmonyOS `SaveButton` click callback
 * (zero-dialog 10-second temporary Gallery grant).
 */
export async function saveSingleMediaViaSaveButton(
  context: common.UIAbilityContext,
  item: PendingMediaItem
): Promise<boolean> {
  const helper = photoAccessHelper.getPhotoAccessHelper(context);
  const options: photoAccessHelper.CreateOptions = {
    title: item.media.title
  };
  const destUri = await helper.createAsset(item.media.photoType, item.media.extension, options);
  if (!destUri || destUri.length === 0) {
    return false;
  }
  await streamCopyPathToUri(item.localPath, destUri);
  try {
    await fs.unlink(item.localPath);
  } catch {
    // Non-fatal
  }
  return true;
}
