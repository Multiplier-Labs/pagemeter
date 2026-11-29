// SPDX-License-Identifier: MIT OR Apache-2.0
// The REST API client. Cookie-authenticated requests that change state send
// the session's CSRF token (SPEC §10).

export const base = document.documentElement.dataset.base || '';

let csrf = '';
export function setCsrf(token) { csrf = token || ''; }

export class ApiError extends Error {
  constructor(status, problem) {
    super((problem && (problem.detail || problem.title)) || `Request failed (${status})`);
    this.status = status;
    this.problem = problem;
  }
}

/** Listeners for "the session ended" (401 outside the auth endpoints). */
const unauthorized = new Set();
export function onUnauthorized(f) { unauthorized.add(f); }

/**
 * api('/sites', {method: 'POST', body: {...}, params: {period: '7d', filter: [...]}})
 * Returns the parsed JSON (or null for 204).
 */
export async function api(path, { method = 'GET', body, params, signal } = {}) {
  let url = `${base}/api/v1${path}`;
  if (params) {
    const q = new URLSearchParams();
    for (const [k, v] of Object.entries(params)) {
      if (v === undefined || v === null || v === '') continue;
      if (Array.isArray(v)) v.forEach((x) => q.append(k, x));
      else q.append(k, String(v));
    }
    const qs = q.toString();
    if (qs) url += `?${qs}`;
  }
  const headers = { Accept: 'application/json' };
  if (body !== undefined) headers['Content-Type'] = 'application/json';
  if (method !== 'GET' && csrf) headers['X-CSRF-Token'] = csrf;
  const resp = await fetch(url, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
    credentials: 'same-origin',
    signal,
  });
  if (resp.status === 204) return null;
  const type = resp.headers.get('Content-Type') || '';
  const data = type.includes('json') ? await resp.json().catch(() => null) : null;
  if (!resp.ok) {
    if (resp.status === 401 && !path.startsWith('/auth/') && !path.startsWith('/share/')) {
      unauthorized.forEach((f) => f());
    }
    throw new ApiError(resp.status, data);
  }
  return data;
}

/** The URL of a dashboard page. */
export function href(path) { return `${base}${path}`; }
