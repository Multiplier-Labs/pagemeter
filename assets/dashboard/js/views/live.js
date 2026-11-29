// SPDX-License-Identifier: MIT OR Apache-2.0
// The live view (SPEC §8.6, §9.1): visitors in the last 5 minutes, page views
// per minute for the last 30 minutes, and the latest page views and events.
// It refreshes every 10 seconds. Nothing in it identifies a visitor.

import { api, href } from '../api.js';
import { h, mount } from '../dom.js';
import * as fmt from '../format.js';

const REFRESH_MS = 10000;
const ANNOUNCE_MS = 60000;

function bars(perMinute) {
  const max = Math.max(1, ...perMinute);
  const n = perMinute.length;
  const chart = h('div', { class: 'bars', 'aria-hidden': 'true' },
    perMinute.map((v) => h('span', { style: { height: `${Math.max(v > 0 ? 3 : 0.5, (v / max) * 100)}%` } })));
  // The same numbers as a table for screen readers (SPEC §9.3).
  const table = h('table', { class: 'sr-only' },
    h('caption', { text: 'Page views per minute, last 30 minutes' }),
    h('thead', {}, h('tr', {}, h('th', { scope: 'col', text: 'Minute' }), h('th', { scope: 'col', text: 'Page views' }))),
    h('tbody', {}, perMinute.map((v, i) => {
      const ago = n - 1 - i;
      return h('tr', {},
        h('th', { scope: 'row', text: ago === 0 ? 'This minute' : `${ago} min ago` }),
        h('td', { text: fmt.exact(v) }));
    })));
  return h('div', { class: 'live-bars' },
    chart,
    h('div', { class: 'live-axis', 'aria-hidden': 'true' }, h('span', { text: '30 min ago' }), h('span', { text: 'now' })),
    table);
}

function feedTable(feed) {
  if (!feed.length) return h('p', { class: 'empty', text: 'No page views or events in the last 30 minutes.' });
  return h('div', { class: 'table-scroll', tabindex: '0', role: 'region', 'aria-label': 'Scrollable table' },
    h('table', { class: 'data' },
      h('caption', { class: 'sr-only', text: 'Latest page views and events' }),
      h('thead', {}, h('tr', {},
        ['When', 'Page or event', 'Source', 'Country', 'Device'].map((t) => h('th', { scope: 'col', text: t })))),
      h('tbody', {}, feed.map((f) => h('tr', {},
        h('td', { class: 'nowrap', text: fmt.relativeSeconds(f.seconds_ago) }),
        h('td', { class: 'live-page' },
          f.kind === 'event'
            ? [h('span', { class: 'muted', text: 'event: ' }), h('span', { text: f.event || '' }), h('span', { class: 'muted', text: ' on ' }), h('span', { text: f.path })]
            : h('span', { text: f.path })),
        h('td', { text: f.channel === 'direct' ? 'Direct' : f.source }),
        h('td', {},
          f.country ? h('span', { 'aria-hidden': 'true', text: `${fmt.flag(f.country)} ` }) : null,
          h('span', { text: fmt.country(f.country) })),
        h('td', { text: f.device ? f.device[0].toUpperCase() + f.device.slice(1) : 'Unknown' }))))));
}

/**
 * Render live numbers into `container` and keep them fresh. `fetchRealtime`
 * returns a realtime response (`{realtime: {...}}`); without `feedAvailable`
 * only the count and the per-minute bars are shown. Returns a cleanup.
 */
export function renderLive(container, { fetchRealtime, feedAvailable = true, title }) {
  const count = h('div', { class: 'big-number', text: '–' });
  const countLabel = h('p', { class: 'muted', text: 'visitors in the last 5 minutes' });
  const announcer = h('p', { class: 'sr-only', role: 'status', 'aria-live': 'polite' });
  const minutes = h('div');
  const feed = h('div');
  const error = h('p', { class: 'form-error', role: 'alert' });
  const updated = h('p', { class: 'muted small' });
  let lastAnnounced = null;
  let lastAnnounceAt = 0;
  let timer = null;
  let stopped = false;
  let inFlight = false;

  mount(container,
    title || null,
    h('section', { class: 'card card-pad live-now', 'aria-labelledby': 'pm-live-now' },
      h('h2', { id: 'pm-live-now', class: 'sr-only', text: 'Visitors now' }),
      count, countLabel, announcer),
    h('section', { class: 'card card-pad', 'aria-labelledby': 'pm-live-minutes' },
      h('h2', { id: 'pm-live-minutes', text: 'Page views per minute' }),
      minutes),
    feedAvailable
      ? h('section', { class: 'card card-pad', 'aria-labelledby': 'pm-live-feed' },
        h('h2', { id: 'pm-live-feed', text: 'Latest activity' }),
        feed)
      : null,
    error,
    updated);

  async function refresh() {
    if (stopped || inFlight) return;
    inFlight = true;
    try {
      const r = await fetchRealtime();
      if (stopped) return;
      const rt = r.realtime;
      const n = rt.live_visitors;
      count.textContent = fmt.exact(n);
      countLabel.textContent = n === 1 ? 'visitor in the last 5 minutes' : 'visitors in the last 5 minutes';
      const now = Date.now();
      if (lastAnnounced === null) {
        lastAnnounced = n;
        lastAnnounceAt = now;
      } else if (n !== lastAnnounced && now - lastAnnounceAt >= ANNOUNCE_MS) {
        announcer.textContent = `${fmt.exact(n)} ${n === 1 ? 'visitor' : 'visitors'} now`;
        lastAnnounced = n;
        lastAnnounceAt = now;
      }
      const perMinute = rt.pageviews_per_minute || [];
      mount(minutes, perMinute.some((v) => v > 0)
        ? bars(perMinute)
        : h('p', { class: 'empty', text: 'No page views in the last 30 minutes.' }));
      if (feedAvailable) mount(feed, feedTable(rt.feed || []));
      error.textContent = '';
      updated.textContent = `Updated ${new Date().toLocaleTimeString()}; refreshes every 10 seconds.`;
    } catch (e) {
      if (!stopped) error.textContent = `Couldn’t refresh: ${e.message}`;
    } finally {
      inFlight = false;
    }
  }

  function schedule() {
    clearInterval(timer);
    timer = document.hidden ? null : setInterval(refresh, REFRESH_MS);
  }

  function onVisibility() {
    if (!document.hidden) refresh();
    schedule();
  }

  document.addEventListener('visibilitychange', onVisibility);
  refresh();
  schedule();

  return () => {
    stopped = true;
    clearInterval(timer);
    document.removeEventListener('visibilitychange', onVisibility);
  };
}

/** The signed-in live view. */
export async function render(main, ctx) {
  const h1 = h('h1', { tabindex: '-1', text: 'Live' });
  if (!ctx.site) {
    mount(main, h('div', { class: 'stack' }, h1,
      h('p', {}, 'There are no sites yet. ',
        h('a', { href: href('/settings/sites/new'), 'data-route': '/settings/sites/new', text: 'Add a site' }),
        ' to start counting.')));
    h1.focus({ preventScroll: true });
    return null;
  }
  const site = ctx.site;
  const title = h('div', { class: 'live-title' }, h1, h('p', { class: 'muted', text: site.name }));
  const wrap = h('div', { class: 'stack' });
  main.append(wrap);
  const cleanup = renderLive(wrap, {
    title,
    feedAvailable: true,
    fetchRealtime: () => api(`/sites/${encodeURIComponent(site.code)}/realtime`, { params: { feed: 50 } }),
  });
  h1.focus({ preventScroll: true });
  return cleanup;
}
