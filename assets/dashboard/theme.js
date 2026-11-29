// SPDX-License-Identifier: MIT OR Apache-2.0
// Applies the saved theme before first paint (a classic script, so it runs
// before the page renders; CSP-safe because it's a file, not inline code).
try {
  var t = localStorage.getItem('pm-theme');
  if (t === 'light' || t === 'dark') document.documentElement.dataset.theme = t;
} catch (e) {}
