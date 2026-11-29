// SPDX-License-Identifier: MIT OR Apache-2.0
// The dashboard: routing, session, header. Views are modules loaded on
// demand; each exports `render(root, ctx)` and may return a cleanup function.

import { api, base, href, onUnauthorized, setCsrf } from './api.js';
import { h, mount } from './dom.js';
import { number } from './format.js';
import * as state from './state.js';

const app = document.getElementById('app');
const ctx = {
  me: null,
  sites: [],
  site: null,
  instance: null,
  /** Reload the site list (after settings change it). */
  async refreshSites() {
    ctx.sites = await api('/sites');
    pickSite();
  },
  signOut,
  /** Re-render the current route. */
  rerender: () => route(),
};
let cleanup = null;
let livePoll = null;
/** The rendered page: path, site and the view's handle. A view's render()
 *  may return a cleanup function, or {cleanup, update} to handle query
 *  changes on the same page without re-rendering. */
let current = { path: null, site: null, update: null };

/** Each route() call; a render that finishes after a newer one started is
 *  stale (its page was replaced while it loaded). */
let generation = 0;

function cleanupOf(handle) {
  return typeof handle === 'function' ? handle : (handle && handle.cleanup) || null;
}

/** Take over a finished render, or throw it away if a newer route() began
 *  meanwhile (its timers and observers stopped, its update() never used). */
function adopt(handle, p, gen) {
  if (gen !== generation) {
    const c = cleanupOf(handle);
    if (c) { try { c(); } catch (e) { /* ignore */ } }
    return;
  }
  current = { path: p, site: ctx.site && ctx.site.code, update: handle && handle.update ? handle.update : null };
  cleanup = cleanupOf(handle);
}

// Theme ------------------------------------------------------------------

const THEMES = ['auto', 'light', 'dark'];
function currentTheme() {
  try { return localStorage.getItem('pm-theme') || 'auto'; } catch (e) { return 'auto'; }
}
function setTheme(t) {
  try { localStorage.setItem('pm-theme', t); } catch (e) { /* private mode */ }
  if (t === 'auto') delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = t;
}
export function themeButton() {
  const label = (t) => ({ auto: 'Auto', light: 'Light', dark: 'Dark' }[t]);
  const btn = h('button', { class: 'btn ghost', type: 'button' });
  const paint = () => {
    const t = currentTheme();
    btn.textContent = `◐ ${label(t)}`;
    btn.setAttribute('aria-label', `Theme: ${label(t)}. Change theme`);
  };
  btn.addEventListener('click', () => {
    const t = THEMES[(THEMES.indexOf(currentTheme()) + 1) % THEMES.length];
    setTheme(t);
    paint();
  });
  paint();
  return btn;
}

// Session -----------------------------------------------------------------

async function signOut() {
  try { await api('/auth/logout', { method: 'POST' }); } catch (e) { /* already gone */ }
  clearInterval(livePoll);
  ctx.me = null;
  setCsrf('');
  state.go('/login');
}

onUnauthorized(() => {
  if (ctx.me) {
    ctx.me = null;
    state.go(`/login?next=${encodeURIComponent(state.path() + location.search)}`, { replace: true });
  }
});

function pickSite() {
  const code = state.params().get('site');
  ctx.site = ctx.sites.find((s) => s.code === code) || ctx.sites[0] || null;
}

/** A dashboard path that keeps the current site selected. */
export function siteHref(path) {
  return ctx.site ? `${path}${path.includes('?') ? '&' : '?'}site=${encodeURIComponent(ctx.site.code)}` : path;
}

// Header ------------------------------------------------------------------

function header(active) {
  const nav = h('nav', { class: 'nav', 'aria-label': 'Main' },
    [['/', 'Overview'], ['/live', 'Live'], ['/settings', 'Settings']].map(([p, label]) => {
      const to = p === '/settings' ? p : siteHref(p);
      return h('a', { href: href(to), 'data-route': to, 'aria-current': active === p ? 'page' : null, text: label });
    }));
  const online = h('a', { class: 'pill', href: href(siteHref('/live')), 'data-route': siteHref('/live') },
    h('span', { class: 'dot idle', 'aria-hidden': 'true' }), h('span', { text: '– online' }));
  const refreshOnline = async () => {
    if (!ctx.site) return;
    try {
      const r = await api(`/sites/${encodeURIComponent(ctx.site.code)}/realtime`, { params: { feed: 0 } });
      const n = r.realtime.live_visitors;
      online.lastChild.textContent = `${number(n)} online`;
      online.firstChild.classList.toggle('idle', n === 0);
      online.setAttribute('aria-label', `${number(n)} online: open the live view`);
    } catch (e) { /* ignore */ }
  };
  clearInterval(livePoll);
  if (ctx.site) {
    refreshOnline();
    livePoll = setInterval(refreshOnline, 30000);
  }

  const switcher = ctx.sites.length > 1
    ? h('select', {
      'aria-label': 'Site',
      onchange: (e) => state.update({ site: e.target.value }),
    }, ctx.sites.map((s) => h('option', { value: s.code, selected: ctx.site && s.code === ctx.site.code, text: s.name })))
    : null;

  return h('header', { class: 'topbar' },
    h('div', { class: 'wrap' },
      h('a', { class: 'brand', href: href(siteHref('/')), 'data-route': siteHref('/') },
        h('img', { src: `${base}/assets/brand/logo.svg`, alt: '' }), 'Pagemeter'),
      nav,
      h('div', { class: 'actions' },
        switcher,
        ctx.site ? online : null,
        themeButton(),
        h('button', { class: 'btn ghost', type: 'button', onclick: signOut, text: 'Sign out' }))));
}

// Routing -----------------------------------------------------------------

const AUTH_PAGES = ['/login', '/setup'];

async function loadView(name) {
  return import(`./views/${name}.js`);
}

/** `decodeURIComponent` that gives up quietly on malformed escapes. */
function decode(s) {
  try { return decodeURIComponent(s); } catch (e) { return s; }
}

async function route() {
  const gen = ++generation;
  const p = state.path();
  if (current.update && current.path === p && (ctx.me || p.startsWith('/share/'))) {
    pickSite();
    if ((ctx.site && ctx.site.code) === current.site) { current.update(); return; }
  }
  if (cleanup) { try { cleanup(); } catch (e) { /* ignore */ } cleanup = null; }
  current = { path: null, site: null, update: null };

  // Public dashboards need no session.
  const share = p.match(/^\/share\/([^/]+)(\/live)?$/);
  if (share) {
    clearInterval(livePoll);
    const v = await loadView('share');
    adopt(await v.render(app, { slug: decode(share[1]), live: !!share[2], themeButton }), p, gen);
    return;
  }

  if (!ctx.me) {
    clearInterval(livePoll);
    let status;
    try { status = await api('/auth/status'); } catch (e) { mount(app, h('p', { class: 'wrap', text: `Can't reach the server: ${e.message}` })); return; }
    if (gen !== generation) return;
    const invite = p.match(/^\/invite\/([^/]+)$/);
    if (invite) {
      const v = await loadView('auth');
      adopt(await v.renderInvite(app, { token: decode(invite[1]), onSignedIn, themeButton }), p, gen);
      return;
    }
    if (status.setup_required) {
      if (p !== '/setup') { state.go('/setup', { replace: true }); return; }
      const v = await loadView('auth');
      adopt(await v.renderSetup(app, { onSignedIn, themeButton }), p, gen);
      return;
    }
    if (!status.signed_in) {
      if (p !== '/login') { state.go(`/login?next=${encodeURIComponent(p + location.search)}`, { replace: true }); return; }
      const v = await loadView('auth');
      adopt(await v.renderLogin(app, { onSignedIn, secondFactor: status.second_factor_required, themeButton }), p, gen);
      return;
    }
    await onSignedIn(null, { navigate: false });
    return;
  }

  if (AUTH_PAGES.includes(p) || p.startsWith('/invite/')) { state.go('/', { replace: true }); return; }
  pickSite();

  let view;
  let active;
  if (p === '/') { view = 'overview'; active = '/'; }
  else if (p === '/live') { view = 'live'; active = '/live'; }
  else if (p === '/settings' || p.startsWith('/settings/')) { view = 'settings'; active = '/settings'; }
  else { state.go('/', { replace: true }); return; }

  const main = h('main', { id: 'main', class: 'wrap', tabindex: '-1' });
  mount(app, header(active), main);
  const v = await loadView(view);
  adopt(await v.render(main, ctx), p, gen);
}

/** A `?next=` path that stays on this origin (else the overview). */
function safeNext(next) {
  if (!next || !next.startsWith('/')) return '/';
  try {
    return new URL(next, location.origin).origin === location.origin ? next : '/';
  } catch (e) {
    return '/';
  }
}

/** After signing in (or on load with a session): load the user and sites. */
async function onSignedIn(me, { navigate = true } = {}) {
  ctx.me = me || await api('/me');
  setCsrf(ctx.me.csrf_token);
  ctx.sites = await api('/sites');
  try { ctx.instance = await api('/instance'); } catch (e) { ctx.instance = null; }
  if (navigate) {
    state.go(safeNext(state.params().get('next')), { replace: true });
  } else {
    await route();
  }
}

state.interceptLinks(document.body);
state.onChange(() => route());
route();

export { ctx };
