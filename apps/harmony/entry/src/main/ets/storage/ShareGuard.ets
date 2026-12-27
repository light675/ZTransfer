// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// External Wants and picker results are references with a platform grant.
// Never accept a raw path, network URL or a reference into our own sandbox.
export function acceptedShare(uri: string): boolean {
  if (!uri || uri.length > 8192 || !uri.startsWith('file://') || /[\u0000-\u001f\u007f]/.test(uri)) {
    return false;
  }
  const split = uri.indexOf('/', 7);
  if (split <= 7) {
    return false;
  }
  const source = uri.substring(7, split).toLowerCase();
  if (!/^[a-z0-9._-]+$/.test(source) || source === '.' || source === '..' ||
    source === 'com.light675.ztransfer' || source === 'org.ztransfer.harmony' ||
    source === 'org.ztransfer.harmony.lab') {
    return false;
  }
  try {
    const path = decodeURIComponent(uri.substring(split).split('?')[0]);
    return path.length > 1 && !path.startsWith('//') && !path.includes('\\') && !/[\u0000-\u001f\u007f]/.test(path) &&
      !path.split('/').some((part: string) => part === '.' || part === '..') &&
      !path.startsWith('/proc/') && !path.startsWith('/sys/') && !path.startsWith('/dev/');
  } catch {
    return false;
  }
}
