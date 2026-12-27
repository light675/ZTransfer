// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// Exactly one live invitation. Native code owns Wi-Fi, the idle deadline
// and authentication status. Closing a dialog never tears down a transfer.
(function(root) {
  'use strict';
  const U = root.ZtUI, F = root.ZtFormat;
  const { $, el, group, button, onClick, invoke, toast, panel } = U;
  function mount({read,remember,claim,restore,hint,fit,refresh}) {
    let active, busy = false, querying = false, restoring = true;
    let stage = '', action = '', retry = 0, conceal, hideKey, attempt = 0;
    const exclusive = () => restoring || !!active || busy;
    const inPanel = () => $('panel').open && !!$('hot-content');
    let scanState = '';
    const inUse = ()=>!!(read()?.transfers.some(F.isActive) || $('decision').open);
    const eligible = id => !busy && !document.hidden && inPanel() && stage === 'manage' &&
      valid() && active.session_id === id && active.host === 'phone' && !active.manual && !inUse();
    const search = root.ZtPhoneSearch({
      eligible,
      probe: sessionId=>invoke('scan_phone_hotspot',{sessionId}),
      notify: code=>{scanState=code;joinProgress();},
      join: id=>eligible(id) ? join(true) : undefined
    });
    function pauseSearch() {
      if (search.running()) {
        search.stop();
        scanState = 'paused';
        joinProgress();
      }
    }
    function autoStart() {
      if (busy || restoring || !read()) return;
      if (active) return manage();
      if (inUse()) return toast('有传输或确认正在进行。请完成或暂停后再切换 Wi-Fi。',true);
      return start('phone',true);
    }
    function dialog(name,title,...nodes) {
      if (name!=='manage') pauseSearch();
      stage = name;
      hideKey?.();
      hideKey = null;
      clearTimeout(conceal);
      const body = group('hot-content',...nodes);
      body.id = 'hot-content';
      panel(title,body);
    }
    function info() {
      $('hotspot-label').textContent = active ? '热点管理' : '更多方式';
      $('show-lan').disabled = restoring || busy || !!active;
      $('show-lan').hidden = !!active;
      $('auto-phone').disabled = restoring || busy || !read();
      $('auto-label').textContent = active ? '查看本次连接' : '显示热点码并自动加入';
      $('cross-title').textContent = active ? (active.paired?'已完成配对':'热点直传中') : '不在同一网络？';
      $('cross-text').textContent = !active ? '手机扫码开临时热点，电脑找到后自动加入。连接后两端都能发文件。' :
        active.paired ? '可直接在设备列表中发送，传输完成后再结束热点。' :
        active.host==='phone' && !active.manual ? '请打开本次连接查看热点码。关闭扫码窗口会暂停查找。' :
        '打开本次连接，查看二维码和设备接入状态。';
      $('cross-warning').hidden = !!active;
      $('hotspot').classList.toggle('hosting',!!active);
      $('hotspot').disabled = restoring || busy;
      if (!active) return;
      const pc = active.host === 'pc';
      const label = active.request ? '等待你确认接入' : active.paired ? '已完成配对' : pc ? '电脑发送' : '手机发送';
      hint(label,active.paired ? '传输结束后在热点管理中关闭' : '点下方按钮继续热点直传',
        active.paired ? '管理热点' : '查看连接');
    }
    function set(value) {
      active = value;
      info();
      time();
    }
    function choice(host,title,description,icon) {
      const btn = button('','hot-choice',()=>review(host));
      btn.append(U.avatar(icon),U.note(title,description),U.icon('right'));
      return btn;
    }
    function choose() {
      dialog('choose','更多连接方式',
        el('p','','也可以指定哪台设备开热点。这里使用手动确认，首页支持电脑自动加入手机热点。'),
        choice('pc','发送到手机','这台电脑开热点，手机扫码加入。','up'),
        choice('phone','从手机接收','手机扫码开热点，电脑确认后加入。','down'),
        el('p','caption','已有个人热点？接收端在系统 Wi-Fi 中加入，等待同网发现或用普通码配对。'));
    }
    function review(host) {
      const pc = host === 'pc';
      const items = [el('p','',pc ? '电脑将创建仅用于本次传输的临时热点。请用自己的手机扫码，确认加入。' :
        '先生成热点码，用发送文件的手机扫码。等手机显示热点已开启，再在这里连接。')];
      if (read()?.transfers.some(F.isActive))
        items.push(el('div','warning','当前有传输任务，切换网络可能中断传输。'));
      items.push(el('div','notice',pc ? '配对后，请选择手机发送文件。5 分钟内无人配对，临时热点会自动关闭。' :
        '生成热点码不会切换网络。你可以先在手机上选好文件。'));
      items.push(group('dialog-actions',button('返回','',choose),
        button(pc?'开启电脑热点':'生成热点码','primary',()=>start(host),'wifi')));
      dialog('review',pc?'发送到手机':'从手机接收',...items);
    }
    async function start(host, automatic = false) {
      if (busy || active || restoring) return;
      claim();
      busy = true;
      search.stop();
      scanState = action = '';
      info();
      dialog('wait','热点直传',el('p','',host === 'pc' ? '正在开启电脑热点…' : '正在生成热点码…'));
      try {
        set(await invoke('start_hotspot',{host,remember:remember()}));
        if (inPanel()) manage();
        refresh();
      } catch (e) {
        if (inPanel()) dialog('failed','暂时无法开启热点',el('p','',F.errorText(e)),
          el('div','notice','也可以由发送方在系统设置中打开个人热点或移动热点。接收端加入后，在电脑首页选择同网设备或显示普通码。'),
          group('dialog-actions',button('返回首页','',()=>$('panel').close()),button('重新选择','primary',choose)));
        else U.handle(e);
      } finally {
        busy = false;
        info();
        if (!active) restore();
        else {
          if (automatic && eligible(active.session_id)) search.start(active.session_id);
          else if (automatic && valid()) {scanState='paused';joinProgress();}
          joinProgress();
          check();
        }
      }
    }
    function valid() {
      return !!active && !active.paired && !!active.qr_svg && F.timeLeft(active.expires_at_unix) > 0;
    }
    function time() {
      if (!active) return;
      const left = F.timeLeft(active.expires_at_unix);
      if (!left && active.qr_svg) {
        search.stop();
        active.qr_svg = '';
        if (inPanel() && stage === 'manage') manage();
      }
      const text = valid() ? (active.remember ? '请求长期信任' : '仅本次连接') + ' · ' + F.clock(left) + ' 后失效' : '';
      if ($('hot-time')) $('hot-time').textContent = text;
      $('qr-expiry').textContent = text;
    }
    function joinProgress() {
      const note = $('hot-progress');
      if (!note || !active || active.paired || active.manual) return;
      const state = active.join;
      const joined = state?.association === 'joined' && !state.expired && !action;
      const pending = state?.association === 'requested' && !state.expired && !action;
      const scanning = search.running();
      const retrying = !!action || state?.expired || (state && !joined && !pending);
      const line = $('hot-instruction'), button = $('hot-join-action');
      const bad = scanState === 'incompatible';
      if (line && button) {
        line.textContent = joined ? '保持手机热点开启，等待两端完成配对。' :
          pending || scanState==='found' ? '正在连接手机热点，请稍候。' :
          scanning ? '请用手机端「扫一扫」开启临时热点。' :
          bad ? '热点校验未通过，电脑没有切换 Wi-Fi。' :
          retrying ? '可再次确认连接，或在系统 Wi-Fi 中手动加入下方热点。' :
          '用手机扫码并开启热点。看到手机提示已开启后再连接。';
        button.disabled = !!joined || !!pending || bad || busy;
        const text = joined ? '已加入手机热点' : pending ? '已请求加入' : scanning ? '暂停自动查找' :
          bad ? '已停止自动连接' : retrying ? '重新连接手机热点' : '连接手机热点';
        if (button.textContent !== text) button.replaceChildren(U.icon('wifi'),document.createTextNode(text));
        const resume=$('hot-resume');
        if (resume) resume.hidden = bad || scanning || !!state || busy || !scanState;
      }
      const message = action || (scanState ? F.describeScan(scanState) : F.describeJoin(state));
      if (note.textContent !== message) {
        note.hidden = !message;
        note.textContent = message;
      }
    }
    function manage() {
      const s = active;
      if (!s) return;
      const pc = s.host === 'pc';
      if (s.request) {
        showClient(s);
        return;
      }
      const nodes = [];
      const title = s.paired ? '已完成配对' : pc ? '发送到手机' : s.manual ? '同网普通码' : '手机扫码开热点';
      let graphic;
      if (s.paired) {
        nodes.push(U.blank('check','设备已认证',pc ? '回到首页，选择文件和手机发送。' : '请在手机上选择文件并发送，在电脑上确认接收。'));
        nodes.push(el('div','notice','传输时请保持热点开启。完成后，记得在两端结束本次热点直传。'));
      } else {
        const line = s.manual ? '确认两端已加入同一热点，用手机重新扫这个普通码。' :
          pc ? '电脑热点已开启。请用手机扫码加入。如系统另有接入请求，请核对后确认。' :
          '用手机扫码并开启热点。手机显示已开启后，点下方按钮连接。';
        const qr = valid() && U.qrGraphic(s.qr_svg);
        if (qr) {
          const clock = el('div','caption');
          clock.id = 'hot-time';
          graphic = group('qr-display hot-code',qr);
          const instruction = el('p','hot-line',line);
          instruction.id = 'hot-instruction';
          nodes.push(group('hot-visual',graphic,clock),instruction);
        } else {
          nodes.push(el('div','notice','本次连接码已使用或失效。若未完成配对，请确认两端已连到热点，改扫普通码。'));
        }
        if (!pc && !s.manual && qr) {
          const progress = el('p','notice');
          progress.id = 'hot-progress';
          progress.setAttribute('role','status');
          progress.hidden = true;
          const connect = button('连接手机热点','primary hot-join',()=>{
            if (search.running()) pauseSearch();
            else if (scanState!=='incompatible') confirmJoin();
          },'wifi');
          connect.id = 'hot-join-action';
          const resume = button('继续查找并自动加入','text hot-join',()=>{
            if (inUse()) return toast('请先完成或暂停当前传输。',true);
            if (eligible(s.session_id)) {action='';search.start(s.session_id);}
          });
          resume.id='hot-resume';
          resume.hidden=true;
          nodes.push(progress,connect,resume);
        }
      }
      const name = el('span','hot-name',s.ssid);
      const reveal = button('显示密码','text',async()=>{
        if (name.textContent !== s.ssid) { hide(); return; }
        const key = await invoke('hotspot_password',{sessionId:s.session_id});
        if (s !== active || !inPanel() || !name.isConnected || document.hidden || hideKey !== hide) return;
        name.textContent = key;
        reveal.textContent = '隐藏密码';
        reveal.setAttribute('aria-pressed','true');
        conceal = setTimeout(hide,12000);
      });
      function hide() {
        clearTimeout(conceal);
        name.textContent = s.ssid;
        reveal.textContent = '显示密码';
        reveal.setAttribute('aria-pressed','false');
      }
      hide();
      nodes.push(group('row hot-key',name,reveal));
      const more = s.paired ? button('返回首页','primary',()=>$('panel').close()) :
        button(s.manual ? '刷新普通码' : '改用普通码','',normal);
      nodes.push(group('dialog-actions hot-actions',button('结束热点直传','text danger',confirmEnd),more));
      dialog('manage',title,...nodes);
      hideKey = hide;
      joinProgress();
      if (graphic) fit(graphic);
      time();
    }
    function showClient(s) {
      const req = s.request;
      async function answer(allow) {
        if (s !== active || busy || s.request !== req) return;
        busy = true;
        try {
          await invoke('answer_hotspot_client',{sessionId:s.session_id,requestId:req.id,allow});
          s.request = null;
          info();
          if (inPanel()) manage();
          toast(allow ? '已同意接入，等待手机认证' : '已拒绝本次接入');
        } finally { busy = false; info(); }
      }
      const name = String(req.name || '').trim() || '未提供名称的设备';
      dialog('client','允许设备接入热点？',
        group('hot-device',U.avatar('wifi'),U.note(name,'来自 Windows 的无线连接请求')),
        el('p','','仅当自己的手机刚刚扫过本次热点码，并且正在加入同名热点时，才允许接入。'),
        el('div','notice','设备名称未经验证。接入后还需通过配对认证，文件仍按接收设置处理。'),
        group('dialog-actions',button('拒绝接入','',()=>answer(false)),button('允许本次接入','primary',()=>answer(true))));
    }
    function confirmJoin() {
      dialog('join','切换电脑 Wi-Fi？',
        el('p','','请先确认手机已开启 ' + active.ssid + '。连接后可能暂时无法上网，正在进行的下载也可能中断。'),
        group('dialog-actions',button('返回','',manage),button('确认加入','primary',join)));
    }
    async function join(automatic = false) {
      if (!active || busy || !valid()) return;
      if (automatic === true && !eligible(active.session_id)) return;
      search.stop();
      scanState = '';
      busy = true;
      const s = active;
      try {
        ++attempt;
        const result=await invoke('join_hotspot',{sessionId:s.session_id,automatic:automatic===true});
        action = '';
        s.join = {association:result==='joined' ? 'joined' : 'requested'};
      } catch(e) {
        const reason=F.errorText(e);
        if (reason.includes('同名热点')) {
          scanState='incompatible';
          action='';
        } else {
          action = reason + ' 也可以显示临时密码，在系统 Wi-Fi 中手动加入。';
        }
      } finally {
        busy = false;
        if (inPanel()) manage();
        check();
      }
    }
    async function normal() {
      if (!active || busy) return;
      pauseSearch();
      busy = true;
      try {
        action = '';
        set(await invoke('hotspot_lan_code',{sessionId:active.session_id}));
        if (inPanel()) manage();
        refresh();
      } finally {busy = false; info(); joinProgress();}
    }
    function confirmEnd() {
      dialog('end','结束热点直传？',
        el('p','',active.host === 'pc' ? '将关闭这次创建的电脑热点，传输可能中断。' :
          '将停止本次配对。请在手机上结束临时热点，需要时在电脑上重新选择原 Wi-Fi。'),
        group('dialog-actions',button('返回','',manage),button('确认结束','danger',stop)));
    }
    function finished() {
      if (inPanel()) $('panel').close();
      search.stop();
      active = null;
      scanState = action = '';
      info();
      restore();
    }
    async function stop() {
      if (!active || busy) return;
      busy = true;
      try {
        await invoke('stop_hotspot',{sessionId:active.session_id});
      } finally { busy = false; }
      finished();
      toast('已结束本次热点直传');
    }
    async function check() {
      if (!active || busy || querying) return;
      const s = active;
      querying = true;
      const original = attempt;
      try {
        const status = await invoke('hotspot_status',{sessionId:s.session_id});
        if (busy || s !== active || original !== attempt) return;
        retry = 0;
        if (!status) {
          finished();
          toast('本次热点直传已结束。请检查设备连接，必要时重新开启。',true);
          return;
        }
        if (!status.pending || status.paired || status.join) {
          search.stop();
          scanState = '';
        }
        if (status.join && !s.manual && !status.paired) {
          s.join = status.join;
          joinProgress();
        }
        const request = status.pending && !status.paired ? status.request : null;
        if (s.paired !== status.paired || (s.qr_svg && !status.pending) || s.request?.id !== request?.id) {
          s.request = request;
          s.paired = status.paired;
          if (!status.pending) s.qr_svg = '';
          info();
          if (inPanel() && stage !== 'end') manage();
          else if (request && !$('panel').open) toast('有设备请求接入，请打开热点管理确认');
        }
      } catch {
        pauseSearch();
        if (++retry === 3) toast('暂时获取不到热点状态，请检查系统 Wi-Fi',true);
      } finally { querying = false; }
    }
    function open() {
      if (busy || restoring) return toast('正在准备，请稍候');
      if (active) manage(); else choose();
    }
    async function init() {
      try {
        const current = await invoke('current_hotspot');
        if (current) { claim(); set(current); }
      } finally { restoring = false; info(); }
    }
    function protectKey() {
      pauseSearch();
      hideKey?.();
      hideKey = null;
      clearTimeout(conceal);
    }
    new MutationObserver(()=>{ if (!$('panel').open) protectKey() })
      .observe($('panel'),{attributes:true,attributeFilter:['open']});
    $('panel').addEventListener('beforetoggle',event=>{ if (event.newState === 'closed') protectKey() });
    $('panel').addEventListener('cancel',protectKey);
    document.addEventListener('visibilitychange',()=>{ if (document.hidden) protectKey() });
    $('panel').addEventListener('close',()=>{ if (!$('panel').open) protectKey(); });
    root.addEventListener('blur',()=>hideKey?.());
    onClick($('auto-phone'),autoStart);
    onClick($('hotspot'),open);
    return {exclusive,init,open,tick:()=>{ time(); if (inUse()) pauseSearch(); check(); }};
  }
  root.ZtHotspot = {mount};
})(globalThis);
