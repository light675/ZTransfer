// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { AbilityConstant, UIAbility, Want } from '@kit.AbilityKit';
import { window } from '@kit.ArkUI';
import { hilog } from '@kit.PerformanceAnalysisKit';

const LOG_DOMAIN = 0x5A54;
const LOG_TAG = 'ZTransferEntry';

export default class EntryAbility extends UIAbility {
  private collectSharedUris(want: Want): void {
    const uris: string[] = [];
    if (want.uri && want.uri.length > 0) {
      uris.push(want.uri);
    }
    if (want.parameters) {
      const streamParam = want.parameters['ability.params.stream'];
      if (Array.isArray(streamParam)) {
        const list = streamParam as string[];
        for (let i = 0; i < list.length; i++) {
          const item: string = list[i];
          if (typeof item === 'string' && item.length > 0 && uris.indexOf(item) < 0) {
            uris.push(item);
          }
        }
      }
    }
    if (uris.length > 0) {
      AppStorage.setOrCreate<string[]>('sharedFileUris', uris);
      hilog.info(LOG_DOMAIN, LOG_TAG, 'Received %{public}d shared URIs from system Share', uris.length);
    }
  }

  onCreate(want: Want, _launchParam: AbilityConstant.LaunchParam): void {
    hilog.info(LOG_DOMAIN, LOG_TAG, 'ZTransfer EntryAbility onCreate');
    this.collectSharedUris(want);
  }

  onNewWant(want: Want, _launchParam: AbilityConstant.LaunchParam): void {
    hilog.info(LOG_DOMAIN, LOG_TAG, 'ZTransfer EntryAbility onNewWant');
    this.collectSharedUris(want);
  }

  onWindowStageCreate(windowStage: window.WindowStage): void {
    windowStage.loadContent('pages/Index', (err) => {
      if (err.code) {
        hilog.error(LOG_DOMAIN, LOG_TAG, 'Failed to load Index page: %{public}d', err.code);
      }
    });
  }
}
