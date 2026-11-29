// SPDX-License-Identifier: MIT OR Apache-2.0
// Settings (SPEC §9.1): sites, tracking snippet, users, API tokens and
// account security.

import { href } from '../api.js';
import { h, mount } from '../dom.js';
import { path } from '../state.js';
import { renderAccount } from './settings/account.js';
import { renderEdit, renderList, renderNew } from './settings/sites.js';
import { renderSnippet } from './settings/snippet.js';
import { renderTokens } from './settings/tokens.js';
import { renderUsers } from './settings/users.js';

const SECTIONS = [
  ['/settings/sites', 'Sites'],
  ['/settings/snippet', 'Tracking snippet'],
  ['/settings/users', 'Users', (ctx) => ctx.me.user.role === 'owner'],
  ['/settings/tokens', 'API tokens'],
  ['/settings/account', 'Account'],
];

function nav(ctx, current) {
  return h('nav', { 'aria-label': 'Settings' },
    SECTIONS.filter(([, , show]) => !show || show(ctx)).map(([p, label]) =>
      h('a', {
        href: href(p),
        'data-route': p,
        'aria-current': current === p || current.startsWith(`${p}/`) ? 'page' : null,
        text: label,
      })));
}

/** Pick the page for a settings path. */
function page(ctx, p, rerender) {
  if (p === '/settings' || p === '/settings/' || p === '/settings/sites') return renderList(ctx);
  if (p === '/settings/sites/new') return renderNew(ctx);
  const site = p.match(/^\/settings\/sites\/([^/]+)$/);
  if (site) return renderEdit(ctx, decodeURIComponent(site[1]), rerender);
  if (p === '/settings/snippet') return renderSnippet(ctx);
  if (p === '/settings/users') return renderUsers(ctx, rerender);
  if (p === '/settings/tokens') return renderTokens(ctx, rerender);
  if (p === '/settings/account') return renderAccount(ctx, rerender);
  return null;
}

export async function render(main, ctx) {
  let p = path();
  if (p === '/settings' || p === '/settings/') p = '/settings/sites';
  const content = h('div', { class: 'settings-content' });
  mount(main, h('div', { class: 'settings' }, nav(ctx, p), content));

  let seq = 0;
  /** Render the page; `focus` moves focus to its heading (navigation). */
  const draw = async (focus) => {
    const mine = ++seq;
    let nodes;
    try {
      nodes = await page(ctx, path(), () => draw(false));
    } catch (e) {
      nodes = [h('h1', { tabindex: '-1', text: 'Settings' }), h('p', { class: 'error-text', role: 'alert', text: `Couldn't load this page: ${e.message}` })];
    }
    if (mine !== seq) return; // a newer render started
    if (!nodes) {
      nodes = [h('h1', { tabindex: '-1', text: 'Not found' }), h('p', {}, 'There is no such settings page. ',
        h('a', { href: href('/settings/sites'), 'data-route': '/settings/sites', text: 'Go to sites' }))];
    }
    mount(content, h('div', { class: 'stack' }, nodes));
    if (focus) {
      const h1 = content.querySelector('h1');
      if (h1) h1.focus({ preventScroll: true });
    }
  };
  await draw(true);
  return { update: () => draw(false) };
}
