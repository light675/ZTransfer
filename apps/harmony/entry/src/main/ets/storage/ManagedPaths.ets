// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// An entry from the local browser is distinct from an external share URI.
// Only a child of a root provided by the application can be selected.
export function safeName(name: string): boolean {
  const lower = name.toLowerCase();
  return !!name && name !== '.' && name !== '..' && !/[\/\\\u0000-\u001f\u007f]/.test(name) &&
    lower !== '.ztransfer-staging' && !lower.startsWith('.ztransfer.part.');
}

export function managedRoot(path: string, allowed: string[]): string {
  for (const root of allowed) {
    if (!root.startsWith('/') || root.endsWith('/') || !path.startsWith(root + '/')) {
      continue;
    }
    const parts = path.substring(root.length + 1).split('/');
    if (parts.length > 0 && parts.every((name: string) => safeName(name))) {
      return root;
    }
  }
  return '';
}
