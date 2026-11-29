// SPDX-License-Identifier: MIT OR Apache-2.0
// The overview (SPEC §9.1): period picker, filters, summary cards, main
// chart and panels. Also used read-only by public dashboards (§9.4) with
// ctx.statsBase = '/share/<slug>'.

import { api, href } from '../api.js';
import { h, mount, dialog, copy, uid } from '../dom.js';
import * as fmt from '../format.js';
import * as state from '../state.js';
import { renderChart, sparkline } from '../chart.js';

const PERIODS = [
  ['today', 'Today'], ['7d', '7 days'], ['30d', '30 days'], ['90d', '90 days'], ['12mo', '12 months'],
];
const MORE = [
  ['yesterday', 'Yesterday'], ['28d', 'Last 28 days'], ['mtd', 'Month to date'], ['last_month', 'Last month'],
  ['ytd', 'Year to date'], ['all', 'All time'], ['custom', 'Custom range…'],
];

const METRICS = [
  ['visitors', 'Visitors', 'Distinct visitors per day, summed over the period: visitors can\'t be linked across days, so someone who came on two days counts twice.'],
  ['visits', 'Visits', 'Runs of page views and events by one visitor with no gap over 30 minutes.'],
  ['pageviews', 'Page views', 'Page loads and in-app navigations.'],
  ['views_per_visit', 'Views per visit', 'Page views ÷ visits.'],
  ['bounce_rate', 'Bounce rate', 'Visits with one page view and no events ÷ visits. Lower is usually better.'],
  ['visit_duration', 'Visit duration', 'Average time from the first to the last action of visits with more than one action; single-page visits have no measurable duration.'],
  ['events', 'Events', 'Named actions such as sign-ups, downloads and outbound clicks.'],
];
const LOWER_IS_BETTER = new Set(['bounce_rate']);
// Metrics whose values aren't whole numbers; the rest get whole-number axis labels.
const FRACTIONAL = new Set(['views_per_visit', 'bounce_rate']);

// Tabs are [key, label, heading]. Besides dimensions, `changes` ranks the
// panel's `changes` dimension by visitors gained or lost (with a
// comparison only) and `goals` lists conversion rates (signed in, once the
// site has goals).
const PANELS = [
  { key: 'pages', title: 'Pages', spark: true, changes: 'page', tabs: [['page', 'Top pages', 'Top pages'], ['entry_page', 'Entry', 'Entry pages'], ['exit_page', 'Exit', 'Exit pages'], ['changes', 'Biggest changes', 'Page']] },
  { key: 'sources', title: 'Sources', changes: 'source', tabs: [['channel', 'Channels', 'Channels'], ['source', 'Sources', 'Sources'], ['utm_campaign', 'Campaigns', 'Campaigns'], ['referrer', 'Referrer URLs', 'Referrer URLs'], ['changes', 'Biggest changes', 'Source']] },
  { key: 'locations', title: 'Locations', tabs: [['country', 'Countries', 'Countries'], ['region', 'Regions', 'Regions']] },
  { key: 'tech', title: 'Technology', tabs: [['browser', 'Browsers', 'Browsers'], ['system', 'Systems', 'Systems'], ['device', 'Devices', 'Devices']] },
  { key: 'languages', title: 'Languages', tabs: [['language', 'Languages', 'Languages']] },
  { key: 'events', title: 'Events', tabs: [['event', 'Events', 'Events'], ['goals', 'Goals', 'Goal']] },
];
const CHANGES_SHOWN = 5;
const PATH_DIMS = new Set(['page', 'entry_page', 'exit_page']);
const OPS = [['is', 'is'], ['is_not', 'is not'], ['contains', 'contains']];

/** A hint for the filter form's value field. */
function valueHint(dim) {
  if (PATH_DIMS.has(dim)) return 'Use * as a wildcard with "is" or "is not": /docs/* matches every page under /docs/.';
  if (dim === 'country') return 'A two-letter country code, e.g. EE. Pick from the suggestions to see names.';
  if (dim === 'language') return 'A two-letter language code, e.g. en.';
  if (dim === 'channel') return 'direct, website, search, social, email, ai or campaign.';
  if (dim === 'device') return 'phone, tablet, laptop, desktop or unknown.';
  return '"is" matches the whole value exactly; "contains" matches part of it, ignoring case.';
}

/** Risers, fallers and newcomers, biggest absolute change first. */
function biggestChanges(t) {
  return [...t.risers, ...t.fallers, ...t.newcomers]
    .sort((a, b) => Math.abs(b.change) - Math.abs(a.change) || (a.value < b.value ? -1 : a.value > b.value ? 1 : 0))
    .slice(0, CHANGES_SHOWN);
}

/** "+30" / "−200" (with a real minus sign). */
function signed(n) {
  return `${n > 0 ? '+' : n < 0 ? '−' : '±'}${fmt.exact(Math.abs(n))}`;
}

const DIM_NAMES = {
  page: 'Page', entry_page: 'Entry page', exit_page: 'Exit page', channel: 'Channel', source: 'Source',
  referrer: 'Referrer', utm_source: 'Campaign source', utm_medium: 'Campaign medium', utm_campaign: 'Campaign',
  utm_content: 'Campaign content', utm_term: 'Campaign term', country: 'Country', region: 'Region',
  language: 'Language', browser: 'Browser', browser_version: 'Browser version', system: 'System',
  system_version: 'System version', device: 'Device', event: 'Event',
};

/** The display name of a breakdown value. */
function display(dim, item) {
  const v = item.value;
  if (v === '') return 'Unknown';
  if (dim === 'country') return fmt.country(v);
  if (dim === 'language') return fmt.language(v);
  if (dim === 'source' && v === 'Direct') return 'Direct / none';
  if (item.label && (dim === 'channel' || dim === 'device')) return item.label;
  return v;
}

/** Filter display: "Country is Estonia". */
function filterText(f) {
  const [dim, op, ...rest] = f.split(':');
  const value = rest.join(':');
  const values = value.split('|').map((v) => {
    if (dim === 'country') return fmt.country(v);
    if (dim === 'language') return fmt.language(v);
    return v;
  }).join(' or ');
  const opText = { is: 'is', is_not: 'is not', contains: 'contains' }[op] || op;
  return `${DIM_NAMES[dim] || dim} ${opText} ${values}`;
}

/** Neutralise spreadsheet formulas in untrusted CSV fields (§10). */
function csvCell(v) {
  let s = String(v ?? '');
  if (/^[=+\-@\t\r]/.test(s)) s = `'${s}`;
  return /[",\n\r]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
}

function download(name, text, type) {
  const url = URL.createObjectURL(new Blob([text], { type }));
  const a = h('a', { href: url, download: name });
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** Read the view state from the URL. */
function readState(pub) {
  const q = state.params();
  const tabs = {};
  for (const p of PANELS) tabs[p.key] = q.get(p.key) || p.tabs[0][0];
  if (pub && !pub.referrers && tabs.sources === 'referrer') tabs.sources = 'channel';
  return {
    period: q.get('start') && q.get('end') ? 'custom' : q.get('period') || '30d',
    start: q.get('start'),
    end: q.get('end'),
    compare: q.get('compare') || 'previous',
    filters: q.getAll('filter'),
    metric: q.get('metric') || 'visitors',
    table: q.get('view') === 'table',
    tabs,
  };
}

function apiParams(st) {
  const p = { compare: st.compare, filter: st.filters };
  if (st.period === 'custom') { p.start = st.start; p.end = st.end; } else p.period = st.period;
  return p;
}

function compareText(st, info) {
  if (st.compare === 'none' || !info.compare_start) return '';
  if (st.compare === 'year') return 'vs a year earlier';
  const named = COMPARE_NAMES[st.period];
  return named ? `vs ${named}` : `vs ${fmt.range(info.compare_start, info.compare_end)}`;
}

/** How the previous period reads for each preset; others show its dates. */
const COMPARE_NAMES = {
  today: 'yesterday', yesterday: 'the day before', '7d': 'previous 7 days', '28d': 'previous 28 days',
  '30d': 'previous 30 days', '90d': 'previous 90 days', '12mo': 'previous 12 months', last_month: 'the month before',
};

// Chart labels -----------------------------------------------------------

function labelFns(granularity) {
  const months = (d) => fmt.parseDate(d).toLocaleDateString(undefined, { month: 'short', year: 'numeric' });
  if (granularity === 'hour' || granularity === 'minute') {
    const hm = (l) => l.slice(11, 16);
    return { short: hm, long: (l) => `${fmt.day(l.slice(0, 10))}, ${hm(l)}` };
  }
  if (granularity === 'month') {
    return { short: months, long: (l) => fmt.parseDate(l).toLocaleDateString(undefined, { month: 'long', year: 'numeric' }) };
  }
  if (granularity === 'week') return { short: (l) => fmt.day(l), long: (l) => `Week of ${fmt.dayYear(l)}` };
  return { short: (l) => fmt.day(l), long: (l) => fmt.dayYear(l) };
}

// The view ----------------------------------------------------------------

export async function render(root, ctx) {
  const pub = ctx.public ? { referrers: !!ctx.publicReferrers } : null;
  const site = ctx.site;
  if (!site) {
    const canAdd = ctx.me && ctx.me.user.role !== 'viewer';
    mount(root, h('div', { class: 'card card-pad stack' },
      h('h1', { tabindex: '-1', text: 'No sites yet' }),
      canAdd
        ? h('p', {}, 'Add a site to start counting. ', h('a', { href: href('/settings/sites/new'), 'data-route': '/settings/sites/new', text: 'Add a site' }))
        : h('p', { text: 'No sites have been shared with you yet. Ask an owner to give you access.' })));
    return null;
  }
  const statsBase = ctx.statsBase || `/sites/${encodeURIComponent(site.code)}`;
  let controller = null;
  let chart = null;
  let waitTimer = null;

  // Static skeleton; sections are filled by load().
  const h1 = h('h1', { class: 'sr-only', tabindex: '-1', text: `${site.name}: overview` });
  const toolbar = h('div', { class: 'row' });
  const chips = h('div', { class: 'chips', 'aria-label': 'Filters' });
  const metricsEl = h('div', { class: 'metrics', role: 'group', 'aria-label': 'Summary. Choose a metric to chart' });
  const chartHead = h('div', { class: 'row' });
  const chartBody = h('div');
  const panelsEl = h('div', { class: 'grid-2' });
  const status = h('div', { class: 'sr-only', role: 'status', 'aria-live': 'polite' });
  const emptyEl = h('div');
  mount(root, h('div', { class: 'stack' },
    h1, emptyEl, toolbar, chips,
    h('section', { class: 'card', 'aria-label': 'Summary and chart' }, metricsEl, h('div', { class: 'chart-area' }, chartHead, chartBody)),
    panelsEl,
    footnote(),
    status));

  function footnote() {
    const parts = [h('span', { text: `Times in ${site.timezone}. ` })];
    if (ctx.instance && ctx.instance.dbip_attribution) {
      parts.push(h('span', {}, 'IP geolocation by ', h('a', { href: 'https://db-ip.com', rel: 'noopener', text: 'DB-IP' }), '. '));
    }
    return h('p', { class: 'small muted' }, parts);
  }

  // Empty state: no data yet (signed-in view only).
  function showEmpty() {
    if (pub || site.first_data) { mount(emptyEl); return; }
    const snippet = `<script defer data-site="${site.code}" src="${location.origin}${href('/p.js')}"></script>`;
    const light = h('span', { class: 'dot idle', 'aria-hidden': 'true' });
    const msg = h('span', { text: 'Waiting for the first hit…' });
    mount(emptyEl, h('section', { class: 'card card-pad stack', 'aria-label': 'Get started' },
      h('h2', { text: 'Add the tracking snippet to your site' }),
      h('p', { class: 'muted', text: 'Paste this into the <head> of every page. It\'s under 2 KB, sets no cookies and stores nothing on visitors\' devices.' }),
      h('code', { class: 'snippet', text: snippet }),
      h('div', { class: 'row' },
        h('button', { class: 'btn', type: 'button', onclick: () => copy(snippet, 'Snippet copied'), text: 'Copy snippet' }),
        h('span', { class: 'pill', role: 'status' }, light, msg))));
    clearInterval(waitTimer);
    waitTimer = setInterval(async () => {
      try {
        const r = await api(`${statsBase}/realtime`, { params: { feed: 0 } });
        if (r.realtime.live_visitors > 0 || r.realtime.pageviews_per_minute.some((n) => n > 0)) {
          clearInterval(waitTimer);
          light.classList.remove('idle');
          msg.textContent = 'Got the first hit! Loading your stats…';
          // A real date (today, in the site's time zone): other views format it.
          let today;
          try { today = new Intl.DateTimeFormat('en-CA', { timeZone: site.timezone }).format(new Date()); } catch (e) { today = new Date().toISOString().slice(0, 10); }
          site.first_data = site.first_data || today;
          site.last_data = today;
          setTimeout(() => { mount(emptyEl); load(); }, 1500);
        }
      } catch (e) { /* keep waiting */ }
    }, 3000);
  }

  // Toolbar -----------------------------------------------------------------

  function renderToolbar(st, info) {
    const seg = h('div', { class: 'segmented', role: 'group', 'aria-label': 'Period' },
      PERIODS.map(([v, label]) => h('button', {
        type: 'button', 'aria-pressed': String(st.period === v),
        onclick: () => state.update({ period: v === '30d' ? null : v, start: null, end: null }),
        text: label,
      })));
    const moreValue = MORE.some(([v]) => v === st.period) ? st.period : '';
    const more = h('select', {
      'aria-label': 'More periods',
      onchange: (e) => {
        const v = e.target.value;
        if (v === 'custom') { customRange(st); e.target.value = moreValue; return; }
        if (v) state.update({ period: v, start: null, end: null });
      },
    }, h('option', { value: '', text: 'More…' }), MORE.map(([v, label]) => h('option', { value: v, selected: v === moreValue, text: label })));
    const filterBtn = h('button', {
      class: 'btn', type: 'button', 'aria-haspopup': 'dialog', onclick: () => filterDialog(st), text: 'Filter',
    });
    const range = h('span', { class: 'muted', text: info ? fmt.range(info.start, info.end) + (info.in_progress ? ' (so far)' : '') : '' });
    mount(toolbar, seg, more, filterBtn, range);
  }

  /** The filter form: field, operator and value. */
  function filterDialog(st) {
    const dims = Object.keys(DIM_NAMES).filter((d) => !(pub && !pub.referrers && d === 'referrer'));
    const fieldSel = h('select', {}, dims.map((d) => h('option', { value: d, text: DIM_NAMES[d] })));
    const opSel = h('select', {}, OPS.map(([v, t]) => h('option', { value: v, text: t })));
    const listId = uid('values');
    const hintId = uid('hint');
    const errId = uid('err');
    const value = h('input', {
      id: uid('f'), type: 'text', autocomplete: 'off', spellcheck: 'false', maxlength: '2000', list: listId,
      'aria-describedby': `${hintId} ${errId}`,
    });
    const suggestions = h('datalist', { id: listId });
    const hint = h('div', { class: 'hint', id: hintId });
    const err = h('div', { class: 'form-error', id: errId });
    const apply = h('button', { class: 'btn primary', type: 'submit', text: 'Apply' });
    const cancel = h('button', { class: 'btn', type: 'button', text: 'Cancel' });
    const dlg = dialog('Filter', { footer: [cancel, apply] });
    const form = h('form', { id: uid('filter'), novalidate: true },
      h('div', { class: 'filter-form' }, fieldOf('Field', fieldSel), fieldOf('Operator', opSel),
        h('div', { class: 'field grow' }, h('label', { for: value.id, text: 'Value' }), value, suggestions, hint, err)));
    apply.setAttribute('form', form.id);
    let seq = 0;
    async function suggest() {
      const dim = fieldSel.value;
      hint.textContent = valueHint(dim);
      mount(suggestions);
      const mine = ++seq;
      try {
        const r = await api(`${statsBase}/breakdown/${dim}`, { params: { ...apiParams(st), compare: 'none', filter: [], limit: 100 } });
        if (mine !== seq) return;
        mount(suggestions, r.breakdown.items.filter((i) => i.value !== '').map((i) => {
          const name = display(dim, i);
          const label = PATH_DIMS.has(dim) ? i.label : name !== i.value ? name : null;
          return h('option', { value: i.value, label: label || null });
        }));
      } catch (e) { /* suggestions are optional */ }
    }
    fieldSel.addEventListener('change', suggest);
    value.addEventListener('input', () => { err.textContent = ''; value.removeAttribute('aria-invalid'); });
    form.addEventListener('submit', (e) => {
      e.preventDefault();
      const v = value.value.trim();
      if (!v) {
        err.textContent = 'Enter a value to filter by.';
        value.setAttribute('aria-invalid', 'true');
        value.focus();
        return;
      }
      const dim = fieldSel.value;
      const op = opSel.value;
      const f = `${dim}:${op}:${v}`;
      dlg.close();
      // A new value for the same field and operator replaces the old one.
      const rest = st.filters.filter((x) => !x.startsWith(`${dim}:${op}:`));
      if (!st.filters.includes(f)) state.update({ filter: [...rest, f] });
      status.textContent = `Filtered: ${filterText(f)}`;
    });
    cancel.addEventListener('click', () => dlg.close());
    dlg.body.append(form);
    suggest();
    fieldSel.focus();
  }

  function customRange(st) {
    const start = h('input', { type: 'date', value: st.start || '', required: true });
    const end = h('input', { type: 'date', value: st.end || '', required: true });
    const err = h('div', { class: 'form-error', role: 'alert' });
    const apply = h('button', { class: 'btn primary', type: 'submit', text: 'Apply' });
    const cancel = h('button', { class: 'btn', type: 'button', text: 'Cancel' });
    const dlg = dialog('Custom range', { footer: [cancel, apply] });
    const form = h('form', { id: uid('range') },
      h('div', { class: 'grid-2' }, fieldOf('From', start), fieldOf('To (inclusive)', end)), err);
    apply.setAttribute('form', form.id);
    form.addEventListener('submit', (e) => {
      e.preventDefault();
      if (!start.value || !end.value || end.value < start.value) { err.textContent = 'Choose a start date on or before the end date.'; return; }
      dlg.close();
      state.update({ period: null, start: start.value, end: end.value });
    });
    cancel.addEventListener('click', () => dlg.close());
    dlg.body.append(form);
    start.focus();
  }

  function fieldOf(label, input) {
    input.id = input.id || uid('f');
    return h('div', { class: 'field' }, h('label', { for: input.id, text: label }), input);
  }

  function renderChips(st) {
    if (!st.filters.length) { mount(chips); chips.hidden = true; return; }
    chips.hidden = false;
    mount(chips, st.filters.map((f) => h('span', { class: 'chip' },
      h('span', { class: 'chip-text', text: filterText(f) }),
      h('button', {
        type: 'button', 'aria-label': `Remove filter: ${filterText(f)}`, text: '×',
        onclick: () => state.update({ filter: st.filters.filter((x) => x !== f) }),
      }))),
    st.filters.length > 1 ? h('button', { class: 'btn ghost small', type: 'button', onclick: () => state.update({ filter: null }), text: 'Clear all' }) : null);
  }

  function addFilter(st, dim, value) {
    const f = `${dim}:is:${value}`;
    if (st.filters.includes(f)) return;
    // A new value for the same dimension replaces the old one.
    const rest = st.filters.filter((x) => !x.startsWith(`${dim}:is:`));
    state.update({ filter: [...rest, f] });
    status.textContent = `Filtered: ${filterText(f)}`;
  }

  // Summary and chart ---------------------------------------------------------

  function renderMetrics(st, summary, info) {
    const cmp = compareText(st, info);
    mount(metricsEl, METRICS.map(([key, label, def]) => {
      const m = summary[key];
      let delta = h('span', { text: cmp ? `– ${cmp}` : '' });
      if (m && m.previous !== null && m.previous !== undefined && cmp) {
        if (key === 'bounce_rate') {
          const pts = Math.round((m.value - m.previous) * 1000) / 10;
          const cls = pts === 0 ? '' : (pts > 0) === LOWER_IS_BETTER.has(key) ? 'down' : 'up';
          delta = h('span', {}, h('span', { class: cls, text: `${pts > 0 ? '+' : pts < 0 ? '−' : '±'}${Math.abs(pts)} pts` }), ` ${cmp}`);
        } else if (m.change !== null && m.change !== undefined) {
          const flat = Math.abs(m.change) < 0.0005;
          const up = m.change > 0;
          const good = up !== LOWER_IS_BETTER.has(key);
          const cls = flat ? '' : good ? 'up' : 'down';
          const arrow = flat ? '±' : up ? '↑' : '↓';
          delta = h('span', {}, h('span', { class: cls, text: `${arrow} ${fmt.percent(Math.abs(m.change))}` }), ` ${cmp}`);
        }
      }
      const descId = uid('def');
      return h('button', {
        class: 'metric', type: 'button', 'aria-pressed': String(st.metric === key), 'aria-describedby': descId,
        onclick: () => state.update({ metric: key === 'visitors' ? null : key }),
      },
      h('span', { class: 'label' }, label, h('span', { class: 'info', 'aria-hidden': 'true', title: def, text: 'i' })),
      h('span', { class: 'value', text: m ? fmt.metric(key, m.value) : '–' }),
      h('span', { class: 'delta' }, delta),
      h('span', { class: 'sr-only', id: descId, text: def }));
    }));
  }

  function renderChartArea(st, series, info) {
    const name = (METRICS.find(([k]) => k === st.metric) || METRICS[0])[1];
    const compareOn = st.compare !== 'none';
    const cmpBox = h('input', {
      type: 'checkbox', id: uid('cmp'), checked: compareOn,
      onchange: (e) => state.update({ compare: e.target.checked ? null : 'none' }),
    });
    const cmpKind = h('select', {
      'aria-label': 'Compare with',
      disabled: !compareOn,
      onchange: (e) => state.update({ compare: e.target.value === 'previous' ? null : e.target.value }),
    }, h('option', { value: 'previous', selected: st.compare !== 'year', text: 'Previous period' }),
    h('option', { value: 'year', selected: st.compare === 'year', text: 'A year earlier' }));
    const tableBtn = h('button', {
      class: 'btn ghost small', type: 'button', 'aria-pressed': String(st.table),
      onclick: () => state.update({ view: st.table ? null : 'table' }), text: st.table ? 'Chart' : 'Table',
    });
    const points = series.points.map((p) => ({
      label: p.label,
      value: p.values[st.metric],
      previous: p.previous ? p.previous[st.metric] : null,
      previousLabel: p.previous_label,
      approximate: !!p.approximate,
    }));
    const approx = points.some((p) => p.approximate);
    mount(chartHead,
      h('div', { class: 'legend' },
        h('span', {}, h('span', { class: 'swatch current', 'aria-hidden': 'true' }), `${name}, ${fmt.range(info.start, info.end)}`),
        compareOn && info.compare_start
          ? h('span', {}, h('span', { class: 'swatch previous', 'aria-hidden': 'true' }), fmt.range(info.compare_start, info.compare_end))
          : null),
      h('div', { class: 'row right' },
        h('label', { class: 'check', for: cmpBox.id }, cmpBox, 'Compare'), cmpKind, tableBtn),
      approx ? h('p', { class: 'small muted', style: { width: '100%', margin: '4px 0 0' } },
        'Dotted parts include imported days rebuilt from aggregate data: visitors, bounce rate and visit duration are approximate there.') : null);

    const labels = labelFns(series.granularity);
    const format = (v) => fmt.metric(st.metric, v);
    if (chart) { chart.destroy(); chart = null; }
    if (st.table) {
      const withPrev = compareOn && points.some((p) => p.previousLabel);
      mount(chartBody, h('div', { class: 'table-scroll', tabindex: '0', role: 'region', 'aria-label': 'Scrollable table' }, h('table', { class: 'data' },
        h('caption', { class: 'sr-only', text: `${name} by ${series.granularity}` }),
        h('thead', {}, h('tr', {},
          h('th', { scope: 'col', text: 'Period' }), h('th', { scope: 'col', class: 'num', text: name }),
          withPrev ? [h('th', { scope: 'col', text: 'Compared with' }), h('th', { scope: 'col', class: 'num', text: name })] : null)),
        h('tbody', {}, points.map((p) => h('tr', {},
          h('th', { scope: 'row', text: labels.long(p.label) }), h('td', { class: 'num', text: format(p.value) }),
          withPrev ? [h('td', { text: p.previousLabel ? labels.long(p.previousLabel) : '' }), h('td', { class: 'num', text: format(p.previous) })] : null))))));
    } else {
      chart = renderChart(chartBody, {
        points, name, format, labelShort: labels.short, labelLong: labels.long, compare: compareOn,
        whole: !FRACTIONAL.has(st.metric),
      });
    }
  }

  // Panels --------------------------------------------------------------------

  function panelTabs(panel, st) {
    let tabs = panel.tabs;
    // "previous" has nothing to compare "all time" with.
    const comparing = st.compare !== 'none' && !(st.period === 'all' && st.compare !== 'year');
    if (!comparing) tabs = tabs.filter(([d]) => d !== 'changes');
    if (pub || !(site.goals && site.goals.length)) tabs = tabs.filter(([d]) => d !== 'goals');
    if (pub && !pub.referrers) tabs = tabs.filter(([d]) => d !== 'referrer');
    if (!pub || pub.referrers) {
      // Referrer URLs are a drill-down of a website source.
      const hasSource = st.filters.some((f) => f.startsWith('source:is:') || f.startsWith('channel:is:website'));
      if (!hasSource && st.tabs.sources !== 'referrer') tabs = tabs.filter(([d]) => d !== 'referrer');
    }
    return tabs;
  }

  function activeTab(panel, st) {
    const tabs = panelTabs(panel, st);
    return tabs.find(([d]) => d === st.tabs[panel.key]) ? st.tabs[panel.key] : tabs[0][0];
  }

  function fetchPanel(panel, st, params, signal) {
    const tab = activeTab(panel, st);
    if (tab === 'changes') {
      return api(`${statsBase}/trending`, { params: { ...params, dimension: panel.changes, limit: CHANGES_SHOWN }, signal });
    }
    if (tab === 'goals') return api(`${statsBase}/goals`, { params, signal });
    return api(`${statsBase}/breakdown/${tab}`, { params: { ...params, limit: 8, sparkline: panel.spark ? 'true' : undefined }, signal });
  }

  /** Biggest changes: "/pricing · 250 → 50 · −200 visitors". */
  function changesList(panel, st, data, heading) {
    const dim = panel.changes;
    const items = biggestChanges(data.trending);
    if (!items.length) return [h('p', { class: 'empty', text: 'No changes above the traffic threshold for this period.' })];
    const max = Math.max(1, ...items.map((i) => Math.abs(i.change)));
    const hintId = uid('hint');
    return [
      h('span', { class: 'sr-only', id: hintId, text: 'Select to filter the dashboard by this value.' }),
      h('div', { class: 'list-head', 'aria-hidden': 'true' }, h('span', { text: heading }), h('span', { text: 'Visitors' })),
      h('ol', {}, items.map((item) => {
        const isNew = item.previous_visitors === 0;
        const sub = dim === 'page' && item.label ? item.label : null;
        return h('li', {}, h('button', {
          class: 'item', type: 'button', 'aria-describedby': hintId,
          onclick: () => addFilter(st, dim, item.value),
        },
        h('span', { class: 'bar', style: { width: `${Math.max(1, (Math.abs(item.change) / max) * 100)}%` }, 'aria-hidden': 'true' }),
        h('span', { class: 'name' }, display(dim, item), sub ? h('span', { class: 'sub', text: sub }) : null),
        isNew
          ? h('span', { class: 'tag', text: 'New' })
          : h('span', { class: 'was' }, fmt.exact(item.previous_visitors), h('span', { 'aria-hidden': 'true', text: ' → ' }), h('span', { class: 'sr-only', text: ' to ' }), fmt.exact(item.visitors)),
        h('span', { class: ['count', item.change > 0 ? 'up' : 'down'] }, signed(item.change), h('span', { class: 'sr-only', text: ' visitors' }))));
      })),
      h('p', { class: 'small muted list-note', text: `Visitors gained or lost ${compareText(st, data.period) || 'vs the comparison period'}. Values under ${fmt.exact(data.trending.min_visitors)} visitors in both periods are left out.` }),
    ];
  }

  /** Goals: "Newsletter signup · 12 of 300 visits · 4%". */
  function goalsList(data, heading) {
    const goals = data.goals;
    if (!goals.length) return [h('p', { class: 'empty', text: 'No goals yet.' })];
    return [
      h('div', { class: 'list-head', 'aria-hidden': 'true' }, h('span', { text: heading }), h('span', { text: 'Conversion' })),
      h('ol', {}, goals.map((g) => h('li', {}, h('div', { class: 'item static' },
        h('span', { class: 'bar', style: { width: `${Math.max(1, (g.rate || 0) * 100)}%` }, 'aria-hidden': 'true' }),
        h('span', { class: 'name' }, g.label, g.label !== g.value ? h('span', { class: 'sub', text: g.value }) : null),
        h('span', { class: 'was', text: `${fmt.exact(g.conversions)} of ${fmt.exact(g.visits)} visits` }),
        h('span', { class: 'count', text: g.rate === null || g.rate === undefined ? '—' : fmt.percent(g.rate) }))))),
      data.approximate
        ? h('p', { class: 'small muted list-note', text: 'This period includes imported days rebuilt from aggregate data: visit counts are approximate there.' })
        : null,
      site.settings
        ? h('div', { class: 'list-foot' }, h('a', { class: 'btn ghost', href: href(`/settings/sites/${encodeURIComponent(site.code)}`), 'data-route': `/settings/sites/${encodeURIComponent(site.code)}`, text: 'Manage goals' }))
        : null,
    ];
  }

  function renderPanel(panel, st, data) {
    const tabs = panelTabs(panel, st);
    const active = activeTab(panel, st);
    const [, , heading] = tabs.find(([d]) => d === active);
    const headId = uid('panel');
    const tablist = tabs.length > 1 ? h('div', { class: 'tabs', role: 'tablist', 'aria-label': `${panel.title} views` },
      tabs.map(([d, label]) => h('button', {
        role: 'tab', type: 'button', 'aria-selected': String(d === active), tabindex: d === active ? '0' : '-1',
        onclick: () => state.update({ [panel.key]: d === panel.tabs[0][0] ? null : d }, { replace: true }),
        onkeydown: (e) => {
          const i = tabs.findIndex(([x]) => x === d);
          const next = e.key === 'ArrowRight' ? tabs[(i + 1) % tabs.length] : e.key === 'ArrowLeft' ? tabs[(i - 1 + tabs.length) % tabs.length] : null;
          if (next) { e.preventDefault(); state.update({ [panel.key]: next[0] === panel.tabs[0][0] ? null : next[0] }, { replace: true }); }
        },
        text: label,
      }))) : null;
    const body = h('div', { class: 'list', role: tabs.length > 1 ? 'tabpanel' : null });
    const section = h('section', { class: 'card', 'aria-labelledby': headId },
      h('div', { class: 'card-head' }, h('h2', { id: headId, text: panel.title }), tablist), body);
    if (!data) {
      mount(body, h('p', { class: 'empty', text: 'Loading…' }));
      return section;
    }
    if (active === 'changes') { mount(body, changesList(panel, st, data, heading)); return section; }
    if (active === 'goals') { mount(body, goalsList(data, heading)); return section; }
    const b = data.breakdown;
    const max = Math.max(1, ...b.items.map((i) => i.visitors));
    const hintId = uid('hint');
    const list = b.items.length
      ? h('ol', {}, b.items.map((item) => {
        const name = display(active, item);
        const sub = ['page', 'entry_page', 'exit_page'].includes(active) && item.label ? item.label : null;
        const canFilter = item.value !== '';
        const flag = active === 'country' ? fmt.flag(item.value) : '';
        return h('li', {}, h('button', {
          class: 'item', type: 'button', disabled: !canFilter, 'aria-describedby': canFilter ? hintId : null,
          onclick: () => addFilter(st, active, item.value),
        },
        h('span', { class: 'bar', style: { width: `${Math.max(1, (item.visitors / max) * 100)}%` }, 'aria-hidden': 'true' }),
        h('span', { class: 'name' }, flag ? h('span', { 'aria-hidden': 'true', text: `${flag} ` }) : null, name, sub ? h('span', { class: 'sub', text: sub }) : null),
        panel.spark && item.sparkline ? sparkline(item.sparkline) : null,
        h('span', { class: 'count' }, fmt.number(item.visitors), h('span', { class: 'sr-only', text: ' visitors' })),
        h('span', { class: 'share', text: item.share !== null ? fmt.percent(item.share) : '' })));
      }))
      : h('p', { class: 'empty', text: 'Nothing in this period.' });
    mount(body,
      h('span', { class: 'sr-only', id: hintId, text: 'Select to filter the dashboard by this value.' }),
      h('div', { class: 'list-head', 'aria-hidden': 'true' }, h('span', { text: heading }), h('span', { text: 'Visitors' })),
      list,
      b.total > b.items.length ? h('div', { class: 'list-foot' },
        h('button', { class: 'btn ghost', type: 'button', onclick: () => showAll(st, active, heading), text: 'Show all' })) : null);
    return section;
  }

  function showAll(st, dim, heading) {
    const PAGE = 50;
    let offset = 0;
    let search = '';
    let timer;
    const searchInput = h('input', { type: 'search', placeholder: 'Search', 'aria-label': `Search ${heading.toLowerCase()}` });
    const tableWrap = h('div', { class: 'table-scroll', tabindex: '0', role: 'region', 'aria-label': 'Scrollable table' });
    const pager = h('div', { class: 'row' });
    const csvBtn = h('button', { class: 'btn', type: 'button', text: 'Download CSV' });
    const dlg = dialog(heading, { footer: [csvBtn] });
    dlg.body.append(h('div', { class: 'stack' }, searchInput, tableWrap, pager));
    const isEvent = dim === 'event';

    async function fetchPage(limit, off) {
      return api(`${statsBase}/breakdown/${dim}`, { params: { ...apiParams(st), limit, offset: off, search: search || undefined } });
    }

    async function load() {
      mount(tableWrap, h('p', { class: 'muted', text: 'Loading…' }));
      let data;
      try { data = await fetchPage(PAGE, offset); } catch (e) { mount(tableWrap, h('p', { class: 'error-text', role: 'alert', text: e.message })); return; }
      const b = data.breakdown;
      mount(tableWrap, h('table', { class: 'data' },
        h('caption', { class: 'sr-only', text: heading }),
        h('thead', {}, h('tr', {},
          h('th', { scope: 'col', text: DIM_NAMES[dim] || dim }),
          h('th', { scope: 'col', class: 'num', text: 'Visitors' }),
          h('th', { scope: 'col', class: 'num', text: isEvent ? 'Events' : 'Page views' }),
          h('th', { scope: 'col', class: 'num', text: 'Share' }),
          h('th', { scope: 'col', class: 'num', text: 'Change' }))),
        h('tbody', {}, b.items.map((item) => h('tr', {},
          h('th', { scope: 'row' },
            item.value === '' ? 'Unknown' : h('button', {
              class: 'linkish', type: 'button', text: display(dim, item),
              onclick: () => { dlg.close(); addFilter(st, dim, item.value); },
            }),
            item.label && ['page', 'entry_page', 'exit_page'].includes(dim) ? h('div', { class: 'small muted', text: item.label }) : null),
          h('td', { class: 'num', text: fmt.exact(item.visitors) }),
          h('td', { class: 'num', text: fmt.exact(item.pageviews) }),
          h('td', { class: 'num', text: fmt.percent(item.share) }),
          h('td', { class: 'num', text: item.change === null || item.change === undefined ? '–' : `${item.change > 0 ? '+' : ''}${fmt.percent(item.change)}` })))),
      ));
      const pages = Math.max(1, Math.ceil(b.total / PAGE));
      const pageNo = Math.floor(offset / PAGE) + 1;
      mount(pager,
        h('button', { class: 'btn small', type: 'button', disabled: offset === 0, onclick: () => { offset -= PAGE; load(); }, text: 'Previous' }),
        h('span', { class: 'muted', role: 'status', text: `Page ${pageNo} of ${pages} · ${fmt.exact(b.total)} items` }),
        h('button', { class: 'btn small', type: 'button', disabled: offset + PAGE >= b.total, onclick: () => { offset += PAGE; load(); }, text: 'Next' }));
    }

    searchInput.addEventListener('input', () => {
      clearTimeout(timer);
      timer = setTimeout(() => { search = searchInput.value.trim(); offset = 0; load(); }, 250);
    });
    csvBtn.addEventListener('click', async () => {
      csvBtn.disabled = true;
      csvBtn.textContent = 'Preparing…';
      try {
        const rows = [[DIM_NAMES[dim] || dim, 'Title', 'Visitors', isEvent ? 'Events' : 'Page views', 'Share', 'Previous visitors']];
        // Advance by what came back: public dashboards return at most 100
        // rows per request, whatever the limit asked for.
        for (let off = 0; off < 100000;) {
          const b = (await fetchPage(1000, off)).breakdown;
          b.items.forEach((i) => rows.push([i.value, i.label || '', i.visitors, i.pageviews, i.share ?? '', i.previous_visitors ?? '']));
          off += b.items.length;
          if (!b.items.length || off >= b.total) break;
        }
        download(`${site.code}-${dim}.csv`, rows.map((r) => r.map(csvCell).join(',')).join('\r\n'), 'text/csv');
      } catch (e) {
        csvBtn.disabled = false;
        csvBtn.textContent = 'Download failed; try again';
        return;
      }
      csvBtn.disabled = false;
      csvBtn.textContent = 'Download CSV';
    });
    load();
    searchInput.focus();
  }

  // Loading -------------------------------------------------------------------

  async function load() {
    if (controller) controller.abort();
    controller = new AbortController();
    const { signal } = controller;
    const st = readState(pub);
    if (!['visitors', 'visits', 'pageviews', 'views_per_visit', 'bounce_rate', 'visit_duration', 'events'].includes(st.metric)) st.metric = 'visitors';
    renderToolbar(st, null);
    renderChips(st);
    showEmpty();
    const params = apiParams(st);
    const panelData = PANELS.map((p) => fetchPanel(p, st, params, signal));
    mount(panelsEl, PANELS.map((p) => renderPanel(p, st, null)));
    try {
      const [summary, series] = await Promise.all([
        api(`${statsBase}/summary`, { params, signal }),
        api(`${statsBase}/timeseries`, { params: { ...params, metric: st.metric }, signal }),
      ]);
      renderToolbar(st, summary.period);
      renderMetrics(st, summary.summary, summary.period);
      renderChartArea(st, series.series, summary.period);
      status.textContent = `${fmt.range(summary.period.start, summary.period.end)}: ${fmt.exact(summary.summary.visitors.value)} visitors, ${fmt.exact(summary.summary.pageviews.value)} page views.`;
    } catch (e) {
      if (e.name === 'AbortError') return;
      mount(metricsEl, h('p', { class: 'card-pad error-text', role: 'alert', text: `Couldn't load statistics: ${e.message}` }));
      mount(chartBody);
    }
    const results = await Promise.allSettled(panelData);
    if (signal.aborted) return;
    mount(panelsEl, PANELS.map((p, i) => {
      const r = results[i];
      if (r.status === 'fulfilled') return renderPanel(p, st, r.value);
      const sec = renderPanel(p, st, null);
      mount(sec.lastChild, h('p', { class: 'empty error-text', text: r.reason && r.reason.message ? r.reason.message : 'Failed to load' }));
      return sec;
    }));
  }

  await load();
  h1.focus({ preventScroll: true });
  return {
    update: load,
    cleanup() {
      if (controller) controller.abort();
      if (chart) chart.destroy();
      clearInterval(waitTimer);
    },
  };
}

