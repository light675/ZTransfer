// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// Receive exactly once. Exporting a copy to Files or Gallery is always
// explicit, and never deletes the verified inbox item.
import { BusinessError } from '@kit.BasicServicesKit';
import { ioIssue } from './IoIssue';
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

async function streamCopyPathToUri(srcPath: string, destUri: string): Promise<void> {
  try {
    const src = await fs.open(srcPath, fs.OpenMode.READ_ONLY);
    try {
      const expected = await fs.stat(src.fd);
      const dst = await fs.open(destUri, fs.OpenMode.READ_WRITE | fs.OpenMode.CREATE);
      try {
        const current = await fs.stat(dst.fd);
        if (expected.ino === current.ino || new fileUri.FileUri(destUri).path === srcPath) {
          throw new Error('请选用不同的保存位置');
        }
        await fs.copyFile(src.fd, dst.fd);
        await fs.fsync(dst.fd);
        const saved = await fs.stat(dst.fd);
        if (saved.size !== expected.size) {
          throw new Error('副本大小不一致，原文件已保留');
        }
      } finally {
        await fs.close(dst);
      }
    } finally {
      await fs.close(src);
    }
  } catch (error) {
    throw ioIssue(error as BusinessError, "保存副本失败，原文件已保留");
  }
}

export async function exportToFiles(context: common.UIAbilityContext, path: string): Promise<boolean> {
  const options = new picker.DocumentSaveOptions();
  options.newFileNames = [path.substring(path.lastIndexOf('/') + 1)];
  const destinations = await new picker.DocumentViewPicker(context).save(options);
  if (!destinations || destinations.length !== 1) {
    return false;
  }
  await streamCopyPathToUri(path, destinations[0]);
  return true;
}

export async function saveSingleMediaViaSaveButton(
  context: common.UIAbilityContext,
  item: PendingMediaItem
): Promise<boolean> {
  try {
    const helper = photoAccessHelper.getPhotoAccessHelper(context);
    const options: photoAccessHelper.CreateOptions = {
      title: item.media.title
    };
    const destUri = await helper.createAsset(item.media.photoType, item.media.extension, options);
    if (!destUri || destUri.length === 0) {
      return false;
    }
    await streamCopyPathToUri(item.localPath, destUri);
    return true;
  } catch (error) {
    throw ioIssue(error as BusinessError, "保存到相册失败，原文件已保留");
  }
}
