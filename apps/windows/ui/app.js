// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// Composition root. A single poll loop reconciles native state without
// racing pending dialogs or replacing live form fields.
(function(root) {
  'use strict';
  const F = root.ZtFormat;
  const U = root.ZtUI;
  const { $, el, group, avatar, iconButton, button, onClick, invoke, toast, handle } = U;
  let announced = false;
  let snapshot, timer, polling = false, pendingRefresh = false, version = 0;
  let remember = false, lastPeers = '', multi = false, sending = false;
  let paths = [], devices = [];
  const selected = new Set();
  const transfers = root.ZtTransfers.mount(refresh);
  const dialogs = root.ZtDialogs.mount({
    read:()=>snapshot, refresh, remember:()=>remember, setRemember:value=>{
      remember = value;
      if (explicit) changeOffer(true).catch(handle);
    }
  });

  function staged() {
    $('empty-files').hidden = !!paths.length;
    $('files').hidden = !paths.length;
    $('clear-files').hidden = !paths.length;
    $('staged-count').textContent = paths.length ? paths.length + ' 项' : '';
    $('files').replaceChildren(...paths.map(path=>{
      const item = el('li','list-row');
      const name = F.baseName(path);
      const label = el('span','ellipsis',name);
      label.title = path;
      item.append(U.icon('file'),label,iconButton('移除 ' + name,'close',()=>removePaths([path])));
      return item;
    }));
    lastPeers = '';
    renderDevices();
  }
  async function removePaths(removed) {
    if (!removed.length) return;
    await invoke('forget_paths',{paths:removed});
    const toRemove = new Set(removed);
    paths = paths.filter(path=>!toRemove.has(path));
    staged();
  }
  function addPaths(chosen) {
    if (!chosen.length) return;
    const before = paths;
    paths = F.mergePaths(paths,chosen);
    const accepted = new Set(paths);
    const ignored = chosen.filter(path=>!accepted.has(path));
    if (ignored.length) invoke('forget_paths',{paths:ignored}).catch(handle);
    if (before.length === paths.length) {toast('这些项目已加入列表，或路径不可用');return}
    transfers.setPage(false);
    staged();
    $('files').scrollTop = $('files').scrollHeight;
  }
  async function picker(command) {
    addPaths(await invoke(command));
  }
  function multiLabel() {
    $('multi-send').textContent = selected.size ? '发送给 ' + selected.size + ' 台' : '发送';
    $('multi-send').disabled = !selected.size || !paths.length || sending;
  }
  async function send(keys) {
    if (sending || !paths.length || !keys.length) return;
    sending = true;
    const submitted = [...paths];
    const failures = [];
    try {
      for (const deviceKey of keys) {
        try {
          await invoke('send_paths_to_device',{deviceKey,paths:submitted,trustLongTerm:remember});
          selected.delete(deviceKey);
        } catch(error) {failures.push(F.errorText(error))}
      }
      if (failures.length) {
        toast((keys.length>1 ? failures.length + ' 台设备未加入队列。' : '') + failures[0],true);
      } else {
        multi = false;
        selected.clear();
        await removePaths(submitted);
        toast('已加入发送队列');
      }
    } finally {
      sending = false;
      lastPeers = '';
      renderDevices();
      refresh();
    }
  }
  function renderDevices() {
    if (!snapshot) return;
    const current = root.ZtDevices.deviceRows(snapshot);
    if (current.length < 2 && !sending) multi = false;
    if (!multi) selected.clear();
    for (const key of selected) if (!current.some(item=>item.key === key)) selected.delete(key);
    const signature = JSON.stringify([current,multi,!!paths.length,sending,snapshot.visibility,!!snapshot.discovery_warning]);
    if (lastPeers === signature) return;
    lastPeers = signature;
    devices = current;
    const online = devices.filter(d=>d.connected).length;
    $('no-devices').hidden = !!devices.length;
    if (!devices.length) {
      const restricted = snapshot.visibility === 'trusted_only';
      const invisible = snapshot.visibility === 'invisible';
      $('lan-title').textContent = snapshot.discovery_warning ? '自动发现暂不可用' :
        invisible ? '本机已隐藏' : restricted ? '正在查找已信任的设备' : '正在查找同网设备';
      $('lan-description').textContent = invisible || restricted ?
        '点击右上角本机名称可更改可见范围，也可以手动配对。' :
        snapshot.discovery_warning ? '同网可用普通码。设备无法互访时，请用热点码。' :
        '同一局域网无需扫码。两端打开应用后，选文件再点设备旁的「发送」。';
    }
    $('devices-count').textContent = !devices.length ? '' :
      online ? online + ' 台已连接' : devices.length + ' 台附近设备';
    $('multi').hidden = current.length < 2;
    $('multi').textContent = multi ? '退出多选' : '多选';
    $('multi-send').hidden = !multi;
    multiLabel();
    $('devices').replaceChildren(...current.map(d=>{
      const name = el('strong','ellipsis',d.nickname);
      name.title = U.clean(d.nickname);
      const tags = group('row',name);
      if (d.connected) tags.append(el('span','pill connected',d.dual ? '已连接 · 双通道' : '已连接'));
      if (d.trusted) tags.append(el('span','pill trusted','已信任'));
      const subtitle = d.connected ?
        (d.trusted ? '设备标识 ' : '本次连接 · ') + d.fingerprint.slice(0,10) :
        (d.trusted ? '附近设备 · ' : '首次发送需配对 · ') + d.host;
      const row = group('list-row',avatar(d.connected?'devices':'wifi',d.connected?'':'muted'),
        group('grow',tags,el('div','caption ellipsis',subtitle)));
      if (multi) {
        const box = el('input');
        box.type = 'checkbox';
        box.checked = selected.has(d.key);
        box.setAttribute('aria-label','选择 ' + U.clean(d.nickname));
        box.addEventListener('change',()=>{
          if (box.checked) selected.add(d.key); else selected.delete(d.key);
          multiLabel();
        });
        row.prepend(box);
      } else {
        const go = button('发送','compact ' + (paths.length?'primary':''),()=>send([d.key]),'send');
        go.disabled = !paths.length || sending;
        if (!paths.length) go.title = '请先添加文件';
        row.append(go);
        if (d.connected) {
          row.append(button('断开','text',()=>{
            const disconnect = async ()=>{
              await invoke('disconnect_peer',{fingerprint:d.fingerprint});
              refresh();
            };
            if (snapshot.transfers.some(F.isActive)) {
              U.confirm('断开连接？','与「' + d.nickname + '」的传输可能会中断。','断开',disconnect);
            } else return disconnect();
          }));
        }
      }
      return row;
    }));
  }
  onClick($('pick-files'),()=>picker('pick_files'));
  onClick($('pick-folders'),()=>picker('pick_folders'));
  onClick($('clear-files'),()=>removePaths([...paths]));
  onClick($('multi'),()=>{multi = !multi;renderDevices()});
  onClick($('multi-send'),()=>send([...selected]));
  onClick($('settings'),dialogs.settings);
  onClick($('my-device'),dialogs.settings);
  onClick($('help'),dialogs.help);
  onClick($('open-dir'),()=>invoke('open_received_folder',{transferId:null}));
  onClick($('change-dir'),async()=>{
    if (await invoke('pick_receive_dir')) {toast('新接收任务将使用此位置');refresh()}
  });

  let offer, issuing = false, explicit = false, qrEpoch = 0;
  function lanVisible(on) {
    $('lan-panel').hidden = !on;
    $('cross-panel').hidden = on;
    $('link-title').textContent = on ? '同网普通码' : '跨网连接';
  }
  function fallback(label,hint,action = '生成口令') {
    $('qr-code').disabled = true;
    $('qr-code').replaceChildren(group('placeholder',U.icon('qr'),el('span','',label)));
    $('qr-hint').textContent = hint;
    $('qr-expiry').textContent = '';
    $('qr-copy').disabled = true;
    $('refresh-label').textContent = action;
  }
  const hot = root.ZtHotspot.mount({
    read:()=>snapshot, remember:()=>remember, hint:fallback, fit:fitGrid, refresh,
    claim:()=>{
      if (issuing) throw new Error('正在刷新普通码，请稍后再试');
      qrEpoch++;
      offer = null;
      explicit = false;
      lanVisible(false);
      fallback('热点直传','正在准备临时连接','查看连接');
    },
    restore:()=>{
      lanVisible(false);
      fallback('热点直传已结束','可按需生成同网普通码');
      refresh();
    }
  });
  function showTime() {
    dialogs.tick();
    hot.tick();
    if (!offer) return;
    const remaining = F.timeLeft(offer.expires_at_unix);
    if (remaining) {
      $('qr-expiry').textContent = (offer.trust_long_term ? '请求长期信任' : '仅本次连接') +
        ' · ' + F.clock(remaining) + ' 后失效';
      if ($('zoom-time')) $('zoom-time').textContent = $('qr-expiry').textContent + ' · 仅供本人设备扫描';
    } else {
      offer = null;
      fallback('口令已过期','需要时再生成新的口令');
      refresh();
    }
  }
  function sizeCode() {
    for (const wrap of document.querySelectorAll('.qr-display')) fitGrid(wrap);
  }
  function fitGrid(wrap) {
    const code = wrap.querySelector('svg[role="img"]');
    if (!code || !wrap.clientWidth) return;
    // Rasterize each cell to an integer number of physical pixels at this DPI.
    const width = wrap.clientWidth;
    const modules = code.viewBox.baseVal.width;
    const dpi = window.devicePixelRatio || 1;
    const scale = Math.max(1, Math.floor(width * dpi / modules));
    const pixels = Math.min(width, modules * scale / dpi);
    code.style.width = code.style.height = pixels + 'px';
  }
  new ResizeObserver(sizeCode).observe($('qr-code'));
  window.addEventListener('resize',sizeCode);
  async function changeOffer(auto = false) {
    if (hot.exclusive()) { if (!auto) hot.open(); return; }
    if (!snapshot || issuing) return;
    if (auto && !explicit) return;
    explicit = true;
    lanVisible(true);
    issuing = true;
    const epoch = ++qrEpoch;
    offer = null;
    $('qr-refresh').disabled = $('close-lan').disabled = true;
    fallback('正在生成','仅供同一网络使用，不会开启热点','换一个');
    try {
      const fresh = await invoke('generate_qr_pairing',{trustLongTerm:remember});
      if (epoch !== qrEpoch) return;
      if (!fresh.addrs?.some(ip=>!ip.startsWith('127.'))) {
        await invoke('revoke_qr_pairing');
        fallback('暂未连接局域网','连接 Wi-Fi 或热点后重试','重试');
        return;
      }
      offer = fresh;
      const qr = U.qrGraphic(fresh.qr_svg);
      if (qr) { $('qr-code').disabled=false; $('qr-code').replaceChildren(qr); sizeCode(); }
      else fallback('无法显示二维码','请使用下方的复制口令');
      $('qr-copy').disabled = false;
      $('refresh-label').textContent = '换一个';
      showTime();
    } catch(error) {
      fallback('暂时无法生成口令','请检查网络后重试','重试');
      throw error;
    } finally {
      issuing = false;
      $('qr-refresh').disabled = $('close-lan').disabled = false;
    }
  }
  async function copyOffer() {
    if (!offer || !F.timeLeft(offer.expires_at_unix)) throw new Error('口令已失效，请重试');
    const code = offer.qr_uri;
    try {
      await navigator.clipboard.writeText(code);
      toast('已复制一次性口令，请只发给自己的设备');
    } catch {
      const text = el('textarea');
      text.value = code;
      text.readOnly = true;
      text.spellcheck = false;
      U.panel('复制连接口令',el('p','','按 Ctrl+C 复制，请只发给自己的设备。'),text);
      text.select();
    }
  }
  onClick($('qr-code'),()=>{
    if (!offer || !F.timeLeft(offer.expires_at_unix)) return;
    const code = U.qrGraphic(offer.qr_svg);
    if (!code) return;
    const target = group('qr-display zoom',code);
    const time = el('p','caption');
    time.id = 'zoom-time';
    U.panel('扫码连接',target,time);
    fitGrid(target);
    showTime();
  });
  onClick($('qr-copy'),copyOffer);
  onClick($('qr-refresh'),()=>changeOffer(false));
  onClick($('show-lan'),()=>changeOffer(false));
  onClick($('close-lan'),async()=>{
    if (issuing || hot.exclusive()) return;
    issuing = true;
    qrEpoch++;
    try {
      if (offer) await invoke('revoke_qr_pairing');
      explicit = false;
      offer = null;
      fallback('已关闭同网码','仅在同一网络使用');
      lanVisible(false);
    } finally { issuing = false; }
  });
  setInterval(showTime,1000);
  function update(state,qrVersion) {
    const changed = snapshot && (snapshot.visibility !== state.visibility || snapshot.nickname !== state.nickname);
    snapshot = state;
    if (changed) {
      offer = null; explicit = false;
      fallback('连接设置已变更','可按需生成新的普通码');
      lanVisible(false);
      qrEpoch++;
    }
    if (!issuing && offer && qrVersion === qrEpoch && state.active_qr_session !== offer.session_id) {
      offer = null;
      explicit = false;
      if (state.qr_network_changed) {
        fallback('网络已切换','确认两端在同一网络，再重新生成二维码','重新生成');
      } else {
        fallback('口令已使用或失效','设备已连接时可直接发送');
      }
    }
    if (!hot.exclusive()) {
      $('auto-phone').disabled = false;
      $('show-lan').disabled = false;
    }
    if (!offer && $('panel').open && ($('panel-title').textContent === '复制连接口令' || $('zoom-time'))) $('panel').close();
    $('dot').classList.toggle('online',state.visibility !== 'invisible');
    $('device-name').textContent = U.clean(state.nickname);
    $('my-device').title = ({everyone:'附近可见',trusted_only:'仅信任的设备可见',invisible:'本机已隐藏'})[state.visibility] + ' · 点击设置';
    $('directory').textContent = state.receive_dir;
    $('open-dir').title = state.receive_dir;
    $('space').textContent = '可用空间 ' + F.formatBytes(state.free_space_bytes);
    $('connection-alert').hidden = !state.discovery_warning;
    $('connection-alert').textContent = U.clean(state.discovery_warning);
    renderDevices();
    transfers.render(state.transfers);
    dialogs.render(state);
    if (!announced) {
      announced = true;
      requestAnimationFrame(()=>invoke('client_ready').catch(handle));
    }
  }
  function warning(label) {
    $('connection-alert').textContent = label;
    $('connection-alert').hidden = false;
    $('dot').classList.remove('online');
  }
  function refresh() {
    version++;
    clearTimeout(timer);
    if (polling) pendingRefresh = true;
    else timer = setTimeout(poll,0);
  }
  async function poll() {
    if (polling) return;
    polling = true;
    const nowVersion = version;
    const qrVersion = qrEpoch;
    let alarm;
    try {
      const snapshotRequest = invoke('get_state',{compact:$('history').hidden});
      const state = await Promise.race([snapshotRequest,new Promise((resolve,reject)=>{
        alarm = setTimeout(()=>reject('读取超时，正在重新连接本机服务'),6000);
      })]);
      if (version === nowVersion) update(state,qrVersion);
    } catch(error) {
      warning('本机服务暂时不可用。' + F.errorText(error));
    } finally {
      clearTimeout(alarm);
      polling = false;
      const delay = document.hidden ? 2200 : snapshot?.transfers.some(F.isActive) ? 380 : 850;
      timer = setTimeout(poll,pendingRefresh?0:delay);
      pendingRefresh = false;
    }
  }
  async function drag() {
    try {
      const event = await invoke('drain_drag_state');
      $('drag').hidden = !event.drag_hover;
      if (event.dropped_paths.length) addPaths(event.dropped_paths);
      if (event.error) handle(event.error);
    } catch { $('drag').hidden = true; }
    finally { setTimeout(drag,document.hidden?1000:180); }
  }
  $('panel').addEventListener('close',()=>{
    const content = $('panel-body');
    if (!($('panel').open)) content.replaceChildren();
  });
  document.addEventListener('visibilitychange',refresh);
  hot.init().catch(handle).finally(poll);
  drag();
})(globalThis);
