// SPDX-License-Identifier: MIT OR Apache-2.0
// Settings › Account: name, password, two-factor, sessions, trusted
// browsers (SPEC §10).

import { api } from '../../api.js';
import { confirmDialog, copy, dialog, field, h, toast } from '../../dom.js';
import { datetime } from '../../format.js';
import { qrSvg } from '../../qr.js';
import { busy, errorArea, section, title } from './common.js';

async function refreshMe(ctx) {
  Object.assign(ctx.me, await api('/me'));
}

/** Refresh after a change that already succeeded: a failure here only
 *  leaves the page a little stale. */
async function refreshMeQuietly(ctx) {
  try { await refreshMe(ctx); } catch (e) { /* the next load catches up */ }
}

function profileForm(ctx) {
  const name = h('input', { type: 'text', value: ctx.me.user.name, autocomplete: 'name' });
  const err = errorArea();
  const form = h('form', { novalidate: true },
    h('p', {}, 'Signed in as ', h('strong', { text: ctx.me.user.email }), ` (${ctx.me.user.role}).`),
    field('Name', name),
    err,
    h('button', { class: 'btn', type: 'submit', text: 'Save name' }));
  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    const me = await busy(form, err, () => api('/me', { method: 'PATCH', body: { name: name.value.trim() } }));
    if (me) {
      Object.assign(ctx.me, me);
      toast('Saved');
    }
  });
  return form;
}

function passwordForm(ctx, rerender) {
  const current = h('input', { type: 'password', autocomplete: 'current-password', required: true });
  const next = h('input', { type: 'password', autocomplete: 'new-password', required: true, minlength: 10 });
  const again = h('input', { type: 'password', autocomplete: 'new-password', required: true });
  const err = errorArea();
  const form = h('form', { novalidate: true },
    h('input', { type: 'text', autocomplete: 'username', value: ctx.me.user.email, hidden: true, readonly: true, tabindex: '-1', 'aria-hidden': 'true' }),
    field('Current password', current),
    field('New password', next, 'At least 10 characters, and not one of the 10,000 most common passwords.'),
    field('Repeat the new password', again),
    err,
    h('button', { class: 'btn primary', type: 'submit', text: 'Change password' }));
  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    if (next.value !== again.value) {
      err.textContent = 'The new passwords don\'t match.';
      again.focus();
      return;
    }
    const ok = await busy(form, err, async () => {
      await api('/me/password', { method: 'POST', body: { current_password: current.value, new_password: next.value } });
      return true;
    });
    if (ok) {
      form.reset();
      toast('Password changed; your other sessions have ended');
      rerender();
    }
  });
  return form;
}

/** Show recovery codes once, with copy and download. */
function showCodes(codes) {
  const text = `Pagemeter recovery codes\n\nEach code works once, instead of an authenticator code.\n\n${codes.join('\n')}\n`;
  const url = URL.createObjectURL(new Blob([text], { type: 'text/plain' }));
  const done = h('button', { class: 'btn primary', type: 'button', text: 'I\'ve saved them' });
  const dlg = dialog('Recovery codes', { footer: [done], onclose: () => URL.revokeObjectURL(url) });
  done.addEventListener('click', () => dlg.close());
  dlg.body.append(
    h('p', { class: 'notice warn', role: 'note', text: 'Save these codes somewhere safe. Each works once if you lose your authenticator. They aren\'t shown again.' }),
    h('ul', { class: 'codes', 'aria-label': 'Recovery codes' }, codes.map((c) => h('li', {}, h('code', { text: c })))),
    h('div', { class: 'row' },
      h('button', { class: 'btn', type: 'button', onclick: () => copy(codes.join('\n'), 'Recovery codes copied'), text: 'Copy codes' }),
      h('a', { class: 'btn', href: url, download: 'pagemeter-recovery-codes.txt', text: 'Download .txt' })));
  done.focus();
}

/** Ask for the password, then run `action(password)`. */
function withPassword(heading, message, actionLabel, action, danger = false) {
  const pw = h('input', { type: 'password', autocomplete: 'current-password' });
  const err = errorArea();
  const go = h('button', { class: ['btn', danger ? 'danger' : 'primary'], type: 'button', text: actionLabel });
  const cancel = h('button', { class: 'btn', type: 'button', text: 'Cancel' });
  const dlg = dialog(heading, { footer: [cancel, go] });
  dlg.body.append(h('p', { text: message }), field('Your password', pw), err);
  cancel.addEventListener('click', () => dlg.close());
  const submit = async () => {
    const ok = await busy(dlg.dialog, err, async () => { await action(pw.value); return true; });
    if (ok) dlg.close();
  };
  go.addEventListener('click', submit);
  pw.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); submit(); } });
  pw.focus();
}

function groups(secret) {
  return secret.replace(/(.{4})/g, '$1 ').trim();
}

function twoFactor(ctx, rerender) {
  const box = h('div', {});
  if (ctx.me.user.totp_enabled) {
    const left = ctx.me.recovery_codes_left;
    box.append(
      h('p', {}, h('strong', { text: 'Two-factor authentication is on.' }), ` ${left} recovery code${left === 1 ? '' : 's'} left.`),
      left <= 3 ? h('p', { class: 'notice warn', text: 'You\'re running low on recovery codes. Make new ones.' }) : null,
      h('div', { class: 'row' },
        h('button', {
          class: 'btn', type: 'button',
          onclick: () => withPassword('New recovery codes', 'Your old recovery codes stop working.', 'Make new codes', async (password) => {
            const r = await api('/me/2fa/recovery-codes', { method: 'POST', body: { password } });
            // Show the codes before anything that could fail: they exist
            // only in this response, and the old ones no longer work.
            showCodes(r.recovery_codes);
            await refreshMeQuietly(ctx);
            rerender();
          }),
        }, 'New recovery codes…'),
        h('button', {
          class: 'btn danger', type: 'button',
          onclick: () => withPassword('Turn off two-factor?', 'Signing in will only need your password, and trusted browsers are forgotten.', 'Turn off', async (password) => {
            await api('/me/2fa/disable', { method: 'POST', body: { password } });
            await refreshMe(ctx);
            toast('Two-factor authentication is off');
            rerender();
          }, true),
        }, 'Turn off…')));
    return box;
  }
  const start = h('button', { class: 'btn primary', type: 'button', text: 'Set up two-factor' });
  const err = errorArea();
  box.append(
    h('p', { text: 'Protect your account with a code from an authenticator app (such as 1Password, Bitwarden, Google Authenticator or Aegis) when you sign in.' }),
    start, err);
  start.addEventListener('click', async () => {
    const setup = await busy(box, err, () => api('/me/2fa/setup', { method: 'POST' }));
    if (!setup) return;
    const code = h('input', { type: 'text', inputmode: 'numeric', autocomplete: 'one-time-code', maxlength: 8, pattern: '[0-9 ]*' });
    const enrolErr = errorArea();
    const qr = qrSvg(setup.uri, { label: 'QR code for your authenticator app' });
    const form = h('form', { class: 'enrol', novalidate: true },
      h('p', { text: 'Scan this code with your authenticator app:' }),
      qr ? h('div', { class: 'qr-box' }, qr) : null,
      h('p', {}, 'Or enter this key: ', h('code', { class: 'secret', text: groups(setup.secret) })),
      field('Then enter the 6-digit code it shows', code),
      enrolErr,
      h('div', { class: 'row' },
        h('button', { class: 'btn primary', type: 'submit', text: 'Turn on two-factor' }),
        h('button', { class: 'btn', type: 'button', onclick: () => rerender(), text: 'Cancel' })));
    form.addEventListener('submit', async (e) => {
      e.preventDefault();
      const r = await busy(form, enrolErr, () => api('/me/2fa/enable', { method: 'POST', body: { code: code.value } }));
      if (r) {
        showCodes(r.recovery_codes);
        await refreshMeQuietly(ctx);
        rerender();
      }
    });
    box.replaceChildren(form);
    code.focus();
  });
  return box;
}

async function sessions(ctx, rerender) {
  const list = await api('/me/sessions');
  const others = list.filter((s) => !s.current);
  return h('div', {},
    h('div', { class: 'table-scroll', tabindex: '0', role: 'region', 'aria-label': 'Scrollable table' },
      h('table', { class: 'data' },
        h('caption', { class: 'sr-only', text: 'Sessions' }),
        h('thead', {}, h('tr', {}, ['Browser', 'Signed in', 'Last active', ''].map((t) => h('th', { scope: 'col', text: t })))),
        h('tbody', {}, list.map((s) => h('tr', {},
          h('td', {}, s.client || 'Unknown browser', s.current ? h('span', { class: 'muted', text: ' (this browser)' }) : null),
          h('td', { text: datetime(s.created_at) }),
          h('td', { text: datetime(s.last_seen_at) }),
          h('td', {}, s.current ? null : h('button', {
            class: 'btn small', type: 'button', 'aria-label': `Sign out ${s.client || 'session'} from ${datetime(s.created_at)}`,
            onclick: async () => {
              try { await api(`/me/sessions/${s.id}`, { method: 'DELETE' }); toast('Signed out'); rerender(); } catch (e) { toast(e.message); }
            },
          }, 'Sign out'))))))),
    others.length > 1 ? h('button', {
      class: 'btn', type: 'button',
      onclick: async () => {
        if (await confirmDialog('Sign out everywhere else?', `${others.length} other sessions will end.`, 'Sign out others')) {
          for (const s of others) await api(`/me/sessions/${s.id}`, { method: 'DELETE' }).catch(() => {});
          toast('Other sessions ended');
          rerender();
        }
      },
    }, 'Sign out all other sessions') : null);
}

async function trusted(rerender) {
  const list = await api('/me/trusted-browsers');
  if (!list.length) return h('p', { class: 'muted', text: 'No trusted browsers. Choose "Trust this browser" when entering a code to skip two-factor for 30 days.' });
  return h('div', { class: 'table-scroll', tabindex: '0', role: 'region', 'aria-label': 'Scrollable table' },
    h('table', { class: 'data' },
      h('caption', { class: 'sr-only', text: 'Trusted browsers' }),
      h('thead', {}, h('tr', {}, ['Browser', 'Trusted since', 'Until', ''].map((t) => h('th', { scope: 'col', text: t })))),
      h('tbody', {}, list.map((b) => h('tr', {},
        h('td', { text: b.client || 'Unknown browser' }),
        h('td', { text: datetime(b.created_at) }),
        h('td', { text: datetime(b.expires_at) }),
        h('td', {}, h('button', {
          class: 'btn small', type: 'button', 'aria-label': `Stop trusting ${b.client || 'browser'}`,
          onclick: async () => {
            try { await api(`/me/trusted-browsers/${b.id}`, { method: 'DELETE' }); toast('Browser no longer trusted'); rerender(); } catch (e) { toast(e.message); }
          },
        }, 'Forget')))))));
}

export async function renderAccount(ctx, rerender) {
  const [sess, trust] = await Promise.all([sessions(ctx, rerender), trusted(rerender)]);
  return [
    title('Account'),
    section('Profile', profileForm(ctx)),
    section('Password', passwordForm(ctx, rerender)),
    section('Two-factor authentication', twoFactor(ctx, rerender)),
    section('Sessions', sess),
    section('Trusted browsers', trust),
  ];
}
