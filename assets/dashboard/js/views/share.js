// SPDX-License-Identifier: MIT OR Apache-2.0
// Public dashboards at /share/<slug> (SPEC §9.4): read-only, no settings. The
// live feed and the referrer-URL dimension appear only if the owner enabled
// them; the server enforces that, this view just doesn't offer them.

import { api, base, href } from '../api.js';
import { h, mount } from '../dom.js';
import { renderLive } from './live.js';

function header(slug, name, live, themeButton) {
  const root = `/share/${encodeURIComponent(slug)}`;
  const links = [[root, 'Overview', !live], [`${root}/live`, 'Live', live]];
  return h('header', { class: 'topbar' },
    h('div', { class: 'wrap' },
      h('a', { class: 'brand', href: href(root), 'data-route': root },
        h('img', { src: `${base}/assets/brand/logo.svg`, alt: '' }),
        h('span', { text: name })),
      h('nav', { class: 'nav', 'aria-label': 'Dashboard' },
        links.map(([to, label, current]) => h('a', {
          href: href(to), 'data-route': to, 'aria-current': current ? 'page' : null, text: label,
        }))),
      h('div', { class: 'actions' },
        h('span', { class: 'muted small', text: 'Public dashboard' }),
        themeButton ? themeButton() : null)));
}

function unavailable(app, themeButton) {
  const h1 = h('h1', { tabindex: '-1', text: 'This dashboard isn’t available' });
  mount(app,
    h('div', { class: 'auth-top' }, themeButton ? themeButton() : null),
    h('main', { id: 'main', class: 'auth' },
      h('div', { class: 'brand' }, h('img', { src: `${base}/assets/brand/logo.svg`, alt: '' }), 'Pagemeter'),
      h('div', { class: 'card stack' }, h1,
        h('p', { text: 'The link may have been changed or the dashboard made private. Ask its owner for a new link.' }))));
  h1.focus({ preventScroll: true });
}

export async function render(app, { slug, live, themeButton }) {
  const statsBase = `/share/${encodeURIComponent(slug)}`;
  let info;
  try {
    info = await api(statsBase);
  } catch (e) {
    if (e.status === 404) {
      unavailable(app, themeButton);
      return null;
    }
    mount(app, h('main', { id: 'main', class: 'wrap' },
      h('p', { role: 'alert', text: `The dashboard couldn’t be loaded: ${e.message}` })));
    return null;
  }
  document.title = `${info.name} · Pagemeter`;
  const main = h('main', { id: 'main', class: 'wrap', tabindex: '-1' });
  mount(app, header(slug, info.name, live, themeButton), main);

  if (live) {
    const h1 = h('h1', { tabindex: '-1', text: 'Live' });
    const wrap = h('div', { class: 'stack' });
    main.append(wrap);
    const cleanup = renderLive(wrap, {
      title: h('div', { class: 'live-title' }, h1, h('p', { class: 'muted', text: info.name })),
      feedAvailable: info.feed,
      fetchRealtime: () => api(`${statsBase}/realtime`, { params: { feed: info.feed ? 50 : 0 } }),
    });
    h1.focus({ preventScroll: true });
    return { cleanup };
  }

  const overview = await import('./overview.js');
  const handle = await overview.render(main, {
    site: {
      code: slug,
      name: info.name,
      timezone: info.timezone,
      first_data: info.first_data,
      last_data: info.last_data,
    },
    statsBase,
    public: true,
    publicReferrers: info.referrers,
    sites: [],
    me: null,
  });
  const cleanup = typeof handle === 'function' ? handle : handle && handle.cleanup;
  return {
    update: handle && typeof handle.update === 'function' ? () => handle.update() : null,
    cleanup: () => { if (cleanup) cleanup(); },
  };
}
