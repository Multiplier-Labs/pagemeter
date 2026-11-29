// SPDX-License-Identifier: MIT OR Apache-2.0
// Settings › API tokens (SPEC §10, §11).

import { api } from '../../api.js';
import { confirmDialog, dialog, field, h, toast } from '../../dom.js';
import { datetime } from '../../format.js';
import { busy, checkbox, checkGroup, copyable, errorArea, section, title } from './common.js';

const SCOPES = [
  ['read', 'Read — statistics API and MCP'],
  ['count', 'Count — server-side events'],
  ['admin', 'Admin — manage sites and tokens'],
];

function showSecret(token) {
  const done = h('button', { class: 'btn primary', type: 'button', text: 'I\'ve copied it' });
  const dlg = dialog(`Token ${token.name}`, { footer: [done] });
  done.addEventListener('click', () => dlg.close());
  dlg.body.append(
    h('p', { class: 'notice warn', role: 'note', text: 'Copy the token now: it isn\'t shown again. Anyone with it can use the access it grants.' }),
    copyable(token.token, 'token'),
    h('p', { class: 'muted small' }, 'Send it as ', h('code', { text: 'Authorization: Bearer <token>' }), '.'));
  done.focus();
}

function createForm(ctx, rerender) {
  const viewer = ctx.me.user.role === 'viewer';
  const name = h('input', { type: 'text', required: true, maxlength: 100, autocomplete: 'off' });
  const scopes = checkGroup('Scopes', viewer ? SCOPES.slice(0, 1) : SCOPES, ['read']);
  const all = checkbox('All sites (including future ones)', false);
  const sites = checkGroup('Sites', ctx.sites.map((s) => [s.code, s.name]), ctx.site ? [ctx.site.code] : []);
  all.input.addEventListener('change', () => { sites.el.hidden = all.input.checked; });
  const expires = h('input', { type: 'date' });
  const err = errorArea();
  const form = h('form', { novalidate: true },
    field('Name', name, 'What uses it, e.g. "Backend" or "AI assistant".'),
    scopes.el,
    all.wrap,
    sites.el,
    field('Expires (optional)', expires, 'Leave empty for no expiry.'),
    err,
    h('button', { class: 'btn primary', type: 'submit', text: 'Create token' }));
  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    let expiresAt = null;
    if (expires.value) {
      const [y, m, d] = expires.value.split('-').map(Number);
      expiresAt = Math.floor(new Date(y, m - 1, d, 23, 59, 59).getTime() / 1000);
    }
    const token = await busy(form, err, () => api('/tokens', {
      method: 'POST',
      body: {
        name: name.value.trim(),
        scopes: scopes.values(),
        all_sites: all.input.checked,
        sites: all.input.checked ? [] : sites.values(),
        expires_at: expiresAt,
      },
    }));
    if (token) {
      showSecret(token);
      rerender();
    }
  });
  return form;
}

function tokensTable(tokens, rerender) {
  if (!tokens.length) return h('p', { class: 'muted', text: 'No tokens yet.' });
  return h('div', { class: 'table-scroll', tabindex: '0', role: 'region', 'aria-label': 'Scrollable table' },
    h('table', { class: 'data' },
      h('caption', { class: 'sr-only', text: 'API tokens' }),
      h('thead', {}, h('tr', {}, ['Name', 'Token', 'Scopes', 'Sites', 'Created', 'Expires', 'Last used', ''].map((t) => h('th', { scope: 'col', text: t })))),
      h('tbody', {}, tokens.map((t) => h('tr', {},
        h('td', { text: t.name }),
        h('td', {}, h('code', { text: `pm_${t.prefix}…` })),
        h('td', { text: t.scopes.join(', ') }),
        h('td', { text: t.all_sites ? 'All sites' : t.sites.join(', ') }),
        h('td', { text: datetime(t.created_at) }),
        h('td', { text: t.expires_at ? datetime(t.expires_at) : 'Never' }),
        h('td', { text: t.last_used_at ? datetime(t.last_used_at) : 'Never' }),
        h('td', {}, h('button', {
          class: 'btn small danger', type: 'button', 'aria-label': `Revoke ${t.name}`,
          onclick: async () => {
            if (await confirmDialog(`Revoke ${t.name}?`, 'Anything using this token stops working at once.', 'Revoke token', true)) {
              try { await api(`/tokens/${t.id}`, { method: 'DELETE' }); toast('Token revoked'); rerender(); } catch (e) { toast(e.message); }
            }
          },
        }, 'Revoke')))))));
}

export async function renderTokens(ctx, rerender) {
  const tokens = await api('/tokens');
  return [
    title('API tokens', 'Tokens let scripts, backends and AI assistants use the API. A token never has more access than you.'),
    section('Create a token', createForm(ctx, rerender)),
    section('Your tokens', tokensTable(tokens, rerender)),
  ];
}
