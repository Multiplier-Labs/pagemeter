// SPDX-License-Identifier: MIT OR Apache-2.0
// View state lives in the URL (period, comparison, filters, tabs, chart
// metric), so any view can be bookmarked and shared (SPEC §9.1).

import { base } from './api.js';

const listeners = new Set();

/** Call `f` on every navigation (links, back/forward, state changes). */
export function onChange(f) { listeners.add(f); return () => listeners.delete(f); }

function notify() { listeners.forEach((f) => f()); }
window.addEventListener('popstate', notify);

/** The dashboard path without the base path, e.g. "/settings/sites". */
export function path() {
  const p = location.pathname;
  return (base && p.startsWith(base) ? p.slice(base.length) : p) || '/';
}

export function params() { return new URLSearchParams(location.search); }

/** Go to a dashboard path (with optional query). */
export function go(to, { replace = false } = {}) {
  const url = `${base}${to}`;
  if (replace) history.replaceState(null, '', url);
  else history.pushState(null, '', url);
  window.scrollTo(0, 0);
  notify();
}

/**
 * Update query parameters on the current page. `changes` maps keys to a
 * value, an array (repeated keys), or null to remove.
 */
export function update(changes, { replace = false } = {}) {
  const q = params();
  for (const [k, v] of Object.entries(changes)) {
    q.delete(k);
    if (v === null || v === undefined || v === '') continue;
    if (Array.isArray(v)) v.forEach((x) => q.append(k, x));
    else q.set(k, String(v));
  }
  const qs = q.toString();
  const url = `${location.pathname}${qs ? `?${qs}` : ''}`;
  if (replace) history.replaceState(null, '', url);
  else history.pushState(null, '', url);
  notify();
}

/** Intercept clicks on same-origin dashboard links for client-side routing. */
export function interceptLinks(root) {
  root.addEventListener('click', (e) => {
    const a = e.target.closest && e.target.closest('a[data-route]');
    if (!a || e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    go(a.dataset.route);
  });
}
