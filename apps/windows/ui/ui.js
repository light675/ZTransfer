// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

// Small DOM helpers. All text from peers, paths and errors is rendered as text.
(function(root) {
  'use strict';
  const $ = id => document.getElementById(id);
  const F = root.ZtFormat;
  const ns = 'http://www.w3.org/2000/svg';
  const clean = value => String(value ?? '').replace(/[\u0000-\u0008\u000b-\u001f\u007f\u202a-\u202e\u2066-\u2069]/gu, '�');
  function el(tag, className = '', label) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (label !== undefined) node.textContent = clean(label);
    return node;
  }
  function group(className, ...children) {
    const node = el('div', className);
    node.append(...children);
    return node;
  }
  function icon(name) {
    const svg = document.createElementNS(ns, 'svg');
    const use = document.createElementNS(ns, 'use');
    svg.setAttribute('aria-hidden', 'true');
    use.setAttribute('href', '#i-' + name);
    svg.append(use);
    return svg;
  }
  function avatar(name, tone = '') {
    const circle = el('span', 'circle ' + tone);
    circle.append(icon(name));
    return circle;
  }
  function checked(label, preset = false) {
    const box = el('input');
    box.type = 'checkbox';
    box.checked = preset;
    const row = el('label', 'check');
    row.append(box, el('span', '', label));
    return { box, row };
  }
  function note(label, detail = '') {
    const node = el('div', 'grow');
    node.append(el('strong', '', label));
    if (detail) node.append(el('p', '', detail));
    return node;
  }
  const invoke = (name,args = {}) => {
    const bridge = root.__TAURI__?.core;
    if (!bridge?.invoke) return Promise.reject('未连接到桌面服务，请从 ZTransfer 客户端打开');
    return bridge.invoke(name,args);
  };
  let toastTimer;
  function toast(message, trouble = false) {
    const modal = document.querySelector('#decision[open]') || document.querySelector('#panel[open]');
    if (modal) {
      let target = modal.querySelector('.error');
      if (!target) {
        target = el('div', 'error');
        target.setAttribute('role','status');
        $('panel-body').append(target);
      }
      target.style.color = trouble ? 'var(--bad)' : 'var(--ok)';
      target.textContent = clean(message);
      return;
    }
    const target = $('toast');
    target.textContent = clean(message);
    target.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {target.hidden = true}, trouble ? 4900 : 2700);
  }
  function handle(error) {
    toast(F.errorText(error),true);
  }
  function onClick(node, fn) {
    node.addEventListener('click',async event => {
      if (node.dataset.busy) return;
      try {
        const pending = fn(event);
        if (pending && typeof pending.then === 'function') {
          node.dataset.busy = 'true';
          node.setAttribute('aria-busy','true');
          await pending;
        }
      } catch(error) {
        handle(error);
      } finally {
        delete node.dataset.busy;
        node.removeAttribute('aria-busy');
      }
    });
    return node;
  }
  function button(text, style, action, pictogram) {
    const node = el('button',style,text);
    node.type = 'button';
    if (pictogram) node.prepend(icon(pictogram));
    return onClick(node,action);
  }
  function iconButton(label, pictogram, action) {
    const node = button('', 'icon-btn',action,pictogram);
    node.setAttribute('aria-label',clean(label));
    node.title = clean(label);
    return node;
  }
  function blank(iconName, title, text = '') {
    return group('blank',avatar(iconName, 'muted'),note(title,text));
  }
  function panel(title,...children) {
    $('panel-title').textContent = title;
    $('panel-body').replaceChildren(...children);
    if (!$('panel').open) $('panel').showModal();
  }
  function confirm(title,description,actionLabel,action) {
    const buttons = group('dialog-actions',
      button('返回','',()=>$('panel').close()),
      button(actionLabel,'danger',async () => {
        await action();
        $('panel').close();
      }));
    panel(title,el('p','',description),buttons);
  }
  // Accept only the numeric grid emitted by the bundled Rust renderer.
  // Construct a new, inert SVG. No raw markup or URL is attached to the DOM.
  function qrGrid(source) {
    if (typeof source !== 'string' || source.length > 390000) return null;
    const bounds = source.match(/viewBox="0 0 ([1-9]\d{1,2}) \1"/);
    const black = source.match(/<path d="([M0-9,hv\-z]+)"/);
    if (!bounds || !black) return null;
    const n = Number(bounds[1]);
    const data = black[1];
    if (n < 29 || n > 185 || (n - 29) % 4 || !data.startsWith('M')) return null;
    const cells = data.slice(1).split('M');
    if (cells.length > n * n || !cells.every(cell => {
      const xy = cell.match(/^(\d{1,3}),(\d{1,3})h1v1h-1z$/);
      return xy && +xy[1] >= 4 && +xy[2] >= 4 && +xy[1] < n-4 && +xy[2] < n-4;
    })) return null;
    return { n, data };
  }
  function qrGraphic(source) {
    const grid = qrGrid(source);
    if (!grid) return null;
    const svg = document.createElementNS(ns,'svg');
    const path = document.createElementNS(ns,'path');
    svg.setAttribute('viewBox', '0 0 ' + grid.n + ' ' + grid.n);
    svg.setAttribute('shape-rendering','crispEdges');
    svg.setAttribute('role','img');
    svg.setAttribute('aria-label','一次性配对二维码');
    path.setAttribute('fill','#000');
    path.setAttribute('d',grid.data);
    svg.append(path);
    return svg;
  }
  if (typeof module !== 'undefined' && module.exports) module.exports = {qrGrid,clean};
  else root.ZtUI = { $,clean,el,group,icon,avatar,checked,note,invoke,toast,handle,onClick,button,
    iconButton,blank,panel,confirm,qrGraphic };
})(globalThis);
