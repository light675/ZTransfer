// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// The release verifier checks this exact string in compiled ArkTS and
// the Rust crate's own marker in both native ABIs.
export const BUILD_LABEL: string = 'ZTransfer 0.8.8';

export function componentIssue(nativeBuild: string | undefined): string {
  const version = BUILD_LABEL.substring('ZTransfer '.length);
  if (nativeBuild === 'ZTBridge/' + version + '/v1') {
    return '';
  }
  const issue = nativeBuild ? '界面和传输组件版本不一致' : '无法确认传输组件版本';
  return issue + '，部分功能可能不可用。请用完整的 ' + version + ' 安装包更新。';
}
