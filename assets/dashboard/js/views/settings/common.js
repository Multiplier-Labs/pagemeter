// SPDX-License-Identifier: MIT OR Apache-2.0
// Helpers shared by the settings pages.

import { href } from '../../api.js';
import { copy, h, uid } from '../../dom.js';

/** The page heading (the settings router focuses it after navigation). */
export function title(text, intro) {
  return [h('h1', { tabindex: '-1', text }), intro ? h('p', { class: 'muted', text: intro }) : null];
}

/** A link handled by the client-side router. */
export function link(path, text, attrs = {}) {
  return h('a', { href: href(path), 'data-route': path, ...attrs, text });
}

/** An area for a form's error message, announced when it changes. */
export function errorArea() {
  return h('div', { class: 'form-error', role: 'alert', id: uid('err') });
}

/** Run an async action from a form: disable its buttons, show errors. */
export async function busy(form, errEl, action) {
  const buttons = [...form.querySelectorAll('button')];
  buttons.forEach((b) => { b.disabled = true; });
  if (errEl) errEl.textContent = '';
  try {
    return await action();
  } catch (e) {
    if (errEl) errEl.textContent = e.message || 'Something went wrong';
    return undefined;
  } finally {
    buttons.forEach((b) => { b.disabled = false; });
  }
}

/** Non-empty trimmed lines of a textarea value. */
export function lines(text) {
  return text.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
}

export function section(heading, ...children) {
  const id = uid('sec');
  return h('section', { class: 'card card-pad section', 'aria-labelledby': id },
    h('h2', { id, text: heading }), children);
}

/** A labelled checkbox. */
export function checkbox(label, checked, hint) {
  const input = h('input', { type: 'checkbox', id: uid('cb'), checked });
  const hintEl = hint ? h('div', { class: 'hint', id: `${input.id}-hint`, text: hint }) : null;
  if (hintEl) input.setAttribute('aria-describedby', hintEl.id);
  const wrap = h('div', { class: 'field' },
    h('label', { class: 'check', for: input.id }, input, h('span', { text: label })), hintEl);
  return { wrap, input };
}

/** A group of checkboxes (sites, scopes) with a legend. */
export function checkGroup(legend, options, selected = []) {
  const inputs = options.map(([value, label]) => {
    const input = h('input', { type: 'checkbox', id: uid('cg'), value, checked: selected.includes(value) });
    return { value, input, el: h('label', { class: 'check', for: input.id }, input, h('span', { text: label })) };
  });
  const fieldset = h('fieldset', { class: 'field fieldset' },
    h('legend', { text: legend }), inputs.map((i) => i.el));
  return {
    el: fieldset,
    inputs,
    values: () => inputs.filter((i) => i.input.checked).map((i) => i.value),
  };
}

/** Whether the signed-in user can manage sites (create; edit granted ones). */
export function canManage(ctx) {
  const role = ctx.me && ctx.me.user.role;
  return role === 'owner' || role === 'admin';
}

/** A read-only value with a copy button; `label` names it ("link"). */
export function copyable(value, label) {
  const id = uid('cp');
  return h('div', { class: 'copy-row' },
    h('code', { class: 'snippet', id, text: value }),
    h('button', {
      class: 'btn small', type: 'button', 'aria-describedby': id,
      onclick: () => copy(value, `${label[0].toUpperCase()}${label.slice(1)} copied`),
    }, `Copy ${label}`));
}
