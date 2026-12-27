// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// One explicit invitation owns each search. WLAN results may outlive
// the dialog. Never let a late callback submit an association request.
(function(root) {
  'use strict';
  function createSearch({eligible, probe, notify, join, schedule=setTimeout, clear=clearTimeout}) {
    let current, waiting;
    function stop() {
      if (current?.timer !== undefined) clear(current.timer);
      current = undefined;
    }
    function live(run) {
      if (run !== current) return false;
      if (eligible(run.id)) return true;
      stop();
      notify('paused');
      return false;
    }
    async function scan(run) {
      if (!live(run)) return;
      run.timer = undefined;
      let result;
      // Reopening the same code while a system scan is completing must
      // neither overlap that call nor consume the obsolete result.
      if (waiting) {
        await waiting.catch(()=>{});
        if (!live(run)) return;
      }
      const request=Promise.resolve().then(()=>live(run) ? probe(run.id) : 'paused');
      waiting=request;
      try {result=await request;}
      catch {result='unavailable';}
      finally { if (request===waiting) waiting=undefined; }
      if (!live(run)) return;
      if (result === 'searching' || result === 'busy') {
        notify(result);
        // Each native scan may take up to four seconds. No overlapping
        // calls, and progressively less radio time for unattended codes.
        run.timer=schedule(()=>scan(run),++run.rounds<6 ? 1800 : 5200);
        return;
      }
      stop();
      if (result === 'found' || result === 'already_joined') {
        notify('found');
        await join(run.id);
        return;
      }
      notify(['denied','multiple','incompatible'].includes(result)?result:'unavailable');
    }
    function start(id) {
      if (!id || current?.id===id) return;
      stop();
      if (!eligible(id)) return;
      current={id,rounds:0};
      notify('searching');
      scan(current);
    }
    return {start, stop, running:()=>!!current};
  }
  if (typeof module !== 'undefined' && module.exports) module.exports=createSearch;
  else root.ZtPhoneSearch=createSearch;
})(globalThis);
