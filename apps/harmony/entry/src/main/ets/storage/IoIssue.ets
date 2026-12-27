// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { BusinessError } from '@kit.BasicServicesKit';

export function ioIssue(error: BusinessError, context: string): Error {
  if (error.code === 13900025) {
    return new Error('可用空间不足，请先清理空间');
  }
  if (error.code === 13900041) {
    return new Error('已达到存储配额，请清理文件或更换保存位置');
  }
  if (error.code === 13900024) {
    return new Error('当前文件系统无法保存这么大的文件，请更换保存位置');
  }
  if (error.code === 13900028 || error.code === 13900033) {
    return new Error('文件链接过多，请选择原文件或更换位置');
  }
  if (error.code === 13900027) {
    return new Error('当前位置只读，请更换保存位置');
  }
  if (error.code === 13900002 || error.code === 13900012) {
    return new Error('文件已移动或授权已过期，请重新选择');
  }
  return new Error(error.code ? context + '（' + error.code.toString() + '）' : error.message || context);
}
