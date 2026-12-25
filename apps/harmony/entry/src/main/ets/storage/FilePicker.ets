// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

/**
 * HarmonyOS NEXT system document picker helper (`@kit.CoreFileKit`).
 * Replaces the legacy v1 `FileChunker.ets` (chunking and hashing now live in Rust `libztransfer_napi.so`).
 */

import { picker } from '@kit.CoreFileKit';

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
