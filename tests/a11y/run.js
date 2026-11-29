// SPDX-License-Identifier: MIT OR Apache-2.0
// Injected into dashboard pages by tests/a11y.rs (with axe-core). Waits for
// the app to render, runs axe and a horizontal-overflow check, and writes
// the JSON result into <pre id="a11y-result"> for `--dump-dom` to capture.

(function () {
  'use strict';

  var MAX_WAIT = 10000; // ms before giving up on "rendered"
  var QUIET = 1500; // ms without DOM changes once rendered
  var started = Date.now();
  var lastMutation = Date.now();

  // Script errors and error messages the app shows: a page that renders its
  // heading but fails to load data must fail the check too.
  var errors = [];
  window.addEventListener('error', function (e) { errors.push('uncaught: ' + (e.message || e)); });
  window.addEventListener('unhandledrejection', function (e) { errors.push('unhandled rejection: ' + (e.reason && e.reason.message || e.reason)); });
  function shownErrors() {
    var out = errors.slice();
    var els = document.querySelectorAll('#app .error-text, #app [role="alert"]');
    for (var i = 0; i < els.length; i++) {
      var t = (els[i].textContent || '').trim();
      if (t) out.push('shown: ' + t);
    }
    return out;
  }

  new MutationObserver(function () { lastMutation = Date.now(); })
    .observe(document.documentElement, { subtree: true, childList: true, attributes: true, characterData: true });

  // Rendered: a heading inside the app (every view and auth page has one).
  function rendered() {
    var app = document.getElementById('app');
    return !!(app && app.querySelector('h1'));
  }

  function describe(el) {
    var s = el.tagName.toLowerCase();
    if (el.id) s += '#' + el.id;
    var cls = typeof el.className === 'string' ? el.className.trim() : '';
    if (cls) s += '.' + cls.split(/\s+/).slice(0, 3).join('.');
    return s;
  }

  function overflow() {
    var width = document.documentElement.clientWidth;
    var wide = [];
    var all = document.body.getElementsByTagName('*');
    for (var i = 0; i < all.length && wide.length < 20; i++) {
      var el = all[i];
      if (el.id === 'a11y-result') continue;
      var r = el.getBoundingClientRect();
      if (r.width === 0 && r.height === 0) continue;
      var style = getComputedStyle(el);
      if (style.position === 'fixed' || style.visibility === 'hidden') continue;
      if (r.right > width + 1 || r.left < -1) {
        // Report the outermost offender only.
        var parent = el.parentElement;
        var pr = parent && parent.getBoundingClientRect();
        if (!pr || (pr.right <= width + 1 && pr.left >= -1)) {
          wide.push({ element: describe(el), left: Math.round(r.left), right: Math.round(r.right) });
        }
      }
    }
    return {
      scroll_width: document.documentElement.scrollWidth,
      viewport_width: width,
      overflows: document.documentElement.scrollWidth > width,
      elements: wide,
    };
  }

  function finish(result) {
    result.errors = shownErrors();
    var pre = document.createElement('pre');
    pre.id = 'a11y-result';
    pre.hidden = true;
    pre.textContent = JSON.stringify(result);
    document.body.appendChild(pre);
  }

  function run(ready) {
    if (typeof axe === 'undefined') {
      finish({ ready: ready, error: 'axe-core not loaded' });
      return;
    }
    axe.run(document, {
      runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] },
      resultTypes: ['violations'],
      exclude: [['#a11y-result']],
    }).then(function (res) {
      finish({
        ready: ready,
        url: location.pathname + location.search,
        title: document.title,
        dark: matchMedia('(prefers-color-scheme: dark)').matches,
        violations: res.violations.map(function (v) {
          return {
            id: v.id,
            impact: v.impact,
            help: v.help,
            nodes: v.nodes.slice(0, 8).map(function (n) {
              return { target: n.target.join(' '), summary: (n.failureSummary || '').split('\n').slice(0, 3).join(' ') };
            }),
          };
        }),
        overflow: overflow(),
      });
    }, function (err) {
      finish({ ready: ready, error: String(err) });
    });
  }

  // `#a11y-click=<selector>`: once rendered, click that element (to open a
  // dialog, say) and check the page after it settles.
  var clickSel = location.hash.indexOf('#a11y-click=') === 0 ? decodeURIComponent(location.hash.slice(12)) : null;

  function tick() {
    var now = Date.now();
    var ok = rendered();
    if (ok && clickSel && now - lastMutation >= QUIET) {
      var target = document.querySelector(clickSel);
      if (!target) errors.push('a11y-click: no element matches ' + clickSel);
      else target.click();
      clickSel = null;
      started = now;
      lastMutation = now;
      setTimeout(tick, 100);
      return;
    }
    if ((ok && now - lastMutation >= QUIET) || now - started >= MAX_WAIT) {
      run(ok);
      return;
    }
    setTimeout(tick, 100);
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', function () { setTimeout(tick, 100); });
  } else {
    setTimeout(tick, 100);
  }
})();
