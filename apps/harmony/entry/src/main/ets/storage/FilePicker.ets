// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { fileUri, picker } from '@kit.CoreFileKit';
import { BusinessError } from '@kit.BasicServicesKit';
import { photoAccessHelper } from '@kit.MediaLibraryKit';
import { acceptedShare } from './ShareGuard';

export interface PickedFile {
  uri: string;
  fileName: string;
  folder: boolean;
  // Populated only by the in-app browser. Never derive this from an external Want.
  localPath?: string;
}

export function describeUris(uris: string[], folder: boolean = false): PickedFile[] {
  const entries: PickedFile[] = [];
  const seen = new Set<string>();
  for (const uri of uris) {
    if (seen.has(uri) || !acceptedShare(uri)) {
      continue;
    }
    const name = new fileUri.FileUri(uri).name;
    if (!name || name === '.' || name === '..' || /[\/\\\u0000-\u001f\u007f]/.test(name)) {
      continue;
    }
    const picked: PickedFile = { uri: uri, fileName: name, folder: folder };
    entries.push(picked);
    seen.add(uri);
  }
  return entries;
}

export function folderPickerSupported(): boolean {
  return canIUse('SystemCapability.FileManagement.UserFileService.FolderSelection');
}

export async function pickFilesToSend(folder: boolean = false): Promise<PickedFile[]> {
  const docPicker = new picker.DocumentViewPicker();
  const options = new picker.DocumentSelectOptions();
  options.maxSelectNumber = folder ? 1 : 500;
  if (folder) {
    if (!folderPickerSupported()) {
      throw new Error('本设备无法选择整个文件夹，请多选文件');
    }
    options.selectMode = picker.DocumentSelectMode.FOLDER;
  }
  const uris = await docPicker.select(options);
  const entries = describeUris(uris, folder);
  if (entries.length !== new Set<string>(uris).size) {
    throw new Error('部分文件的来源或名称不可用，请在文件管理中重新选择');
  }
  return entries;
}

// Use the system's selection grant, without enumerating the user's photo
// library. A picker result never sends anything by itself.
export async function pickMediaToSend(): Promise<PickedFile[]> {
  const options = new photoAccessHelper.PhotoSelectOptions();
  options.MIMEType = photoAccessHelper.PhotoViewMIMETypes.IMAGE_VIDEO_TYPE;
  options.maxSelectNumber = 500;
  options.isPhotoTakingSupported = false;
  options.isEditSupported = false;
  let uris: string[] = [];
  try {
    const result = await new photoAccessHelper.PhotoViewPicker().select(options);
    uris = result.photoUris;
  } catch (error) {
    if ((error as BusinessError).code === 20101002) {
      return [];
    }
    throw new Error('图库暂时不可用，可从系统相册选择后分享到 ZTransfer');
  }
  const entries = describeUris(uris);
  if (entries.length !== new Set<string>(uris).size) {
    throw new Error('部分照片或视频无法读取，请重新选择');
  }
  return entries;
}
