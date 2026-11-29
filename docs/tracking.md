# Tracking

## The snippet

```html
<script defer data-site="blog" src="https://stats.example.com/p.js"></script>
```

`data-site` is the site's code. The script sends hits to `api/event` next
to its own URL, so with `--base-path /stats` the snippet uses
`https://stats.example.com/stats/p.js` and nothing else changes.

Optional attributes:

| Attribute | Effect |
|---|---|
| `data-endpoint="https://…/api/event"` | Send hits elsewhere (when the script is served from a CDN) |
| `data-spa="off"` | Don't track history navigations (on by default) |
| `data-auto="off"` | No automatic page view; call `pagemeter.pageview()` yourself |
| `data-outbound="on"` | Clicks on links to other hosts as `outbound:<host>` events |
| `data-files="on"` | Downloads of pdf, zip, dmg, exe, msi, pkg, csv, xlsx, docx, mp3, mp4 as `file:<path>` events |
| `data-exclude="/admin/*,/preview/*"` | Paths (globs) never to track |
| `data-local="on"` | Also track on localhost and private addresses |
| `data-frames="on"` | Also track inside iframes |

What the script sends: the page URL (the `<link rel="canonical">` URL when
it's on the same origin), the referrer, the title, the viewport width and
the browser's primary language. It sets no cookies and stores nothing,
works with a strict Content-Security-Policy (it injects no inline code),
and is under 2 KB gzipped. It doesn't track automated browsers,
prerendered pages until they're shown, pages hidden from the start, framed
pages, or opted-out visitors. Page views in single-page apps are recorded
when the path or query changes (never for hash changes), debounced by
100 ms.

## Events

```js
pagemeter.track('signup')
pagemeter.track('download', { path: '/downloads' })   // record on another path
pagemeter.pageview({ url: '/checkout/step-2', title: 'Checkout' })
```

Calls made before the script loads are queued if you add the stub first:

```html
<script>window.pagemeter = window.pagemeter || { q: [], track(...a) { this.q.push(a) } }</script>
```

(That stub is inline code; if your CSP forbids inline scripts, put it in a
file of your own.)

Markup events, delegated from the document so dynamic elements work:

```html
<a href="/pricing" data-pm-event="pricing-click">Pricing</a>
<form data-pm-event="newsletter-signup">…</form>   <!-- recorded on submit -->
```

Event names are at most 100 characters.

## Without JavaScript

```html
<img src="https://stats.example.com/api/pixel.gif?s=blog&u=/path" alt="" width="1" height="1">
```

Parameters: `s` (site), `u` (path or URL; defaults to the `Referer`),
`r` (referrer), `t` (title).

## Server-side

Backends can send page views and events with a `count` token; see
[api.md](api.md#server-side-counting).

## Opting out

- A visitor who opens any tracked page with `#pagemeter-optout` is opted
  out in that browser (the script stores `pagemeter_optout` in
  `localStorage` at their request) and sees a short confirmation (or "not
  saved" when the browser blocks storage for the site).
  `#pagemeter-optin` reverses it. Link to it from your privacy notice.
- Per site, "Honour Global Privacy Control" drops hits from browsers that
  send GPC (off by default, since no personal data is processed).
- Per site, IP addresses and CIDR ranges can be ignored (for example your
  office); they're matched when hits arrive and never stored.

## What gets dropped

Hits are dropped, never stored, and counted in the metrics when they come
from bots, crawlers, link-preview fetchers, headless browsers and HTTP
libraries; are prefetch or prerender requests; come from ignored or (unless
allowed) local addresses; are for excluded paths; exceed 300 hits per minute
from one IP; are for unknown or disabled sites; or come from a page or
`Origin` outside the site's domains. A repeat of the same page by the same
visitor within 10 seconds counts once.
