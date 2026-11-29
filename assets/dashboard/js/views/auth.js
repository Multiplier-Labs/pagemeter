// SPDX-License-Identifier: MIT OR Apache-2.0
// Sign-in pages: sign in (with the second factor), claim a new instance, and
// one-time invitation and password links (SPEC §10).

import { api, base, setCsrf } from '../api.js';
import { field, h, mount } from '../dom.js';

const PASSWORD_HINT = 'At least 10 characters. Common passwords and your email address aren’t accepted.';

/**
 * POST JSON to an auth endpoint. Unlike api(), this keeps the status and the
 * Retry-After header, so rate-limit messages can say how long to wait.
 */
async function post(path, body, csrf) {
  const headers = { Accept: 'application/json', 'Content-Type': 'application/json' };
  if (csrf) headers['X-CSRF-Token'] = csrf;
  let resp;
  try {
    resp = await fetch(`${base}/api/v1${path}`, {
      method: 'POST',
      headers,
      body: JSON.stringify(body),
      credentials: 'same-origin',
    });
  } catch (e) {
    return { status: 0, data: null, retryAfter: null };
  }
  const data = await resp.json().catch(() => null);
  const retry = Number(resp.headers.get('Retry-After'));
  return { status: resp.status, data, retryAfter: Number.isFinite(retry) && retry > 0 ? retry : null };
}

/** A user-facing message for a failed auth request. */
function failure(r, rejected) {
  if (r.status === 0) return 'Can’t reach the server. Check your connection and try again.';
  if (r.status === 401) return rejected;
  if (r.status === 429) {
    const minutes = r.retryAfter ? Math.max(1, Math.ceil(r.retryAfter / 60)) : null;
    return minutes
      ? `Too many attempts. Try again in ${minutes} minute${minutes === 1 ? '' : 's'}.`
      : 'Too many attempts. Try again in a few minutes.';
  }
  if (r.status === 403) return 'Your session changed. Reload the page and try again.';
  return (r.data && (r.data.detail || r.data.title)) || `Something went wrong (${r.status}).`;
}

/** The shared page frame: theme button, brand, card with an h1. */
function page(root, title, themeButton, ...content) {
  const h1 = h('h1', { tabindex: '-1', text: title });
  const main = h('main', { id: 'main', class: 'auth' },
    h('div', { class: 'brand' }, h('img', { src: `${base}/assets/brand/logo.svg`, alt: '' }), 'Pagemeter'),
    h('div', { class: 'card stack' }, h1, ...content));
  mount(root,
    h('div', { class: 'auth-top' }, themeButton ? themeButton() : null),
    main);
  h1.focus({ preventScroll: true });
  return main;
}

/** An error line announced to screen readers. */
function alertLine() {
  return h('p', { class: 'form-error', role: 'alert' });
}

/** Run `work` with the form's submit button disabled. */
async function busy(form, work) {
  const btn = form.querySelector('button[type="submit"]');
  if (btn) btn.disabled = true;
  form.setAttribute('aria-busy', 'true');
  try {
    await work();
  } finally {
    if (btn) btn.disabled = false;
    form.removeAttribute('aria-busy');
  }
}

function input(attrs) {
  return h('input', { required: true, ...attrs });
}

function passwordFields() {
  const pw = input({ type: 'password', autocomplete: 'new-password', minlength: '10', maxlength: '1024' });
  const again = input({ type: 'password', autocomplete: 'new-password' });
  return {
    pw,
    again,
    nodes: [field('Password', pw, PASSWORD_HINT), field('Repeat the password', again)],
    /** An error message, or null when the two match and are long enough. */
    check() {
      if ([...pw.value].length < 10) return 'The password must be at least 10 characters long.';
      if (pw.value !== again.value) return 'The passwords don’t match.';
      return null;
    },
  };
}

// Second factor ----------------------------------------------------------------

/** The second-factor step. `csrf` is the pending session's CSRF token. */
function secondFactorStep(root, { csrf, onSignedIn, themeButton, onStartOver }) {
  const code = input({
    type: 'text', inputmode: 'numeric', autocomplete: 'one-time-code', autocapitalize: 'off',
    spellcheck: 'false', maxlength: '20',
  });
  const trust = h('input', { type: 'checkbox', id: 'pm-trust' });
  const error = alertLine();
  const form = h('form', { novalidate: true },
    field('Authentication code', code,
      'The 6-digit code from your authenticator app, or one of your recovery codes.'),
    h('div', { class: 'field' }, h('label', { class: 'check', for: 'pm-trust' }, trust, 'Trust this browser for 30 days')),
    error,
    h('div', { class: 'row' },
      h('button', { class: 'btn primary', type: 'submit', text: 'Verify' }),
      onStartOver ? h('button', { class: 'linkish', type: 'button', onclick: onStartOver, text: 'Start over' }) : null));
  form.addEventListener('submit', (e) => {
    e.preventDefault();
    const value = code.value.trim();
    if (!value) {
      error.textContent = 'Enter the code from your authenticator app.';
      code.focus();
      return;
    }
    busy(form, async () => {
      error.textContent = '';
      const r = await post('/auth/login/2fa', { code: value, trust_browser: trust.checked }, csrf);
      if (r.status === 200 && r.data) {
        setCsrf(r.data.csrf_token);
        await onSignedIn(r.data);
        return;
      }
      error.textContent = failure(r, 'That code isn’t valid. Codes can be used once; wait for the next one.');
      code.select();
      code.focus();
    });
  });
  page(root, 'Two-factor authentication', themeButton,
    h('p', { class: 'muted', text: 'Your account has two-factor authentication turned on.' }),
    form);
}

// Sign in ------------------------------------------------------------------------

export async function renderLogin(root, { onSignedIn, secondFactor, themeButton }) {
  const email = input({ type: 'email', autocomplete: 'email', autocapitalize: 'off', spellcheck: 'false' });
  const password = input({ type: 'password', autocomplete: 'current-password' });
  const error = alertLine();
  const form = h('form', { novalidate: true },
    field('Email', email),
    field('Password', password),
    error,
    h('button', { class: 'btn primary', type: 'submit', text: 'Sign in' }));
  form.addEventListener('submit', (e) => {
    e.preventDefault();
    if (!email.value.trim() || !password.value) {
      error.textContent = 'Enter your email address and password.';
      (email.value.trim() ? password : email).focus();
      return;
    }
    busy(form, async () => {
      error.textContent = '';
      const r = await post('/auth/login', { email: email.value.trim(), password: password.value });
      if (r.status === 200 && r.data) {
        if (r.data.second_factor_required) {
          setCsrf(r.data.csrf_token);
          secondFactorStep(root, {
            csrf: r.data.csrf_token,
            onSignedIn,
            themeButton,
            onStartOver: () => renderLogin(root, { onSignedIn, themeButton }),
          });
        } else {
          await onSignedIn(null);
        }
        return;
      }
      error.textContent = failure(r, 'Email or password is incorrect.');
      password.value = '';
      password.focus();
    });
  });
  // A second-factor step left half-done (for example after a reload) can't be
  // finished without its CSRF token; signing in again replaces that session.
  const note = secondFactor
    ? h('p', { class: 'notice', role: 'status', text: 'Sign in again to finish two-factor authentication.' })
    : null;
  page(root, 'Sign in', themeButton, note, form);
}

// Setup ----------------------------------------------------------------------------

export async function renderSetup(root, { onSignedIn, themeButton }) {
  const token = input({ type: 'text', autocomplete: 'off', autocapitalize: 'off', spellcheck: 'false' });
  const name = h('input', { type: 'text', autocomplete: 'name', maxlength: '200' });
  const email = input({ type: 'email', autocomplete: 'email', autocapitalize: 'off', spellcheck: 'false' });
  const pw = passwordFields();
  const error = alertLine();
  const form = h('form', { novalidate: true },
    field('Setup token', token,
      'Printed in the server log at startup, and saved in the .setup-token file next to the database.'),
    field('Your name', name),
    field('Email', email),
    ...pw.nodes,
    error,
    h('button', { class: 'btn primary', type: 'submit', text: 'Create owner account' }));
  form.addEventListener('submit', (e) => {
    e.preventDefault();
    const problem = !token.value.trim() ? 'Enter the setup token.'
      : !email.value.trim() ? 'Enter your email address.'
        : pw.check();
    if (problem) {
      error.textContent = problem;
      return;
    }
    busy(form, async () => {
      error.textContent = '';
      const r = await post('/auth/setup', {
        setup_token: token.value.trim(), name: name.value.trim(), email: email.value.trim(), password: pw.pw.value,
      });
      if (r.status === 201 && r.data) {
        setCsrf(r.data.csrf_token);
        await onSignedIn(r.data);
        return;
      }
      error.textContent = failure(r, 'That setup token isn’t right. Copy it again from the log or the file.');
    });
  });
  page(root, 'Set up Pagemeter', themeButton,
    h('p', { class: 'muted', text: 'Create the owner account for this instance.' }),
    form);
}

// Invitation and password links --------------------------------------------------

export async function renderInvite(root, { token, onSignedIn, themeButton }) {
  let info;
  try {
    info = await api(`/auth/invites/${encodeURIComponent(token)}`);
  } catch (e) {
    page(root, 'Link not valid', themeButton,
      h('p', { text: e.status === 404
        ? 'This link has expired or was already used. Ask for a new one.'
        : `The link couldn’t be checked: ${e.message}` }),
      h('p', {}, h('a', { href: `${base}/login`, 'data-route': '/login', text: 'Go to sign in' })));
    return;
  }
  const isInvite = info.kind === 'invite';
  const name = isInvite ? h('input', { type: 'text', autocomplete: 'name', maxlength: '200' }) : null;
  const pw = passwordFields();
  const error = alertLine();
  const form = h('form', { novalidate: true },
    h('input', { type: 'email', autocomplete: 'username', value: info.email, hidden: true, readonly: true, 'aria-hidden': 'true', tabindex: '-1' }),
    name ? field('Your name', name) : null,
    ...pw.nodes,
    error,
    h('button', { class: 'btn primary', type: 'submit', text: isInvite ? 'Create account' : 'Set password' }));
  form.addEventListener('submit', (e) => {
    e.preventDefault();
    const problem = pw.check();
    if (problem) {
      error.textContent = problem;
      return;
    }
    busy(form, async () => {
      error.textContent = '';
      const body = { password: pw.pw.value };
      if (name && name.value.trim()) body.name = name.value.trim();
      const r = await post(`/auth/invites/${encodeURIComponent(token)}`, body);
      if (r.status === 200 && r.data) {
        // Accounts with two-factor authentication still have to pass it.
        let status = null;
        try { status = await api('/auth/status'); } catch (err) { status = null; }
        if (status && status.second_factor_required) {
          setCsrf(r.data.csrf_token);
          secondFactorStep(root, { csrf: r.data.csrf_token, onSignedIn, themeButton });
          return;
        }
        setCsrf(r.data.csrf_token);
        await onSignedIn(r.data);
        return;
      }
      error.textContent = failure(r, 'This link has expired or was already used. Ask for a new one.');
    });
  });
  page(root, isInvite ? 'Set up your account' : 'Set a new password', themeButton,
    h('p', { class: 'muted', text: isInvite
      ? `You’ve been invited as ${info.role === 'admin' ? 'an' : 'a'} ${info.role}. Choose a password for ${info.email}.`
      : `Choose a new password for ${info.email}.` }),
    form);
}
