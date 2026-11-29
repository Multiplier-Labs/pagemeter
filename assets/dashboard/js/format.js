// SPDX-License-Identifier: MIT OR Apache-2.0
// Number, date and name formatting.

const locale = navigator.language || 'en';
const nf = new Intl.NumberFormat(locale);
const compact = new Intl.NumberFormat(locale, { notation: 'compact', maximumFractionDigits: 1 });
const pct = new Intl.NumberFormat(locale, { style: 'percent', maximumFractionDigits: 1 });

export function number(n) {
  if (n === null || n === undefined || Number.isNaN(n)) return '–';
  return Math.abs(n) >= 10000 ? compact.format(n) : nf.format(Math.round(n * 100) / 100);
}
export function exact(n) { return n === null || n === undefined ? '–' : nf.format(n); }
export function percent(x) { return x === null || x === undefined ? '–' : pct.format(x); }

export function duration(secs) {
  if (secs === null || secs === undefined) return '–';
  const s = Math.round(secs);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${s % 60}s`;
  return `${Math.floor(m / 60)}h ${m % 60}m`;
}

/** Format a metric value by its name. */
export function metric(name, v) {
  if (name === 'bounce_rate') return percent(v);
  if (name === 'visit_duration') return duration(v);
  if (name === 'views_per_visit') return v === null || v === undefined ? '–' : (Math.round(v * 100) / 100).toLocaleString(locale);
  return number(v);
}

/** "2026-11-29" → a Date at local noon (avoids zone shifts). */
export function parseDate(d) {
  const [y, m, day] = d.split('-').map(Number);
  return new Date(y, m - 1, day, 12);
}

const dayFmt = new Intl.DateTimeFormat(locale, { month: 'short', day: 'numeric' });
const dayYearFmt = new Intl.DateTimeFormat(locale, { month: 'short', day: 'numeric', year: 'numeric' });

export function day(d) { return dayFmt.format(parseDate(d)); }
export function dayYear(d) { return dayYearFmt.format(parseDate(d)); }

/** "Oct 31 – Nov 29, 2026" */
export function range(start, end) {
  if (!start) return '';
  if (start === end) return dayYear(start);
  const sameYear = start.slice(0, 4) === end.slice(0, 4);
  return `${sameYear ? day(start) : dayYear(start)} – ${dayYear(end)}`;
}

let regionNames;
let languageNames;
try { regionNames = new Intl.DisplayNames([locale], { type: 'region' }); } catch (e) { regionNames = null; }
try { languageNames = new Intl.DisplayNames([locale], { type: 'language' }); } catch (e) { languageNames = null; }

export function country(code) {
  if (!code) return 'Unknown';
  try { return (regionNames && regionNames.of(code)) || code; } catch (e) { return code; }
}

export function language(code) {
  if (!code) return 'Unknown';
  try { return (languageNames && languageNames.of(code)) || code; } catch (e) { return code; }
}

/** A flag emoji for a country code (decorative). */
export function flag(code) {
  if (!code || code.length !== 2) return '';
  return String.fromCodePoint(...[...code.toUpperCase()].map((c) => 0x1f1a5 + c.charCodeAt(0)));
}

export function relativeSeconds(s) {
  if (s < 60) return `${s}s ago`;
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  return `${Math.floor(s / 3600)}h ago`;
}

export function datetime(unix) {
  if (!unix) return '–';
  return new Date(unix * 1000).toLocaleString(locale, { dateStyle: 'medium', timeStyle: 'short' });
}
