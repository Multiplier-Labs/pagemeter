// SPDX-License-Identifier: MIT OR Apache-2.0
// Pagemeter tracker, docs/SPEC.md §4
((w, d, n, L, H) => {
  const S = d.currentScript, A = k => S && S.tagName == 'SCRIPT' && S.getAttribute('data-' + k), on = k => A(k) == 'on'
  const site = A('site')
  if (!site) return console.warn('pagemeter: no data-site')
  const pm = w.pagemeter = w.pagemeter || {}, q = pm.q || []
  const E = (o, t, f) => o.addEventListener(t, f, true)
  const ep = new URL(A('endpoint') || 'api/event', S.src).href, px = new URL('pixel.gif', ep)
  const K = 'pagemeter_optout', path = () => L.pathname + L.search, auto = A('auto') != 'off'
  const ex = (A('exclude') || '').split(',').map(g => g.trim()).filter(g => g).map(g =>
    RegExp('^' + g.replace(/[.+?^${}()|[\]\\]/g, '\\$&').replace(/\*/g, '.*') + '$'))
  const off = n.webdriver || (w != w.top && !on('frames')) || (!on('local') && (L.protocol == 'file:' ||
    /^(localhost|\[::1\]|(127|10)(\.\d+){3}|(192\.168|172\.(1[6-9]|2\d|3[01]))(\.\d+){2})$|\.localhost$/.test(L.hostname)))
  const ls = (f, ...a) => { try { return localStorage[f](...a) } catch (e) {} }

  const opt = () => { // §4.6
    const h = L.hash, o = h == '#pagemeter-optout', e = d.createElement('div')
    if (!o && h != '#pagemeter-optin') return
    o ? ls('setItem', K, '1') : ls('removeItem', K)
    e.textContent = (ls('getItem', K) == '1') == o ? 'Pagemeter: opted ' + (o ? 'out' : 'in') : 'Pagemeter: not saved'
    e.style.cssText = 'position:fixed;bottom:0;background:#000;color:#fff'
    d.documentElement.append(e)
    setTimeout(() => e.remove(), 5e3)
  }

  const send = o => {
    try {
      if (off || ls('getItem', K) == '1' || ex.some(r => r.test(new URL(o.u).pathname))) return
      o.s = site
      o.w = w.innerWidth
      o.l = (n.language || '').split('-')[0]
      if (n.globalPrivacyControl) o.g = 1
      for (const k in o) if (o[k] == null || o[k] === '') delete o[k]
      const b = JSON.stringify(o)
      if (n.sendBeacon && n.sendBeacon(ep, b)) return
      if (w.fetch) return fetch(ep, { method: 'POST', body: b, keepalive: true }).catch(() => {})
      new Image().src = px + '?' + new URLSearchParams(o)
    } catch (e) {}
  }

  const abs = u => new URL(u, L).href
  const url = () => {
    try {
      const c = d.querySelector('link[rel=canonical]').href
      if (new URL(c).origin == L.origin) return c
    } catch (e) {}
    return L.href
  }
  let last, cur = path(), tm, done

  const pageview = pm.pageview = o => {
    o = o || {}
    const u = o.url ? abs(o.url) : url()
    send({ k: 'pv', u, r: o.referrer != null ? o.referrer : last || d.referrer, t: o.title || d.title })
    last = u
  }
  const track = pm.track = (m, o) => {
    o = o || {}
    m = String(m || '').trim().slice(0, 100)
    if (m) send({ k: 'ev', n: m, u: o.path ? abs(o.path) : url(), t: o.title || d.title })
  }

  // SPA: path/query changes only, debounced
  if (auto && A('spa') != 'off') {
    const nav = () => {
      clearTimeout(tm)
      tm = setTimeout(() => path() != cur && (cur = path(), pageview()), 100)
    }
    for (const m of ['pushState', 'replaceState']) {
      const f = H[m]
      H[m] = function (...a) { nav(); return f.apply(this, a) }
    }
    E(w, 'popstate', nav)
  }

  E(d, 'click', e => {
    const t = e.target
    if (!t.closest) return
    const x = t.closest('[data-pm-event]'), a = t.closest('a[href]')
    if (x && x.tagName != 'FORM') track(x.getAttribute('data-pm-event'))
    if (!a || !/^https?:$/.test(a.protocol)) return
    if (a.hostname != L.hostname) on('outbound') && track('outbound:' + a.hostname)
    else if (on('files') && /\.(pdf|zip|dmg|exe|msi|pkg|csv|xlsx|docx|mp3|mp4)$/i.test(a.pathname))
      track('file:' + a.pathname)
  })
  E(d, 'submit', e => track(e.target.getAttribute('data-pm-event')))
  E(w, 'hashchange', opt)

  // No page view while prerendering or hidden
  const start = () => {
    if (done || d.prerendering || d.hidden) return
    done = 1
    if (auto) pageview()
    q.splice(0).forEach(a => track(...a))
  }
  E(d, 'prerenderingchange', start)
  E(d, 'visibilitychange', start)
  opt()
  d.readyState == 'loading' ? E(d, 'DOMContentLoaded', start) : start()
})(window, document, navigator, location, history)
