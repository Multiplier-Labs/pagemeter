// SPDX-License-Identifier: MIT OR Apache-2.0
// Settings › Users and invitations, for owners (SPEC §9.2).

import { api } from '../../api.js';
import { confirmDialog, dialog, field, h, toast } from '../../dom.js';
import { datetime } from '../../format.js';
import { busy, checkGroup, copyable, errorArea, section, title } from './common.js';

const ROLES = [
  ['viewer', 'Viewer — reads the dashboards of their sites'],
  ['admin', 'Admin — manages their sites, tokens and data'],
  ['owner', 'Owner — everything, including users'],
];

function roleSelect(value) {
  return h('select', {}, ROLES.map(([v, t]) => h('option', { value: v, selected: v === value, text: t })));
}

/** A role select with site checkboxes that hide for owners. */
function roleAndSites(ctx, role, sites) {
  const select = roleSelect(role);
  const group = checkGroup('Sites', ctx.sites.map((s) => [s.code, s.name]), sites);
  const sync = () => { group.el.hidden = select.value === 'owner'; };
  select.addEventListener('change', sync);
  sync();
  return { select, group };
}

/** Show a one-time link in a dialog. */
function showLink(heading, link, note) {
  // The path already includes the base path.
  const url = `${location.origin}${link.path}`;
  const done = h('button', { class: 'btn primary', type: 'button', text: 'Done' });
  const dlg = dialog(heading, { footer: [done] });
  done.addEventListener('click', () => dlg.close());
  dlg.body.append(
    h('p', { text: note }),
    copyable(url, 'link'),
    h('p', { class: 'muted small', text: `It works once and expires ${datetime(link.expires_at)}.${link.emailed ? ' It has also been emailed.' : ''}` }));
  done.focus();
}

function editUser(ctx, user, reload) {
  const name = h('input', { type: 'text', value: user.name });
  const { select, group } = roleAndSites(ctx, user.role, user.sites);
  const err = errorArea();
  const save = h('button', { class: 'btn primary', type: 'button', text: 'Save' });
  const cancel = h('button', { class: 'btn', type: 'button', text: 'Cancel' });
  const dlg = dialog(`Edit ${user.email}`, { footer: [cancel, save] });
  dlg.body.append(field('Name', name), field('Role', select), group.el, err);
  cancel.addEventListener('click', () => dlg.close());
  save.addEventListener('click', async () => {
    const ok = await busy(dlg.dialog, err, () => api(`/users/${user.id}`, {
      method: 'PATCH',
      body: { name: name.value, role: select.value, sites: select.value === 'owner' ? [] : group.values() },
    }));
    if (ok) {
      dlg.close();
      toast('Saved');
      reload();
    }
  });
  name.focus();
}

function usersTable(ctx, users, reload) {
  const me = ctx.me.user.id;
  const action = (label, onclick, cls = 'btn small') => h('button', { class: cls, type: 'button', onclick, text: label });
  const rows = users.map((u) => h('tr', {},
    h('td', {}, h('div', { text: u.email }), u.name ? h('div', { class: 'muted small', text: u.name }) : null),
    h('td', { text: u.role }),
    h('td', { text: u.role === 'owner' ? 'All sites' : (u.sites.join(', ') || 'None') }),
    h('td', { text: u.totp_enabled ? 'On' : 'Off' }),
    h('td', { class: 'muted', text: u.has_password ? '' : 'No password yet' }),
    h('td', {},
      h('div', { class: 'row actions-cell' },
        action('Edit', () => editUser(ctx, u, reload)),
        action('Password link', async () => {
          try {
            const link = await api(`/users/${u.id}/password-link`, { method: 'POST' });
            showLink(`Password link for ${u.email}`, link, 'Send this link to the user. Opening it lets them choose a new password; their sessions end when they do.');
            reload();
          } catch (e) { toast(e.message); }
        }),
        u.totp_enabled ? action('Reset 2FA', async () => {
          if (await confirmDialog(`Turn off two-factor for ${u.email}?`, 'Their authenticator and recovery codes stop working; they can set up two-factor again after signing in.', 'Turn off two-factor', true)) {
            try { await api(`/users/${u.id}/reset-2fa`, { method: 'POST' }); toast('Two-factor turned off'); reload(); } catch (e) { toast(e.message); }
          }
        }) : null,
        u.id === me ? null : action('Delete', async () => {
          if (await confirmDialog(`Delete ${u.email}?`, 'Their sessions and API tokens stop working. Their sites and data stay.', 'Delete user', true)) {
            try { await api(`/users/${u.id}`, { method: 'DELETE' }); toast('User deleted'); reload(); } catch (e) { toast(e.message); }
          }
        }, 'btn small danger')))));
  return h('div', { class: 'table-scroll', tabindex: '0', role: 'region', 'aria-label': 'Scrollable table' },
    h('table', { class: 'data' },
      h('caption', { class: 'sr-only', text: 'Users' }),
      h('thead', {}, h('tr', {}, ['User', 'Role', 'Sites', 'Two-factor', 'Status', 'Actions'].map((t) => h('th', { scope: 'col', text: t })))),
      h('tbody', {}, rows)));
}

function inviteForm(ctx, reload) {
  const email = h('input', { type: 'email', required: true, autocomplete: 'off' });
  const { select, group } = roleAndSites(ctx, 'viewer', ctx.site ? [ctx.site.code] : []);
  const err = errorArea();
  const form = h('form', { novalidate: true },
    field('Email address', email),
    field('Role', select),
    group.el,
    err,
    h('button', { class: 'btn primary', type: 'submit', text: 'Create invitation' }));
  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    const link = await busy(form, err, () => api('/invites', {
      method: 'POST',
      body: { email: email.value.trim(), role: select.value, sites: select.value === 'owner' ? [] : group.values() },
    }));
    if (link) {
      showLink(`Invitation for ${email.value.trim()}`, link, 'Send this link to the person you invited. It lets them choose a password and sign in.');
      form.reset();
      reload();
    }
  });
  return form;
}

function invitesTable(invites, reload) {
  if (!invites.length) return h('p', { class: 'muted', text: 'No pending invitations or password links.' });
  return h('div', { class: 'table-scroll', tabindex: '0', role: 'region', 'aria-label': 'Scrollable table' },
    h('table', { class: 'data' },
      h('caption', { class: 'sr-only', text: 'Pending invitations and password links' }),
      h('thead', {}, h('tr', {}, ['Email', 'Kind', 'Role', 'Expires', ''].map((t) => h('th', { scope: 'col', text: t })))),
      h('tbody', {}, invites.map((i) => h('tr', {},
        h('td', { text: i.email }),
        h('td', { text: i.user_id ? 'Password link' : 'Invitation' }),
        h('td', { text: i.role }),
        h('td', { text: datetime(i.expires_at) }),
        h('td', {}, h('button', {
          class: 'btn small', type: 'button', 'aria-label': `Revoke the link for ${i.email}`,
          onclick: async () => {
            try { await api(`/invites/${i.id}`, { method: 'DELETE' }); toast('Link revoked'); reload(); } catch (e) { toast(e.message); }
          },
        }, 'Revoke')))))));
}

export async function renderUsers(ctx, rerender) {
  if (ctx.me.user.role !== 'owner') {
    return [title('Users'), h('p', { text: 'Only owners manage users. Ask an owner to invite someone or change access.' })];
  }
  const [users, invites] = await Promise.all([api('/users'), api('/invites')]);
  return [
    title('Users', 'Owners manage everything; admins manage their sites; viewers read their sites\' dashboards.'),
    section('People', usersTable(ctx, users, rerender)),
    section('Invite someone', inviteForm(ctx, rerender)),
    section('Pending links', invitesTable(invites, rerender)),
  ];
}
