// SPDX-License-Identifier: MIT OR Apache-2.0
// Settings › Tracking snippet (SPEC §4.1–§4.6).

import { href } from '../../api.js';
import { field, h } from '../../dom.js';
import { params, update } from '../../state.js';
import { copyable, link, section, title } from './common.js';

const ATTRIBUTES = [
  ['data-site="code"', 'Required: the site code.'],
  ['data-spa="off"', 'Don\'t record page views on history navigation (single-page apps are tracked by default).'],
  ['data-outbound="on"', 'Record clicks on links to other domains as outbound:<host> events.'],
  ['data-files="on"', 'Record downloads (pdf, zip, dmg, exe, msi, pkg, csv, xlsx, docx, mp3, mp4) as file:<path> events.'],
  ['data-exclude="/admin/*,/preview/*"', 'Paths (globs) never to track.'],
  ['data-local="on"', 'Track on localhost and private addresses (ignored by default).'],
  ['data-auto="off"', 'No automatic page view; call pagemeter.pageview() yourself.'],
  ['data-frames="on"', 'Track inside iframes.'],
  ['data-endpoint="https://…/api/event"', 'Send hits to another URL (when the script is served from a CDN).'],
];

const API = [
  ['pagemeter.track("signup")', 'Record an event (up to 100 characters); optional {path, title}.'],
  ['pagemeter.pageview({url, title, referrer})', 'Record a page view manually.'],
  ['<button data-pm-event="download-mac">', 'Record an event on click (on submit for forms), without code.'],
];

export function renderSnippet(ctx) {
  if (!ctx.sites.length) {
    return [title('Tracking snippet'), h('p', {}, 'Add a site first. ', link('/settings/sites/new', 'Add a site'))];
  }
  const code = params().get('site');
  const site = ctx.sites.find((s) => s.code === code) || ctx.site || ctx.sites[0];
  const origin = location.origin;
  const script = `<script defer data-site="${site.code}" src="${origin}${href('/p.js')}"></script>`;
  const pixel = `<img src="${origin}${href(`/api/pixel.gif?s=${encodeURIComponent(site.code)}`)}" alt="" width="1" height="1">`;

  const picker = ctx.sites.length > 1
    ? field('Site', h('select', { onchange: (e) => update({ site: e.target.value }, { replace: true }) },
      ctx.sites.map((s) => h('option', { value: s.code, selected: s.code === site.code, text: s.name }))))
    : null;

  const table = (rows, caption) => h('div', { class: 'table-scroll', tabindex: '0', role: 'region', 'aria-label': 'Scrollable table' },
    h('table', { class: 'data' },
      h('caption', { class: 'sr-only', text: caption }),
      h('thead', {}, h('tr', {}, h('th', { scope: 'col', text: 'Code' }), h('th', { scope: 'col', text: 'What it does' }))),
      h('tbody', {}, rows.map(([c, d]) => h('tr', {}, h('td', {}, h('code', { text: c })), h('td', { text: d }))))));

  return [
    title('Tracking snippet', 'Add this to every page, for example before </head>. It uses no cookies and is under 2 KB.'),
    picker,
    section(`Snippet for ${site.name}`, copyable(script, 'snippet')),
    section('Options', h('p', { class: 'muted', text: 'Add any of these attributes to the script tag.' }), table(ATTRIBUTES, 'Script attributes')),
    section('Events from JavaScript',
      h('p', { class: 'muted', text: 'Calls made before the script loads are queued if you add this stub first:' }),
      copyable('window.pagemeter = window.pagemeter || { q: [], track(...a) { this.q.push(a) } }', 'stub'),
      table(API, 'JavaScript API')),
    section('Without JavaScript',
      h('p', { class: 'muted', text: 'An image request counts a page view where scripts can\'t run (add &u=/path for a specific page).' }),
      copyable(pixel, 'pixel')),
    section('Opting out',
      h('p', {}, 'Visitors can stop being counted in their browser by opening any page with ',
        h('code', { text: '#pagemeter-optout' }), ' at the end of the address, and resume with ',
        h('code', { text: '#pagemeter-optin' }), '. Link to these from your privacy notice.'),
      site.domains[0] ? copyable(`https://${site.domains[0]}/#pagemeter-optout`, 'opt-out link') : null),
  ];
}
