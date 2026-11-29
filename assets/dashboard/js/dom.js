// SPDX-License-Identifier: MIT OR Apache-2.0
// DOM helpers. Text always goes in through textContent: values that come
// from visitors (paths, titles, referrers, event names, campaigns) are never
// parsed as HTML (SPEC §9.3).

const SVG_NS = 'http://www.w3.org/2000/svg';

function apply(el, attrs) {
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === undefined || v === null || v === false) continue;
    if (k === 'text') el.textContent = String(v);
    else if (k === 'class') el.setAttribute('class', Array.isArray(v) ? v.filter(Boolean).join(' ') : v);
    else if (k === 'style') Object.assign(el.style, v); // CSSOM: allowed by the CSP
    else if (k === 'dataset') Object.assign(el.dataset, v);
    else if (k.startsWith('on') && typeof v === 'function') el.addEventListener(k.slice(2), v);
    else if (k === 'value' && 'value' in el) el.value = v;
    else if (k === 'checked' || k === 'disabled' || k === 'selected' || k === 'open') el[k] = !!v;
    else el.setAttribute(k, v === true ? '' : String(v));
  }
}

function append(el, children) {
  for (const c of children.flat(Infinity)) {
    if (c === null || c === undefined || c === false) continue;
    el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
}

/** h('div', {class: 'x', onclick: f}, 'text', child, [more]) */
export function h(tag, attrs, ...children) {
  const el = document.createElement(tag);
  apply(el, attrs);
  append(el, children);
  return el;
}

/** The same for SVG elements. */
export function s(tag, attrs, ...children) {
  const el = document.createElementNS(SVG_NS, tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === undefined || v === null || v === false) continue;
    if (k === 'text') el.textContent = String(v);
    else if (k.startsWith('on') && typeof v === 'function') el.addEventListener(k.slice(2), v);
    else el.setAttribute(k, String(v));
  }
  append(el, children);
  return el;
}

export function clear(el) {
  while (el.firstChild) el.removeChild(el.firstChild);
  return el;
}

export function mount(el, ...children) {
  clear(el);
  append(el, children);
  return el;
}

let idSeq = 0;
/** A unique id for label/aria wiring. */
export function uid(prefix = 'pm') {
  idSeq += 1;
  return `${prefix}-${idSeq}`;
}

/** A labelled form field. `input` is an element; returns the wrapper. */
export function field(label, input, hint) {
  if (!input.id) input.id = uid('f');
  const hintEl = hint ? h('div', { class: 'hint', id: `${input.id}-hint`, text: hint }) : null;
  if (hintEl) input.setAttribute('aria-describedby', hintEl.id);
  return h('div', { class: 'field' }, h('label', { for: input.id, text: label }), input, hintEl);
}

let toastTimer;
/** A short message announced to screen readers. */
export function toast(message) {
  let el = document.getElementById('pm-toast');
  if (!el) {
    el = h('div', { id: 'pm-toast', class: 'toast', role: 'status', 'aria-live': 'polite' });
    document.body.append(el);
  }
  el.textContent = message;
  el.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { el.hidden = true; }, 3000);
}

/** Copy text to the clipboard, with a toast. */
export async function copy(text, what = 'Copied') {
  try {
    await navigator.clipboard.writeText(text);
    toast(`${what} to the clipboard`);
  } catch (e) {
    toast('Copying failed; select the text and copy it');
  }
}

/** A modal dialog. Returns {dialog, body, close}. Focus returns to the
 *  opener when it closes. */
export function dialog(title, { footer, onclose, wide } = {}) {
  const opener = document.activeElement;
  const titleId = uid('dlg');
  const body = h('div', { class: 'dialog-body' });
  const closeBtn = h('button', { class: 'btn ghost small', type: 'button', 'aria-label': 'Close', text: '✕' });
  const d = h('dialog', { 'aria-labelledby': titleId, class: wide ? 'wide' : null },
    h('div', { class: 'dialog-head' }, h('h2', { id: titleId, text: title }), closeBtn),
    body,
    footer ? h('div', { class: 'dialog-foot' }, footer) : null);
  const close = () => d.close();
  closeBtn.addEventListener('click', close);
  d.addEventListener('close', () => {
    d.remove();
    if (onclose) onclose();
    if (opener && opener.focus) opener.focus();
  });
  document.body.append(d);
  d.showModal();
  return { dialog: d, body, close };
}

/** Ask for confirmation; resolves true or false. */
export function confirmDialog(title, message, action = 'Confirm', danger = false) {
  return new Promise((resolve) => {
    let result = false;
    const ok = h('button', { class: ['btn', danger ? 'danger' : 'primary'], type: 'button', text: action });
    const cancel = h('button', { class: 'btn', type: 'button', text: 'Cancel' });
    const dlg = dialog(title, { footer: [cancel, ok], onclose: () => resolve(result) });
    dlg.body.append(h('p', { text: message }));
    ok.addEventListener('click', () => { result = true; dlg.close(); });
    cancel.addEventListener('click', () => dlg.close());
    cancel.focus();
  });
}
