// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// A transfer row keeps its action buttons across live progress updates.
(function (root) {
  'use strict';
  const F = root.ZtFormat;
  const U = root.ZtUI;
  const { $, el, group, avatar, invoke, button, onClick, blank, confirm } = U;

  function filtered(tasks,filter,query) {
    const term = query.trim().toLocaleLowerCase();
    return tasks.filter(task =>
      (filter === 'all' || filter === task.direction || filter === 'active' && F.isActive(task)) &&
      (!term || [task.title,task.peer_name].some(value =>
        typeof value === 'string' && value.toLocaleLowerCase().includes(term))));
  }

  function actionsFor(task) {
    if (task.direction === 'receive') {
      if (task.status === 'completed' && task.final_path) return ['open'];
      if (task.can_discard && !F.isActive(task) && !['completed','cancelled','rejected'].includes(task.status)) {
        return ['discard'];
      }
      return [];
    }
    if (task.can_resume) return [task.reconnect_to ? 'reconnect' : 'resume','cancel'];
    if (F.isActive(task) && task.status !== 'verifying') return ['pause','cancel'];
    return [];
  }

  function description(task) {
    const out = [];
    const incoming = task.direction === 'receive';
    const active = F.isActive(task);
    const done = task.status === 'completed';
    const size = task.total_bytes || 0;
    const count = task.committed_bytes || 0;
    if (task.peer_name) out.push((incoming ? '来自 ' : '发往 ') + task.peer_name);
    if (done || size || task.status === 'in_progress') {
      out.push((!done && size ? F.formatBytes(count) + ' / ' : '') + F.formatBytes(size));
    }
    if (task.total_files > 0) {
      out.push(done ? task.total_files + ' 项' : '已确认 ' + task.files_done + ' / ' + task.total_files + ' 项');
    }
    if (task.status === 'saving_files' && task.group_files > 0) {
      out.push('本批写入 ' + task.group_written + ' / ' + task.group_files + ' 项');
    }
    const check = task.check;
    if (incoming && ['checking_resume','verifying'].includes(task.status) && check &&
        Number.isSafeInteger(check.total) && check.total > 0 &&
        Number.isSafeInteger(check.read) && check.read >= 0 && check.read <= check.total) {
      if (check.read === check.total) {
        out.push(task.status === 'checking_resume' ? '已读完，正在确认可复用内容' : '已读完，正在确认校验结果');
      } else {
        const percent = Math.min(99,Math.floor(check.read * 100 / check.total));
        out.push('已读取 ' + percent + '% · ' + F.formatBytes(check.read) + ' / ' + F.formatBytes(check.total));
      }
    }
    if (task.status === 'in_progress' && task.bytes_per_sec > 0) {
      out.push(F.formatBytes(task.bytes_per_sec) + '/s');
      out.push(F.formatEta(size-count,task.bytes_per_sec));
    }
    if (task.resumed_bytes > 0 && (done || active)) out.push('续传复用 ' + F.formatBytes(task.resumed_bytes));
    if (done && task.compression_saved_bytes > 0) out.push('压缩节省 ' + F.formatBytes(task.compression_saved_bytes));
    if (!active) out.push(F.shortTime(task.updated_at));
    return out.filter(Boolean);
  }

  function mount(refresh) {
    let query = '', filter = 'all', visible = 35, historyOpen = false;
    let current = [];
    let rejoining;
    const rejoin = $('rejoin');
    const proceed = $('rejoin-continue');

    // Re-select the live task by id after each poll. Pairing, dismissing
    // the banner or changing tabs must never enqueue a file.
    function reconnectTask() {
      return rejoining && current.find(t => t.direction === 'upload' &&
        t.transfer_id === rejoining && t.can_resume);
    }
    function renderReconnect() {
      const task = reconnectTask();
      rejoin.hidden = !task;
      if (!task) {
        rejoining = undefined;
        return;
      }
      const name = U.clean(task.title || '未完成的发送');
      const ready = !task.reconnect_to;
      const title = (ready ? '已重新配对 · ' : '重新连接 · ') + name;
      if ($('rejoin-name').textContent !== title) {
        $('rejoin-name').textContent = title;
        $('rejoin-name').title = name;
      }
      const hint = ready ? '只继续这条记录，待发送列表保持不变。' :
        '用原来的手机扫码。若不在同一网络，先点「热点直传」。配对后在这里继续。';
      if ($('rejoin-hint').textContent !== hint) $('rejoin-hint').textContent = hint;
      proceed.hidden = !ready;
    }
    onClick($('rejoin-later'),()=>{
      rejoining = undefined;
      renderReconnect();
    });
    onClick(proceed,async()=>{
      const task = reconnectTask();
      if (!task || task.reconnect_to) return;
      await invoke('resume_transfer',{transferId:task.transfer_id});
      if (rejoining === task.transfer_id) {
        rejoining = undefined;
        renderReconnect();
      }
      refresh();
    });
    const cache = new WeakMap();
    function transferButton(action,task) {
      const transferId = task.transfer_id;
      const labels = { open:'打开文件夹', resume:'继续', reconnect:'重新连接', pause:'暂停', cancel:'取消', discard:'丢弃' };
      const run = async () => {
        const args = action === 'discard' ? {transferId, isFolder: !!task.is_folder} : {transferId};
        await invoke(action === 'open' ? 'open_received_folder' : action + '_transfer',args);
        refresh();
      };
      const handle = () => {
        if (action === 'reconnect') {
          rejoining = transferId;
          setPage(false);
          if (!$('qr-code').disabled) $('qr-code').focus({preventScroll:true});
          return;
        }
        if (action === 'cancel') {
          confirm('取消发送？','将从发送队列移除「' + U.clean(task.title) + '」。原文件保留，接收方已经保存的文件不受影响。','取消发送',run);
        } else if (action === 'discard') {
          confirm('丢弃未完成的接收？','将删除「' + U.clean(task.title) + '」的临时数据，之后无法继续此任务。已保存的文件会保留。','确认丢弃',run);
        } else return run();
      };
      return button(labels[action],['resume','reconnect'].includes(action) ? 'compact primary' :
        (action === 'pause' ? 'compact' : 'text'),handle,action === 'open' ? 'folder' : '');
    }
    function createRow(task) {
      const incoming = task.direction === 'receive';
      const title = el('strong','ellipsis');
      const status = el('span','tag');
      const metrics = group('caption detail');
      const message = el('div','error');
      const progress = el('progress');
      progress.max = 100;
      progress.setAttribute('aria-label','传输进度');
      const actions = group('row action');
      const row = group('list-row receipt',avatar(incoming ? 'down' : 'up',incoming ? 'receive' : ''),
        group('grow',group('row',title,status),metrics,progress,message),actions);
      let previousActions = '', previousDetail = '';
      function update(item) {
        const done = item.status === 'completed';
        const showBar = item.total_bytes > 0 && !done && !['cancelled','rejected'].includes(item.status) &&
            (item.can_resume || item.status === 'in_progress' || item.status === 'verifying' || item.committed_bytes);
        const percent = F.progressPercent(item.committed_bytes,item.total_bytes,item.status);
        const titleText = U.clean(item.title || (incoming ? '收到的文件' : '发送的文件'));
        title.textContent = titleText;
        title.title = titleText;
        row.title = U.clean(item.final_path || '');
        status.textContent = F.describeStatus(item.status) + (showBar && item.status === 'in_progress' ? ' ' + percent + '%' : '');
        status.className = 'tag ' + (done ? 'done' : F.isActive(item) ? '' : 'attention');
        const detail = description(item);
        if (JSON.stringify(detail) !== previousDetail) {
          previousDetail = JSON.stringify(detail);
          metrics.replaceChildren(...detail.map(part => el('span','ellipsis',part)));
        }
        progress.hidden = !showBar;
        if (showBar && progress.value !== percent) progress.value = percent;
        const problem = !item.reconnect_to && item.last_error && !done && item.status !== 'cancelled';
        message.textContent = problem ? F.errorText(U.clean(item.last_error)) : '';
        if (item.status === 'paused_cancelled' && incoming) message.textContent = '';
        if (item.reconnect_to) message.textContent = '请用原来的手机重新扫码配对，再继续这条任务';
        const buttons = actionsFor(item);
        if (previousActions !== buttons.join(',')) {
          actions.replaceChildren(...buttons.map(action=>transferButton(action,item)));
          previousActions = buttons.join(',');
        }
        actions.hidden = !buttons.length;
      }
      return {row,update};
    }
    function draw(parent,items,emptyLabel) {
      const old = cache.get(parent) || new Map();
      const next = new Map();
      if (!items.length) {
        if (parent.dataset.empty !== emptyLabel) parent.replaceChildren(blank('history',emptyLabel));
        parent.dataset.empty = emptyLabel;
        cache.delete(parent);
        return;
      }
      if (parent.dataset.empty) {
        parent.replaceChildren();
        delete parent.dataset.empty;
      }
      for (const item of items) {
        const id = item.direction + (item.is_folder ? '-folder-' : '-file-') + item.transfer_id;
        const view = old.get(id) || createRow(item);
        view.update(item);
        next.set(id,view);
      }
      for (const [id,view] of old) if (!next.has(id)) view.row.remove();
      let index = 0;
      for (const view of next.values()) {
        if (parent.children[index] !== view.row) parent.insertBefore(view.row,parent.children[index] || null);
        index++;
      }
      cache.set(parent,next);
    }
    function render(tasks = current) {
      current = tasks;
      renderReconnect();
      const count = tasks.filter(F.isActive).length;
      $('active-count').textContent = count > 99 ? '99+' : String(count);
      $('active-count').hidden = !count;
      if (!historyOpen) {
        $('recent-heading').textContent = count ? '正在传输 · ' + count : '最近传输';
        draw($('recent-list'),count ? tasks.filter(F.isActive).slice(0,3) : tasks.slice(0,3),'还没有传输记录');
        return;
      }
      const matches = filtered(tasks,filter,query);
      draw($('history-list'),matches.slice(0,visible),query || filter !== 'all' ? '没有匹配的记录' : '还没有传输记录');
      $('more-history').hidden = visible >= matches.length;
      $('clear-history').disabled = !tasks.some(item=>!item.can_resume && !item.can_discard &&
        ['completed','cancelled','failed','rejected','source_changed'].includes(item.status));
    }
    function setPage(value) {
      const changed = historyOpen !== value;
      historyOpen = value;
      $('history').hidden = !value;
      $('home').hidden = value;
      $(value ? 'history-tab' : 'home-tab').setAttribute('aria-current','page');
      $(value ? 'home-tab' : 'history-tab').removeAttribute('aria-current');
      render();
      if (changed) refresh();
      window.scrollTo(0,0);
    }
    onClick($('history-tab'),()=>setPage(true));
    onClick($('view-history'),()=>setPage(true));
    onClick($('home-tab'),()=>setPage(false));
    onClick($('more-history'),()=>{visible+=35;render()});
    for (const item of $('filters').querySelectorAll('button')) onClick(item,()=> {
      filter = item.dataset.filter;
      for (const btn of $('filters').children) btn.setAttribute('aria-pressed',String(btn === item));
      visible = 35;
      render();
    });
    $('search').addEventListener('input',event=>{query=event.target.value;visible=35;render()});
    onClick($('clear-history'),()=>confirm('清除已结束的记录？',
      '清除这台电脑的已结束记录。保留原文件、收到的文件，以及可以继续的任务。','清除记录',
      async () => {await invoke('clear_history');refresh()}));
    return {render,setPage};
  }
  if (typeof module !== 'undefined' && module.exports) module.exports = {filtered,actionsFor,description};
  else root.ZtTransfers = {mount};
})(globalThis);
