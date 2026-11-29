// SPDX-License-Identifier: MIT OR Apache-2.0
// Settings › Sites: list, create, edit, goals, public dashboard, export, delete
// (SPEC §3, §4.6, §4.7, §5.1, §6, §9.1, §9.4).

import { api, base, href } from '../../api.js';
import { confirmDialog, dialog, field, h, toast, uid } from '../../dom.js';
import { dayYear } from '../../format.js';
import { go } from '../../state.js';
import { busy, canManage, checkbox, copyable, errorArea, lines, link, section, title } from './common.js';

function timezones() {
  let zones = [];
  try { zones = Intl.supportedValuesOf('timeZone'); } catch (e) { zones = []; }
  if (!zones.includes('UTC')) zones = ['UTC', ...zones];
  return zones;
}

function browserZone() {
  try { return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC'; } catch (e) { return 'UTC'; }
}

function zoneSelect(selected) {
  const zones = timezones();
  if (selected && !zones.includes(selected)) zones.unshift(selected);
  return h('select', {}, zones.map((z) => h('option', { value: z, selected: z === selected, text: z })));
}

function dataRange(site) {
  if (!site.first_data) return 'No data yet';
  return `Data from ${dayYear(site.first_data)} to ${dayYear(site.last_data)}`;
}

export function renderList(ctx) {
  const manage = canManage(ctx);
  const rows = ctx.sites.map((s) => h('tr', {},
    h('td', {}, link(`/settings/sites/${encodeURIComponent(s.code)}`, s.name)),
    h('td', {}, h('code', { text: s.code })),
    h('td', { text: s.domains.join(', ') }),
    h('td', { text: s.timezone }),
    h('td', { class: 'muted', text: s.enabled ? dataRange(s) : 'Disabled' })));
  return [
    h('div', { class: 'row' },
      h('div', { class: 'grow' }, title('Sites')),
      manage ? link('/settings/sites/new', 'Add a site', { class: 'btn primary' }) : null),
    ctx.sites.length
      ? h('div', { class: 'card table-scroll', tabindex: '0', role: 'region', 'aria-label': 'Scrollable table' },
        h('table', { class: 'data' },
          h('caption', { class: 'sr-only', text: 'Sites' }),
          h('thead', {}, h('tr', {}, ['Name', 'Code', 'Domains', 'Time zone', 'Data'].map((t) => h('th', { scope: 'col', text: t })))),
          h('tbody', {}, rows)))
      : h('div', { class: 'card card-pad empty' },
        h('p', { text: manage ? 'No sites yet. Add one to get a tracking snippet.' : 'You have no sites yet. Ask an owner to give you access.' })),
  ];
}

export function renderNew(ctx) {
  if (!canManage(ctx)) return [title('Add a site'), h('p', { text: 'Only owners and admins can add sites.' })];
  const code = h('input', { type: 'text', required: true, autocomplete: 'off', pattern: '[a-z0-9-]{2,40}', spellcheck: 'false' });
  const name = h('input', { type: 'text', required: true, autocomplete: 'off' });
  const domains = h('textarea', { required: true, spellcheck: 'false', rows: 3 });
  const zone = zoneSelect(browserZone());
  const subs = checkbox('Count subdomains as this site', false, 'For example, www.example.com and blog.example.com for example.com.');
  const err = errorArea();
  const form = h('form', { class: 'card card-pad', novalidate: true },
    field('Name', name),
    field('Code', code, '2–40 lower-case letters, digits and dashes. It goes in the tracking snippet.'),
    field('Domains', domains, 'One per line, without https://, e.g. example.com.'),
    field('Time zone', zone, 'Days, weeks and months start at midnight in this zone.'),
    subs.wrap,
    err,
    h('div', { class: 'row' },
      h('button', { class: 'btn primary', type: 'submit', text: 'Add site' }),
      link('/settings/sites', 'Cancel', { class: 'btn' })));
  name.addEventListener('input', () => {
    if (!code.dataset.touched) {
      code.value = name.value.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '').slice(0, 40);
    }
  });
  code.addEventListener('input', () => { code.dataset.touched = '1'; });
  code.setAttribute('aria-describedby', `${code.getAttribute('aria-describedby')} ${err.id}`);
  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    const site = await busy(form, err, () => api('/sites', {
      method: 'POST',
      body: {
        code: code.value.trim(),
        name: name.value.trim() || code.value.trim(),
        domains: lines(domains.value),
        timezone: zone.value,
        include_subdomains: subs.input.checked,
      },
    }));
    if (site) {
      await ctx.refreshSites();
      toast(`Added ${site.name}`);
      go(`/settings/snippet?site=${encodeURIComponent(site.code)}`);
    }
  });
  return [title('Add a site'), form];
}

function readOnly(site) {
  return [
    title(site.name, `You can view this site's statistics. Owners and admins of the site change its settings.`),
    section('Site',
      h('dl', { class: 'facts' },
        h('dt', { text: 'Code' }), h('dd', {}, h('code', { text: site.code })),
        h('dt', { text: 'Domains' }), h('dd', { text: site.domains.join(', ') }),
        h('dt', { text: 'Time zone' }), h('dd', { text: site.timezone }),
        h('dt', { text: 'Data' }), h('dd', { text: dataRange(site) }))),
  ];
}

async function save(ctx, code, body, form, err) {
  const r = await busy(form, err, () => api(`/sites/${encodeURIComponent(code)}`, { method: 'PATCH', body }));
  if (r) {
    await ctx.refreshSites();
    toast('Saved');
  }
  return r;
}

function generalForm(ctx, site, rerender) {
  const st = site.settings;
  const name = h('input', { type: 'text', value: site.name, required: true });
  const domains = h('textarea', { rows: 3, spellcheck: 'false', value: site.domains.join('\n') });
  const zone = zoneSelect(site.timezone);
  const enabled = checkbox('Collect data', site.enabled, 'When off, hits for this site are ignored.');
  const subs = checkbox('Count subdomains as this site', site.include_subdomains);
  const local = checkbox('Accept hits from localhost and private addresses', st.allow_local,
    'Useful while developing; the tracker also needs data-local="on".');
  const gpc = checkbox('Honour Global Privacy Control', st.honour_gpc,
    'Ignore visitors whose browser sends the GPC signal. Off by default: no personal data is processed.');
  const stripAll = h('input', { type: 'radio', name: uid('q'), id: uid('q'), checked: st.strip_all_query });
  const keep = h('input', { type: 'radio', name: stripAll.name, id: uid('q'), checked: !st.strip_all_query });
  const params = h('textarea', { rows: 2, spellcheck: 'false', value: st.strip_params.join('\n') });
  const excluded = h('textarea', { rows: 3, spellcheck: 'false', value: st.excluded_paths.join('\n') });
  const ips = h('textarea', { rows: 3, spellcheck: 'false', value: st.ignored_ips.join('\n') });
  const retention = h('select', {},
    [['', 'Keep forever'], ['6', '6 months'], ['12', '12 months'], ['24', '24 months'], ['36', '36 months']]
      .map(([v, t]) => h('option', { value: v, selected: String(st.retention_months || '') === v, text: t })));
  const err = errorArea();
  const form = h('form', { class: 'card card-pad section', novalidate: true, 'aria-labelledby': uid('h') },
    h('h2', { id: null, text: 'Settings' }),
    field('Name', name),
    field('Domains', domains, 'One per line. Hits from other domains are rejected.'),
    field('Time zone', zone, 'Changing it re-buckets all history.'),
    enabled.wrap, subs.wrap,
    h('h3', { text: 'Tracking' }),
    local.wrap, gpc.wrap,
    h('fieldset', { class: 'field fieldset' },
      h('legend', { text: 'Query strings' }),
      h('label', { class: 'check', for: keep.id }, keep, h('span', { text: 'Keep them, without tracking and click-ID parameters' })),
      h('label', { class: 'check', for: stripAll.id }, stripAll, h('span', { text: 'Strip all query parameters' }))),
    field('Extra parameters to strip', params, 'One per line, e.g. ref or session.'),
    field('Excluded paths', excluded, 'One glob per line, e.g. /admin/*. Matching pages are never counted.'),
    field('Ignored IP addresses', ips, 'One address or CIDR range per line, e.g. 203.0.113.0/24. Matched at ingestion, never stored.'),
    h('h3', { text: 'Data' }),
    field('Retention', retention, 'Older data is deleted by a daily job.'),
    err,
    h('div', { class: 'row' }, h('button', { class: 'btn primary', type: 'submit', text: 'Save settings' })));
  const heading = form.querySelector('h2');
  heading.id = form.getAttribute('aria-labelledby');
  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    const r = await save(ctx, site.code, {
      name: name.value.trim(),
      domains: lines(domains.value),
      timezone: zone.value,
      enabled: enabled.input.checked,
      include_subdomains: subs.input.checked,
      allow_local: local.input.checked,
      honour_gpc: gpc.input.checked,
      strip_all_query: stripAll.checked,
      strip_params: lines(params.value),
      excluded_paths: lines(excluded.value),
      ignored_ips: lines(ips.value),
      retention_months: retention.value ? Number(retention.value) : null,
    }, form, err);
    if (r) rerender();
  });
  return form;
}

function publicSection(ctx, site, rerender) {
  const st = site.settings;
  const err = errorArea();
  const box = h('div', {});
  const pub = checkbox('Make a public dashboard', !!st.public_slug,
    'Anyone with the link can see this site\'s statistics, read-only, without signing in.');
  const feed = checkbox('Show the live feed of recent page views', st.public_feed,
    'Otherwise the public view shows only the live visitor count.');
  const refs = checkbox('Show referrer URLs', st.public_referrers,
    'Full referrer URLs can reveal private pages on other sites; leave off unless you need them.');
  const patch = async (body) => {
    const r = await busy(box, err, () => api(`/sites/${encodeURIComponent(site.code)}`, { method: 'PATCH', body }));
    if (r) {
      await ctx.refreshSites();
      rerender();
    }
  };
  pub.input.addEventListener('change', () => patch({ public: pub.input.checked }));
  feed.input.addEventListener('change', () => patch({ public_feed: feed.input.checked }));
  refs.input.addEventListener('change', () => patch({ public_referrers: refs.input.checked }));
  box.append(pub.wrap);
  if (st.public_slug) {
    const url = `${location.origin}${href(`/share/${st.public_slug}`)}`;
    box.append(
      h('div', { class: 'field' }, h('div', { class: 'label', text: 'Public link' }), copyable(url, 'link')),
      feed.wrap, refs.wrap,
      h('button', {
        class: 'btn', type: 'button',
        onclick: async () => {
          if (await confirmDialog('Regenerate the public link?', 'The current link stops working. Anyone who should still see the dashboard needs the new link.', 'Regenerate link')) {
            patch({ regenerate_public_slug: true });
          }
        },
      }, 'Regenerate link'));
  }
  box.append(err);
  return section('Public dashboard', box);
}

function goalsSection(ctx, site, rerender) {
  const goals = site.goals || [];
  const err = errorArea();
  const label = h('input', { type: 'text', autocomplete: 'off', maxlength: '100', placeholder: 'Newsletter signup' });
  const kind = h('select', {}, h('option', { value: 'event', text: 'Event name' }), h('option', { value: 'page', text: 'Page path' }));
  const value = h('input', { type: 'text', autocomplete: 'off', spellcheck: 'false', required: true });
  const valueField = field('Event name', value, 'Exactly as sent by the tracker, e.g. signup.');
  kind.addEventListener('change', () => {
    const page = kind.value === 'page';
    valueField.querySelector('label').textContent = page ? 'Page path' : 'Event name';
    valueField.querySelector('.hint').textContent = page
      ? 'One exact page, e.g. /thanks. /thanks-preview doesn\'t count.'
      : 'Exactly as sent by the tracker, e.g. signup.';
  });
  value.setAttribute('aria-describedby', `${value.getAttribute('aria-describedby')} ${err.id}`);
  const form = h('form', { novalidate: true },
    h('h3', { text: 'Add a goal' }),
    h('div', { class: 'grid-2' }, field('Label', label, 'Shown on the dashboard. Defaults to the value.'), field('Goal type', kind)),
    valueField,
    err,
    h('div', { class: 'row' }, h('button', { class: 'btn primary', type: 'submit', text: 'Add goal' })));
  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    if (!value.value.trim()) { err.textContent = kind.value === 'page' ? 'Enter a page path.' : 'Enter an event name.'; value.focus(); return; }
    const r = await busy(form, err, () => api(`/sites/${encodeURIComponent(site.code)}/goals`, {
      method: 'POST', body: { label: label.value.trim(), kind: kind.value, value: value.value.trim() },
    }));
    if (r) {
      await ctx.refreshSites();
      toast(`Added goal ${r.label}`);
      rerender();
    }
  });
  const list = goals.length
    ? h('div', { class: 'table-scroll', tabindex: '0', role: 'region', 'aria-label': 'Goals' }, h('table', { class: 'data' },
      h('caption', { class: 'sr-only', text: 'Goals' }),
      h('thead', {}, h('tr', {}, h('th', { scope: 'col', text: 'Label' }), h('th', { scope: 'col', text: 'Counts a visit that…' }), h('th', { scope: 'col' }, h('span', { class: 'sr-only', text: 'Actions' })))),
      h('tbody', {}, goals.map((g) => h('tr', {},
        h('th', { scope: 'row', text: g.label }),
        h('td', {}, g.kind === 'page' ? 'views ' : 'sends event ', h('code', { text: g.value })),
        h('td', { class: 'num' }, h('button', {
          class: 'btn small', type: 'button', 'aria-label': `Remove goal ${g.label}`, text: 'Remove',
          onclick: async () => {
            if (!await confirmDialog(`Remove the goal ${g.label}?`, 'Only the goal is removed; recorded page views and events stay. You can add it again later.', 'Remove goal')) return;
            const ok = await busy(form, err, async () => {
              await api(`/sites/${encodeURIComponent(site.code)}/goals/${g.id}`, { method: 'DELETE' });
              return true;
            });
            if (ok) {
              await ctx.refreshSites();
              toast(`Removed goal ${g.label}`);
              rerender();
            }
          },
        })))))))
    : null;
  return section('Goals',
    h('p', { class: 'muted', text: 'A goal counts the visits that reach an outcome: sending an event or viewing a page. The overview shows each goal\'s conversion rate under Events › Goals for any period and filters, including data recorded before you added it.' }),
    list,
    form);
}

function exportSection(site) {
  const url = (fmt) => `${base}/api/v1/sites/${encodeURIComponent(site.code)}/export?format=${fmt}`;
  return section('Export data',
    h('p', { class: 'muted', text: 'Every stored page view and event, with all recorded fields. CSV opens in a spreadsheet; untrusted fields are neutralised so they can\'t run as formulas.' }),
    h('div', { class: 'row' },
      h('a', { class: 'btn', href: url('csv'), download: '', text: 'Download CSV' }),
      h('a', { class: 'btn', href: url('ndjson'), download: '', text: 'Download NDJSON' })));
}

function deleteSection(ctx, site) {
  return section('Delete site',
    h('p', { text: 'Deleting a site removes all its data. This can\'t be undone.' }),
    h('button', {
      class: 'btn danger', type: 'button',
      onclick: () => {
        const input = h('input', { type: 'text', autocomplete: 'off', spellcheck: 'false' });
        const err = errorArea();
        const del = h('button', { class: 'btn danger', type: 'button', disabled: true, text: 'Delete site and data' });
        const cancel = h('button', { class: 'btn', type: 'button', text: 'Cancel' });
        const dlg = dialog(`Delete ${site.name}?`, { footer: [cancel, del] });
        dlg.body.append(
          h('p', { text: `All statistics of ${site.name} will be deleted.` }),
          field(`Type ${site.code} to confirm`, input), err);
        input.addEventListener('input', () => { del.disabled = input.value.trim() !== site.code; });
        cancel.addEventListener('click', () => dlg.close());
        del.addEventListener('click', async () => {
          const ok = await busy(dlg.dialog, err, async () => {
            await api(`/sites/${encodeURIComponent(site.code)}`, { method: 'DELETE' });
            return true;
          });
          if (ok) {
            dlg.close();
            await ctx.refreshSites();
            toast(`Deleted ${site.name}`);
            go('/settings/sites');
          }
        });
        input.focus();
      },
    }, 'Delete site…'));
}

export function renderEdit(ctx, code, rerender) {
  const site = ctx.sites.find((s) => s.code === code);
  if (!site) {
    return [title('Site not found'), h('p', {}, 'There is no site with that code, or you can\'t access it. ', link('/settings/sites', 'Back to sites'))];
  }
  if (!site.settings) return readOnly(site);
  return [
    h('p', { class: 'small' }, link('/settings/sites', '← Sites')),
    title(site.name, `${site.code} · ${dataRange(site)}`),
    h('div', { class: 'row' },
      link(`/settings/snippet?site=${encodeURIComponent(site.code)}`, 'Tracking snippet', { class: 'btn' })),
    generalForm(ctx, site, rerender),
    goalsSection(ctx, site, rerender),
    publicSection(ctx, site, rerender),
    exportSection(site),
    deleteSection(ctx, site),
  ];
}
