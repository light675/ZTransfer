// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// Only loaded by the local browser harness, never packaged in the app.
(function (root) {
  'use strict';
  const scene = location.search.slice(1) || 'home';
  const time = Math.floor(Date.now()/1000);
  const mib = 1024 * 1024;
  const fp = 'c'.repeat(64);
  const peer = {host:'192.168.8.65',port:45220,nickname:'Mate 90 Pro',peer_fingerprint:fp,trusted:true};
  const records = [
    {transfer_id:'first',direction:'upload',title:'旅行影像 · 山野日记.mp4',peer_name:peer.nickname,
      total_bytes:2348*mib,committed_bytes:1460*mib,bytes_per_sec:78.3*mib,status:'in_progress',updated_at:time},
    {transfer_id:'second',direction:'receive',title:'项目资料',peer_name:'平板',total_bytes:37*mib,committed_bytes:37*mib,
      final_path:'E:\\ZTransfer\\项目资料',is_folder:true,status:'completed',updated_at:time-5},
    {transfer_id:'third',direction:'upload',title:'记录.zip',total_bytes:800*mib,committed_bytes:400*mib,
      can_resume:true,status:'paused_network',updated_at:time-60,last_error:'connection interrupted'},
    {transfer_id:'fourth',direction:'upload',title:'家人合照.jpg',peer_name:peer.nickname,total_bytes:4932040,
      committed_bytes:4932040,status:'completed',updated_at:time-460},
    {transfer_id:'fifth',direction:'receive',title:'<img src=x onerror=alert(1)>' + '测试'.repeat(100),total_bytes:0,
      committed_bytes:0,status:'completed',updated_at:time-800}];
  const data = { nickname:'书房电脑',visibility:'everyone',listen_port:49601,receive_dir:'D:\\Downloads\\ZTransfer',
    free_space_bytes:128836400645,nearby_devices:[],connected_peers:[peer],pending_incoming_transfers:[],
    active_outbound_pin:null,active_qr_session:null,pending_pairings:[],trusted_peers:[
      { nickname:peer.nickname,fingerprint:fp,fingerprint_short:fp.slice(0,12),trusted:true,auto_accept:false }
    ],transfers:records };
  const calls = [];
  const errors = [];
  const $ = id => document.getElementById(id);
  const assert = (value,label)=>{if(!value)errors.push(label)};
  const pause = () => new Promise(resolve=>setTimeout(resolve,18));
  root.addEventListener('error',e=>errors.push('error ' + e.message + ':' + e.lineno));
  root.addEventListener('unhandledrejection',e=>errors.push('promise ' + e.reason));
  if (scene === 'empty') {data.connected_peers=[];data.transfers=[]}
  if (scene === 'busy' || scene === 'flow') data.nearby_devices.push({host:'10.0.0.8',port:23480,id:'a1',nickname:'华为平板',trusted:false});
  const receive = {request_id:'a9',size_bytes:2048*mib,relative_path:'照片与视频 · 32 个文件',
    peer_nickname:peer.nickname,peer_fingerprint:fp};
  if (scene === 'rejoin') {
    data.transfers = [{transfer_id:'pending',title:'报告 <img src=x>.zip',direction:'upload',peer_name:peer.nickname,
      committed_bytes:80*mib,total_bytes:100*mib,status:'paused',can_resume:true,reconnect_to:'4'.repeat(64),updated_at:time}];
  }
  if (scene === 'reading') {
    data.transfers = [{transfer_id:'check',title:'课程录像.mp4',direction:'receive',peer_name:'手机',status:'checking_resume',
      committed_bytes:700*mib,total_bytes:1000*mib,check:{read:175*mib,total:700*mib},updated_at:time}];
  }
  if (scene === 'decision') data.pending_incoming_transfers=[receive];
  if (scene === 'discard') {
    Object.assign(peer, {port:0,reverse:true,return_channels:2});
    data.transfers = [{ transfer_id:'part',direction:'receive',is_folder:true,title:'临时测试包',
      total_bytes:137*mib,committed_bytes:42*mib,can_discard:true,
      status:'paused_cancelled',updated_at:time-61 }];
  }
  if (scene === 'pin') data.pending_pairings=[{session_id:'session1',initiator_nickname:peer.nickname,
    initiator_fingerprint_short:fp.slice(0,12),attempts_remaining:3,state:'pending_user_pin',
    expires_at_unix:time+90,preview:{summary:'文档.pdf',file_count:1,total_bytes:410532}}];
  const mockHot = (host='pc') => ({
    session_id:'hot-demo',code_id:'hot-demo',host, paired:false,manual:false,
    ssid:'DIRECT-T2-ZTransfer-F4P8V7',qr_svg:root.fixtureSvg,expires_at_unix:time+300,remember:false
  });
  const auto=scene.startsWith('auto');
  if (auto && scene!=='autobusy') data.transfers=[];
  if (scene==='lanonly') {
    data.transfers=[];data.connected_peers=[];
    data.nearby_devices=[{id:'ephem:tree',host:'192.168.1.9',port:41004,nickname:'书房的手机',trusted:false}];
  }
  let finishSearch;
  let wireless = scene === 'hotrestore' ? mockHot() : null;
  let join = null;
  const joining = {
    hotjoined: [{association:'joined',hinted:true}, '等待手机认证'],
    hotlost: [{association:'lost'}, '已断开手机热点'],
    hotmissing: [{association:'missing'}, '没找到手机热点'],
    hotexpired: [{association:'requested',expired:true}, '尚未配对']
  }[scene];
  let client = scene === 'hotgate' || scene === 'hotdeny' || scene === 'hotaccept'
    ? {id:71,name:'<img src=x> 手机'} : null;
  if (wireless) data.active_qr_session = wireless.session_id;
  root.__TAURI__ = {core:{invoke:async (name,args) => {
    calls.push({name,args});
    switch(name){
      case 'current_hotspot': return wireless;
      case 'start_hotspot':
        if (scene === 'hotfail') throw '本机没有可用的无线网卡';
        assert(!wireless && ['pc','phone'].includes(args.host),'wrong host');
        wireless = mockHot(args.host);
        data.active_qr_session=wireless.session_id;
        return wireless;
      case 'hotspot_password':return 'DEMO-SYNTHETIC-KEY';
      case 'hotspot_lan_code':
        assert(wireless && args.sessionId === wireless.session_id,'wrong fallback ID');
        data.active_qr_session='manual-code';
        wireless = {...wireless,manual:true,code_id:data.active_qr_session};
        return wireless;
      case 'hotspot_status':return wireless && {paired:false,pending:true,request:client,join};
      case 'answer_hotspot_client':
        assert(args.sessionId==='hot-demo' && args.requestId===71 && !!client,'wrong wireless prompt');
        assert(args.allow===(scene==='hotaccept'),'consent inverted');
        client = null;
        return null;
      case 'scan_phone_hotspot':
        assert(wireless?.host==='phone' && args.sessionId===wireless.session_id,'scan missing authorization');
        assert(Object.keys(args).length===1,'SSID or credentials from WebView');
        if (scene==='autodenied') return 'denied';
        if (scene==='autoambiguous') return 'incompatible';
        if (scene==='autowait') return 'searching';
        if (['autoclose','autostop','automanual','autopause'].includes(scene)) return new Promise(resolve=>finishSearch=resolve);
        return 'found';
      case 'join_hotspot':
        if(auto) assert(args.automatic===true,'auto join must request second native check');
        else assert(!args.automatic,'manual attempt without confirmation');
        assert(wireless?.host==='phone' && args.sessionId === wireless.session_id,'wrong join');
        join = joining ? joining[0] : {association:'requested'};
        return null;
      case 'stop_hotspot':
        assert(wireless && args.sessionId === wireless.session_id,'wrong stop');
        wireless = null;
        data.active_qr_session=null;
        return null;
      case 'get_state':return JSON.parse(JSON.stringify(data));
      case 'drain_drag_state':return {drag_hover:false,dropped_paths:[]};
      case 'generate_qr_pairing':
        data.active_qr_session='example-only';data.qr_network_changed=false;
        return {qr_svg:root.fixtureSvg,session_id:'example-only',addrs:['192.168.8.1'],expires_at_unix:time+120,
          qr_uri:'synthetic',trust_long_term:false};
      case 'pick_files':return ['E:\\旅行\\山野日记.mp4','E:\\旅行\\地图.png'];
      case 'pick_folders':return ['E:\\相册'];
      case 'send_paths_to_device':return '1234';
      case 'decide_incoming_transfer': data.pending_incoming_transfers=[];return true;
      case 'revoke_qr_pairing':data.active_qr_session=null;return null;
      case 'set_visibility':data.visibility=args.mode;data.active_qr_session=null;return null;
      case 'set_nickname':data.nickname=args.nickname;return null;
      case 'pause_transfer':data.transfers[0].status='paused';data.transfers[0].can_resume=true;return null;
      case 'resume_transfer':data.transfers[0].status='in_progress';data.transfers[0].can_resume=false;return null;
      case 'discard_transfer':
        assert(args.transferId === 'part' && args.isFolder === true,'wrong discard target');
        Object.assign(data.transfers[0], {can_discard:false,status:'cancelled',committed_bytes:0});
        return null;
      case 'client_ready':case 'forget_paths':case 'open_received_folder':return null;
      default:errors.push('Unexpected ' + name);return null;
    }
  }}};
  async function run() {
    await pause();
    const countCall = name => calls.filter(c=>c.name===name).length;
    assert(!countCall('generate_qr_pairing') && !countCall('scan_phone_hotspot') &&
      !countCall('join_hotspot') && !countCall('start_hotspot'),'network or QR requested on startup');
    assert($('lan-panel').hidden,'ordinary QR should be opt-in');
    if (scene==='zoom' || scene==='network') {
      $('show-lan').click();await pause();
      assert(!$('lan-panel').hidden && $('qr-code').querySelector('svg path'),'ordinary QR not rendered');
    }
    if (scene==='lanonly') {
      assert($('devices').textContent.includes('书房的手机'),'LAN peer not shown');
      $('pick-files').click();await pause();
      $('devices').querySelector('button.primary').click();await pause();
      assert(countCall('send_paths_to_device')===1 && !countCall('generate_qr_pairing') &&
        !countCall('scan_phone_hotspot') && !countCall('start_hotspot'),'LAN triggered QR or radio');
    }
    if (auto) {
      $('auto-phone').click();await pause();
      if(scene==='autobusy'){
        assert(!countCall('start_hotspot') && !countCall('scan_phone_hotspot') &&
          !countCall('join_hotspot'),'switched while files were moving');
        return;
      }
      assert(countCall('start_hotspot')===1 && countCall('scan_phone_hotspot')===1,'missing initial scan');
      assert($('panel').querySelector('.hot-code svg[role=img]'),'phone QR missing');
      if(scene==='autojoin') {
        assert(countCall('join_hotspot')===1 && $('hot-progress').textContent.includes('已请求加入') &&
          !$('panel-title').textContent.includes('已完成'),'missing or premature association');
      } else {
        if(scene==='autoclose') $('panel').close();
        if(scene==='autopause') {
          data.transfers=[records[0]];document.dispatchEvent(new Event('visibilitychange'));await pause();
        }
        if(scene==='autostop') $('hot-join-action').click();
        if(scene==='automanual') {
          Array.from($('panel').querySelectorAll('button')).find(b=>b.textContent.startsWith('改用普通码')).click();
          await pause();
          assert(countCall('hotspot_lan_code')===1,'manual mode missing');
          $('panel').close();await pause();
          assert(!$('auto-phone').disabled && !$('hotspot').disabled,'manual management locked');
          $('auto-phone').click();await pause();
          assert($('panel').open && $('panel-title').textContent.includes('普通码'),'cannot reopen ordinary code');
        }
        if(finishSearch){finishSearch('found');await pause();}
        assert(!countCall('join_hotspot'),'late Wi-Fi switch');
        if(scene==='autowait') assert($('hot-progress').textContent.includes('查找'),'searching state missing');
        if(scene==='autodenied') assert($('hot-progress').textContent.includes('位置'),'missing location fallback');
        if(scene==='autoambiguous') assert($('hot-progress').textContent.includes('安全'),'unsafe network not explained');
      }
      assert(!countCall('send_paths_to_device')&&!countCall('decide_incoming_transfer')&&!countCall('hotspot_password'),'implicit file or key access');
    }
    if (scene.startsWith('hot')) {
      const press = async label => {
        const btn = Array.from($('panel').querySelectorAll('button')).find(b=>b.textContent.startsWith(label));
        if (!btn) throw new Error('missing button '+label);
        btn.click();await pause();
      };
      const count = name => calls.filter(c=>c.name===name).length;
      $('hotspot').click();await pause();
      if (scene === 'hotrestore') {
        assert(!count('generate_qr_pairing') && !count('start_hotspot'),'restarted radio or replaced live code');
        assert($('panel').querySelector('.hot-code'),'missing restored code');
      } else {
        assert(!count('start_hotspot'),'radio started before user action');
        if (scene !== 'hotmenu') {
          const pc = scene !== 'hotphone' && !joining;
          await press(pc?'发送到手机':'从手机接收');
          assert(!count('start_hotspot'),'no confirmation');
          await press(pc?'开启电脑热点':'生成热点码');
          if (scene === 'hotfail') {
            assert($('panel').textContent.includes('手动') || $('panel').textContent.includes('移动热点'),'no recovery');
            assert(!$('show-lan').disabled && !$('cross-panel').hidden,'normal code unavailable after error');
          } else {
            assert(count('start_hotspot')===1 && !count('join_hotspot'),'unexpected association');
            if(!pc) assert(!$('hot-join-action').disabled,'manual joining was never enabled');
            assert($('qr-copy').disabled && $('qr-code').disabled,'stale QR available');
            if (client) {
              assert(!count('answer_hotspot_client') && !document.querySelector('img'),'unsolicited acceptance or HTML');
              assert($('panel-title').textContent.includes('允许设备接入'),'prompt not shown');
              if (scene==='hotgate') return;
              await press(scene==='hotaccept'?'允许本次接入':'拒绝接入');
              assert(count('answer_hotspot_client')===1,'missing or duplicate decision');
              assert(!$('hotspot').disabled && !$('auto-phone').disabled,'decision locked management');
              assert(!count('send_paths_to_device') && !count('decide_incoming_transfer'),'radio granted file access');
            }
            assert($('panel').querySelector('.hot-code svg[role=img]'),'hotspot code missing');
            assert(!count('hotspot_password'),'unsolicited password access');
            await press('显示密码');
            assert($('panel').textContent.includes('DEMO-SYNTHETIC-KEY'),'password not revealed');
            $('panel').close();await pause();
            assert(!$('panel').textContent.includes('DEMO-SYNTHETIC-KEY'),'password survived close');
            $('hotspot').click();await pause();
            if (!pc) {
              await press('连接手机热点');
              assert(!count('join_hotspot'),'joined without final confirmation');
              await press('确认加入');
              assert(count('join_hotspot')===1 && !$('panel-title').textContent.includes('已完成'),'association assumed');
              assert($('hot-progress') && !$('hot-progress').hidden &&
                $('hot-progress').textContent.includes(joining ? joining[1] : '已请求加入'),'missing join status');
              if (scene==='hotjoined') {
                assert($('hot-join-action').disabled && $('hot-join-action').textContent==='已加入手机热点','repeated join enabled');
                assert(!$('hot-instruction').textContent.includes('点下方按钮'),'stale directions');
              }
              if (scene==='hotexpired') {
                await press('重新连接手机热点');
                assert(count('join_hotspot')===1,'retry without confirmation');
                await press('确认加入');
                assert(count('join_hotspot')===2,'no second join request');
              }
            }
            if (scene === 'hotend') {
              await press('改用普通码');
              assert(count('hotspot_lan_code')===1 && !count('stop_hotspot'),'fallback stopped AP');
              await press('结束热点直传');
              assert(!count('stop_hotspot'),'premature stop');
              await press('确认结束');
              assert(count('stop_hotspot')===1 && !$('panel').open && !$('show-lan').disabled && !$('cross-panel').hidden,'LAN not resumed');
            }
            if (scene==='hotaccept'||scene==='hotdeny') assert($('panel').open,'reopening management failed');
            assert(!count('send_paths_to_device'),'sent files before selection');
          }
        }
      }
      assert($('panel').scrollWidth<=$('panel').clientWidth+1,'hotspot panel overflow');
    }
    assert(!document.querySelector('img'),'HTML from filenames');
    if (scene === 'zoom') { $('qr-code').click();await pause();assert($('zoom-time') && $('panel').open,'zoom'); }
    if (scene === 'network') {
      $('qr-code').click();
      await pause();
      assert($('panel').open,'QR zoom should open first');
      data.active_qr_session=null;
      data.qr_network_changed=true;
      document.dispatchEvent(new Event('visibilitychange'));
      await pause();
      assert(!$('panel').open && $('qr-copy').disabled && $('qr-code').disabled,'retired QR is still usable');
      assert($('qr-hint').textContent.includes('重新生成'),'missing network change hint');
      assert(calls.filter(c=>c.name==='generate_qr_pairing').length===1,'unexpected automatic reissue');
      $('qr-refresh').click();await pause();
      assert(!$('qr-copy').disabled && $('qr-code').querySelector('svg path'),'manual refresh did not restore QR');
      $('help').click();await pause();
      assert($('panel').textContent.includes('个人热点'),'missing hotspot help');
      assert($('panel').querySelectorAll('.network-guide li').length===3,'missing hotspot steps');
      assert($('panel').textContent.includes('已连接'),'missing Wi-Fi check');
    }
    if (scene === 'rejoin') {
      const starts = ()=>calls.filter(c=>['resume_transfer','send_paths_to_device'].includes(c.name));
      const trigger = async()=>{
        $('history-tab').click();await pause();
        const btn=$('history-list').querySelector('button.primary');
        assert(btn && btn.textContent==='重新连接','missing reconnect action');
        btn.click();await pause();
        assert(!$('rejoin').hidden && !$('home').hidden,'reconnect help hidden');
        assert($('rejoin-continue').hidden && !starts().length,'same name allowed resume');
      };
      await trigger();
      $('rejoin-later').click();await pause();
      assert($('rejoin').hidden && !starts().length,'dismiss started task');
      await trigger();
      delete data.transfers[0].reconnect_to;
      document.dispatchEvent(new Event('visibilitychange'));await pause();
      assert(!$('rejoin-continue').hidden && !starts().length,'resume must wait for user');
      $('rejoin-continue').click();$('rejoin-continue').click();await pause();
      assert(starts().length===1 && starts()[0].name==='resume_transfer' &&
        starts()[0].args.transferId==='pending' && $('rejoin').hidden,'wrong resume target');
    }
    if (scene === 'reading') {
      $('history-tab').click();await pause();
      const list = $('history-list');
      const transfer = data.transfers[0];
      assert(list.textContent.includes('已读取 25%') && list.querySelector('progress').value===70,'read meter vs receipt');
      transfer.check.read = 350*mib;
      document.dispatchEvent(new Event('visibilitychange'));await pause();
      assert(list.textContent.includes('已读取 50%') && list.querySelector('progress').value===70,'read-only update ignored');
      transfer.status='completed';
      document.dispatchEvent(new Event('visibilitychange'));await pause();
      assert(!list.textContent.includes('已读取'),'stale check text');
      transfer.status='verifying';
      transfer.check={read:920*mib,total:1000*mib};
      transfer.committed_bytes=1000*mib;
      document.dispatchEvent(new Event('visibilitychange'));await pause();
      assert(list.textContent.includes('已读取 92%') && list.querySelector('progress').value===99,'verification presented as complete');
    }
    if (scene === 'history') {
      assert(calls.some(c=>c.name==='get_state' && c.args.compact===true),'home requested full history');
      $('history-tab').click();await pause();
      assert(calls.some(c=>c.name==='get_state' && c.args.compact===false),'no full history on tab switch');
    }
    if (scene === 'discard') {
      assert($('devices').textContent.includes('双通道'),'return link label');
      $('history-tab').click();await pause();
      const trigger = () => $('history-list').querySelector('.action button')?.click();
      trigger();await pause();
      assert($('panel').open && $('panel-body').textContent.includes('临时测试包'),'confirm discard');
      document.querySelector('#panel .dialog-actions button').click();await pause();
      assert(!calls.some(c=>c.name==='discard_transfer'),'unconfirmed discard');
      trigger();await pause();
      document.querySelector('#panel .dialog-actions .danger').click();await pause();
      assert(calls.filter(c=>c.name==='discard_transfer').length===1,'discard command');
      document.dispatchEvent(new Event('visibilitychange'));await pause();
      assert(!$('panel').open && $('history-list').textContent.includes('已取消'),'cleanup result');
      assert(!$('history-list').querySelector('.action button'),'stale cleanup action');
    }
    if (scene === 'settings') $('settings').click();
    if (scene === 'busy') { $('pick-files').click();await pause();$('pick-folders').click() }
    if (scene === 'flow') {
      assert($('devices').children.length===2,'device count');
      $('pick-files').click();await pause();
      assert($('files').children.length===2,'picker');
      $('files').querySelector('button').click();await pause();
      assert($('files').children.length===1,'remove');
      $('devices').querySelector('button').click();await pause();
      const jobs=calls.filter(c=>c.name==='send_paths_to_device');
      assert(jobs.length===1 && jobs[0].args.paths.length===1 && !jobs[0].args.trustLongTerm,'submission');
      assert($('files').hidden,'staged list cleared');
      $('history-tab').click();await pause();
      $('search').value='家人';
      $('search').dispatchEvent(new Event('input'));
      assert($('history-list').querySelectorAll('.receipt').length===1,'search');
      $('search').value='';
      $('search').dispatchEvent(new Event('input'));
      document.querySelector('[data-filter=active]').click();
      assert($('history-list').querySelectorAll('.receipt').length===1,'active filter');
      document.querySelector('[data-filter=all]').click();
      $('history-list').querySelector('.action button').click();await pause();
      assert($('history-list').querySelector('.action button').textContent==='继续','resume button');
      $('history-list').querySelector('.action button').click();await pause();
      assert(calls.some(c=>c.name==='resume_transfer'),'resume command');
      data.pending_incoming_transfers=[receive];
      document.dispatchEvent(new Event('visibilitychange'));await pause();
      assert($('decision').open,'accept modal');
      assert(!calls.some(c=>c.name==='decide_incoming_transfer'),'unsolicited accept');
      document.querySelector('#decision .dialog-actions button').click();await pause();
      assert(!calls.find(c=>c.name==='decide_incoming_transfer')?.args.accept && !$('decision').open,'reject');
      $('home-tab').click();$('settings').click();await pause();
      const mode = document.querySelector('#panel select');
      mode.value='invisible';
      mode.dispatchEvent(new Event('change'));await pause();
      $('panel').close();
      assert($('qr-copy').disabled,'QR was left after hide');
      assert(!document.querySelector('img'),'DOM injection');
    }
    await pause();
    assert(document.body.scrollWidth<=innerWidth,'horizontal overflow');
    for (const row of document.querySelectorAll('.list-row,.setting-row,.heading,.picker-actions')) {
      if(row.scrollWidth>row.clientWidth+1)errors.push('overflow '+row.className);
    }
  }
  document.addEventListener('DOMContentLoaded',()=>{
    run().catch(e=>errors.push('test: '+e.message)).finally(()=>{
      setTimeout(()=>{
        document.body.dataset.testResult = errors.length ? errors.join('|') : 'passed';
        document.title = errors.length ? errors.join('|') : 'passed';
      },20);
    });
  });
})(globalThis);
