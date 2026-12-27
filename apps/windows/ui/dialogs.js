// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// Pairing and per-transfer approval are separate decisions. Only a deliberate
// click or submission can grant either permission.
(function(root) {
  'use strict';
  const U = root.ZtUI;
  const { $, el, group, checked, invoke, button, note, panel, confirm } = U;
  const F = root.ZtFormat;

  function mount({ read, refresh, remember, setRemember }) {
    const dialog = $('decision');
    let key = '', decline, current, submitting = false;
    let deadline = 0, clockNode;
    function tick() {
      if (!clockNode || !deadline) return;
      const seconds = F.timeLeft(deadline);
      clockNode.textContent = seconds ? F.clock(seconds) + ' 后过期' : '配对已过期';
    }
    function timeText(expires) {
      deadline = expires;
      clockNode = el('p','caption');
      tick();
      return clockNode;
    }
    function cancel(event) {
      event.preventDefault();
      if (!submitting && decline) decline.click();
    }
    dialog.addEventListener('cancel',cancel);
    function decision(snapshot) {
      const requests = [];
      for (const request of snapshot.pending_incoming_transfers) {
        requests.push({ tag:'receive',key:'r-' + request.request_id,item:request });
      }
      for (const pin of snapshot.pending_pairings) {
        requests.push({tag:'pin',key:'pin-' + pin.session_id + '-' + pin.attempts_remaining + '-' + pin.state,item:pin});
      }
      const out = snapshot.active_outbound_pin;
      if (out) requests.push({tag:'out',key:'out-' + out.session_id,item:out});
      return requests.find(request => request.key === key) || requests[0];
    }
    function render(snapshot) {
      const next = decision(snapshot);
      if (submitting || next?.key === key) return;
      if (!next) {
        if (dialog.open) dialog.close();
        key = ''; current = null; deadline = 0; clockNode = null;
        return;
      }
      const previous = current;
      current = next;
      key = next.key;
      deadline = 0; clockNode = null;
      $('decision-errors').textContent = '';
      const body = $('decision-body');
      const item = next.item;
      let title, focus, approve;
      const submit = async fn => {
        if (submitting || key !== next.key) return;
        submitting = true;
        $('decision-errors').textContent = '';
        for (const button of body.querySelectorAll('button')) button.disabled = true;
        try {
          if ((await fn()) !== false) refresh();
        } finally {
          submitting = false;
          for (const button of body.querySelectorAll('button')) button.disabled = false;
        }
      };
      const rejectPair = () => invoke('reject_pairing',{sessionId:item.session_id});
      if (next.tag === 'receive') {
        title = '接收文件？';
        const answer = (accept, saveAs = false) => submit(() =>
          invoke('decide_incoming_transfer',{requestId:item.request_id,accept,saveAs}));
        decline = button('拒绝','',()=>answer(false));
        approve = button('接收','primary',()=>answer(true));
        body.replaceChildren(
          el('p','','来自 ' + item.peer_nickname + ' · ' + item.peer_fingerprint.slice(0,10)),
          el('div','notice',item.relative_path + '\n' + F.formatBytes(item.size_bytes)),
          el('p','','保存到 ' + snapshot.receive_dir),
          group('dialog-actions',decline,button('另存到…','',()=>answer(true,true)),approve));
        focus = decline;
      } else if (next.tag === 'pin') {
        title = '核对配对码';
        decline = button('拒绝','',()=>submit(rejectPair));
        const details = el('div','notice',item.preview.summary + ' · ' + F.formatBytes(item.preview.total_bytes));
        const prompt = el('p','','来自 ' + item.initiator_nickname + ' · ' + item.initiator_fingerprint_short);
        if (item.state === 'pin_submitted') {
          body.replaceChildren(prompt,details,el('p','','正在核对，请保持两端应用打开。'),timeText(item.expires_at_unix),
            group('dialog-actions',decline));
          focus = decline;
        } else {
          const trust = checked('记住这台设备，今后免输配对码',remember());
          const input = el('input','pin');
          input.type = 'text';
          input.inputMode = 'numeric';
          input.placeholder = '6 位数字';
          input.setAttribute('aria-label','对方屏幕上的配对码');
          input.autocomplete = 'off';
          input.maxLength = 6;
          input.addEventListener('input',()=>{
            input.value = input.value.replace(/\D/g,'');
            approve.disabled = input.value.length !== 6;
          });
          input.addEventListener('keydown',e=>{
            if (e.key === 'Enter' && !e.isComposing && !approve.disabled) approve.click();
          });
          approve = button('确认配对','primary',()=>submit(() => invoke('submit_pairing_pin',
            {sessionId:item.session_id,pin:input.value,trustLongTerm:trust.box.checked})));
          approve.disabled = true;
          body.replaceChildren(prompt,details,el('p','','请输入对方设备上显示的配对码。'),input,
            timeText(item.expires_at_unix),trust.row,group('dialog-actions',decline,approve));
          if (previous?.item.session_id === item.session_id && previous.item.attempts_remaining > item.attempts_remaining) {
            $('decision-errors').textContent = '配对码不匹配，还可尝试 ' + item.attempts_remaining + ' 次';
          }
          focus = input;
        }
      } else {
        title = '等待对方配对';
        decline = button('取消配对','',()=>submit(()=>invoke('cancel_outbound_pairing')));
        body.replaceChildren(el('p','','请在「' + item.target_nickname + '」上输入'),
          el('div','pin-display',item.pin_display),timeText(item.expires_at_unix),
          group('dialog-actions',decline));
        focus = decline;
      }
      $('decision-title').textContent = title;
      if (!dialog.open) dialog.showModal();
      focus.focus();
    }
    function settings() {
      const state = read();
      if (!state) return;
      const input = el('input');
      input.value = state.nickname;
      input.maxLength = 64;
      input.setAttribute('aria-label','本机名称');
      const updateName = button('保存','compact primary',async () => {
        const nickname = input.value.trim();
        if (!nickname || [...nickname].length > 32) throw new Error('设备名称需要 1 到 32 个字符');
        await invoke('set_nickname',{nickname});
        refresh();
        U.toast('名称已更新');
      });
      input.addEventListener('keydown',event => {
        if (event.key === 'Enter' && !event.isComposing) updateName.click();
      });
      const mode = el('select');
      mode.setAttribute('aria-label','附近设备可见性');
      for (const [value,label] of [['everyone','所有附近设备'],['trusted_only','仅信任的设备'],['invisible','隐藏本机']]) {
        const option = el('option','',label);
        option.value = value;
        mode.append(option);
      }
      mode.value = state.visibility;
      mode.addEventListener('change',async () => {
        mode.disabled = true;
        try {
          await invoke('set_visibility',{mode:mode.value});
          refresh();
        } catch(error) {mode.value=read().visibility;U.handle(error)}
        finally {mode.disabled=false}
      });
      const trust = checked('新配对时请求长期信任',remember());
      trust.box.addEventListener('change',()=>setRemember(trust.box.checked));
      const peers = el('div');
      for (const peer of state.trusted_peers) {
        const auto = checked('自动接收',peer.auto_accept);
        auto.box.setAttribute('aria-label','自动接收来自 ' + U.clean(peer.nickname) + ' 的文件');
        const setAuto = async value => {
          try {
            await invoke('set_peer_auto_accept',{fingerprint:peer.fingerprint,autoAccept:value});
            auto.box.checked = value;
            refresh();
          } catch(error) { auto.box.checked = !value; throw error; }
        };
        auto.box.addEventListener('change',()=>{
          if (!auto.box.checked) {setAuto(false).catch(U.handle);return}
          auto.box.checked = false;
          const enable = button('开启自动接收','primary',async () => {
            await setAuto(true);
            $('panel').close();
            U.toast('已开启自动接收');
          });
          panel('自动接收文件？',el('p','','允许「' + peer.nickname + '」直接保存文件，不再逐次询问。只对你能控制的设备开启。'),
            el('div','notice','接收位置\n' + (peer.default_save_dir || state.receive_dir)),
            group('dialog-actions',button('返回','',settings),enable));
        });
        const revoke = button('移除','text danger',()=>confirm('移除信任？',
          '将断开「' + peer.nickname + '」，下次传输需重新配对。','移除',async()=>{
            await invoke('revoke_peer',{fingerprint:peer.fingerprint});
            refresh();
          }));
        peers.append(group('setting-row',note(peer.nickname,peer.fingerprint_short),auto.row,revoke));
      }
      if (!peers.childElementCount) peers.append(el('p','','尚无长期信任的设备。'));
      panel('设置',el('h3','','本机名称'),group('edit-name',input,updateName),
        group('setting-row',note('附近设备可见性','隐藏后不广播本机。'),mode),trust.row,
        el('p','','仅本次运行有效，双方同意后才会保存信任。自动接收默认关闭。'),
        el('h3','','已信任设备'),peers,el('p','caption','ZTransfer 0.8.8 · 本地网络传输'));
    }
    function help() {
      const state = read();
      const paste = el('textarea');
      paste.placeholder = '粘贴另一台设备显示的连接口令';
      paste.maxLength = 4096;
      paste.autocomplete = 'off';
      paste.spellcheck = false;
      paste.setAttribute('aria-label','连接口令');
      const connect = button('连接','primary',async()=>{
        const qrUri = paste.value.trim();
        if (!qrUri) throw new Error('请先粘贴连接口令');
        const result = await invoke('connect_via_qr',{qrUri,trustLongTerm:remember()});
        $('panel').close();
        U.toast('已连接 ' + result.peer_nickname);
        refresh();
      });
      const steps = el('ol','network-guide');
      steps.append(
          el('li','','先由发送方打开系统个人热点或移动热点。'),
          el('li','','在接收方 Wi-Fi 列表中选中该热点，等它显示“已连接”。'),
          el('li','','回到电脑首页，点「同网未发现？显示普通码」，用手机扫新码。'));
      panel('连接设备',
        el('h3','','同网直接发送'),
        el('p','','保持两端应用打开。选文件后，在同网设备列表点「发送」。首次按提示核对配对码，接收端确认后开始传输。'),
        el('h3','','不同网络或同网无法互访'),
        el('p','','在首页点「显示热点码并自动加入」。手机扫描后确认开热点，电脑找到它会自动加入。要让电脑开热点可选「更多方式」。若系统无法建网，请手动连接。'),
        steps,
        el('p','caption','切换网络可能影响电脑上正在运行的下载。手机热点可能消耗移动数据。'),
        el('div','notice','口令仅能使用一次。请只提供给你认识的设备。'),
        el('h3','','用口令连接'),paste,group('dialog-actions',connect),
        el('p','caption',state ? '本机服务端口 ' + state.listen_port : ''));
    }
    return {render,tick,settings,help};
  }
  root.ZtDialogs = {mount};
})(globalThis);
