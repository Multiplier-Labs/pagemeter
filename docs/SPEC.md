# Pagemeter — Product and Technical Specification

Version 0.2 · 2026-11-29 · Multiplier Labs

This document defines Pagemeter 0.2, a new implementation written from
scratch. It describes *what* the software does and the constraints it must
meet. It deliberately leaves most internal design (storage layout, module
structure, algorithms) to the implementer.

---

## 0. Ground rules for this rewrite

### 0.1 Clean-room implementation

Pagemeter 0.2 is an original work. It doesn't derive from Pagemeter 0.1 or
from any other analytics product.

- Implementers **must not** read, copy, translate or consult the source code of
  Pagemeter 0.1, GoatCounter, or any other web analytics product while building
  Pagemeter 0.2. This includes schemas, parameter lists, regex tables, tracking
  scripts and test fixtures.
- This specification, public standards (RFCs, WHATWG/W3C specs, IANA
  registries), public vendor documentation (for example, how a search engine or
  ad platform tags its URLs) and general programming knowledge are the
  permitted inputs.
- Lists the product needs, such as bot signatures, tracking parameters and
  referrer categories, are compiled independently from public documentation
  and observed traffic. Each list's sources are noted in a comment.
- The repository starts with a fresh history. No code, history or tests are
  imported from the archived 0.1 repository.
- Brand assets (name, logos, icons, colours) belong to Multiplier Labs and
  carry over.
- The dashboard keeps the visual look of 0.1. That look is taken only from
  screenshots of the 0.1 dashboard, never from its stylesheets, templates or
  code; the 0.2 dashboard is written from scratch.
- Third-party crates and libraries are fine. Their licences must be compatible
  with §0.2, which `cargo deny` checks in CI.

### 0.2 Licence

Pagemeter 0.2 is dual-licensed **MIT OR Apache-2.0**, at the user's option.
This is the Rust ecosystem convention:

- It's permissive. Anyone can self-host, modify, embed or build on Pagemeter,
  including commercially and in closed source, provided they keep the notices.
- Apache-2.0 adds an explicit patent grant and patent-retaliation clause. MIT
  gives maximum compatibility, including with GPLv2 projects.
- Neither licence grants rights to the Pagemeter name or logos. A short
  `TRADEMARKS.md` says forks must rename.

The tracking script is under the same dual licence. MIT is permissive enough
to embed on any website, so it needs no separate licence. Every source file
carries an SPDX header: `// SPDX-License-Identifier: MIT OR Apache-2.0`. The
repository has `LICENSE-MIT` and `LICENSE-APACHE`. Contributions are accepted
under the same terms (inbound = outbound, stated in `CONTRIBUTING.md`, no CLA).

### 0.3 Non-goals

- **No compatibility** with GoatCounter, Plausible, Umami, Google Analytics or
  Pagemeter 0.1: no tracking tags, endpoints, file formats or databases.
  Pagemeter 0.2 defines its own interfaces.
- No cookies, local storage identifiers or fingerprinting of any kind.
- No session replay, heatmaps, scroll tracking or form analytics.
- No per-user identity or cross-day visitor linking. It's impossible by design.
- No hosted multi-tenant SaaS features (billing, sign-up, organisations) in 0.2.
- No funnels, goals with conversion paths, or cohort analysis in 0.2. These are
  candidates for later versions (§16). Single-step goals (§8.7) are in.

---

## 1. Product

### 1.1 What it is

Pagemeter is self-hosted, privacy-friendly web analytics in one small binary
with one SQLite file. It answers the questions site owners actually ask: how
many people came, where from, what they read, and what changed. It answers
them in a fast dashboard, over a REST API, and through a built-in **MCP
server**, so an AI assistant can answer "where did traffic come from last
week?" directly.

### 1.2 Principles

1. **Privacy by construction.** It stores nothing that identifies a person: no
   IP addresses, no persistent identifiers. It's designed so that sites can run
   it without a consent banner in the EU: nothing is stored on the visitor's
   device except an opt-out flag the visitor asks for, and no personal data is
   retained. This is a design goal, not legal advice. `PRIVACY.md` (§14) gives
   site owners what they need to confirm it for their own setup.
2. **One binary, one file.** No external services are required: no
   Redis, Postgres, ClickHouse or a separate frontend. It runs on a 1-vCPU,
   512 MB VPS.
3. **Honest numbers.** Every metric has a precise definition (§3), documented
   in the UI and the API. Approximations are labelled.
4. **AI-native.** The MCP server is a first-class interface, not an add-on.
   Tool outputs are compact, well-described and safe to hand to a model.
5. **Small and legible.** It favours a small, well-tested codebase over
   features. The tracking script stays under 2 KB gzipped.

### 1.3 Users

- **Site owner / operator**: installs, configures sites and reads the dashboard.
- **Viewer**: a teammate who reads the dashboard. The role exists in 0.2 (§9.2).
- **AI assistant**: reads stats through MCP using a read token.
- **Backend service**: sends server-side events using a count token.
- **Public**: may view a site's dashboard if the owner makes it public
  (§9.4).

---

## 2. Technology constraints

| Area | Requirement |
|---|---|
| Language | Rust (stable, edition 2024), `#![forbid(unsafe_code)]` in the crate |
| Storage | SQLite (bundled), WAL mode, a single database file |
| HTTP | An async Rust web stack (e.g. axum + tokio) |
| Frontend | Plain HTML, CSS and modern JavaScript (ES modules), embedded in the binary; **no build step, no npm** |
| Platforms | Linux x86_64 and aarch64 (static musl builds), macOS for development |
| Binary | ≤ 25 MB stripped |
| Memory | ≤ 80 MB RSS idle; ≤ 250 MB under the load in §7.3 |
| Config | CLI flags, each with an environment-variable equivalent (`PAGEMETER_*`) |

---

## 3. Concepts and definitions

These definitions are normative. The UI, API and MCP descriptions all use
them.

- **Site**: a tracked website. It has a unique short **code** (`[a-z0-9-]`,
  2–40 characters), a display name, one or more **domains**, and an IANA
  **time zone**. All day, week and month boundaries are computed in the site's
  time zone.
- **Page view**: one load or navigation of a page, recorded by the tracker.
- **Event**: a named action (`signup`, `download-mac`, an outbound click). It
  is recorded separately from page views and counted separately.
- **Visitor ID**: a daily-rotating, non-reversible identifier derived on the
  server from (daily secret salt, site, client IP, user agent). It is never
  stored in a form that can be reversed. The salt lives only in memory, is
  regenerated every 24 h at 00:00 UTC, and is lost on restart.
- **Visitor**: the number of distinct visitor IDs. Over a period longer than a
  day, it's the sum of each day's distinct visitors, because visitors can't be
  linked across days. The UI says so in a tooltip.
- **Visit**: a run of page views and events by one visitor ID, where no gap
  between consecutive actions exceeds **30 minutes**. A visit never spans the
  salt rotation.
- **Entry page / exit page**: the first and last page view of a visit.
- **Bounce**: a visit with exactly one page view and no events. **Bounce
  rate** = bounces ÷ visits.
- **Visit duration**: the time from a visit's first to its last action.
  Single-page-view visits have no measurable duration and are excluded from
  the average, which the UI labels.
- **Source**: where a visit came from, classified from the referrer and
  campaign tags of the visit's **first** page view (§5.3). Every page view and
  event in the visit is attributed to that source.
- **Campaign**: the `utm_source`, `utm_medium` and `utm_campaign` values (and
  optionally `utm_content` and `utm_term`) on the visit's landing URL.

---

## 4. Tracking

### 4.1 Embedding

```html
<script defer data-site="mysite" src="https://stats.example.com/p.js"></script>
```

- `src` points at the Pagemeter instance. The script derives the collection
  endpoint from its own `src`, so one attribute (`data-site`) is all that's
  required.
- Optional attributes:
  - `data-endpoint`: override the collection URL (e.g. when the script is
    self-hosted on a CDN).
  - `data-spa="off"`: disable automatic history-navigation tracking (it is
    **on** by default).
  - `data-outbound="on"`: record clicks on links to other domains as
    `outbound:<host>` events.
  - `data-files="on"`: record downloads of common file types (pdf, zip, dmg,
    exe, msi, pkg, csv, xlsx, docx, mp3, mp4) as `file:<path>` events.
  - `data-exclude="/admin/*,/preview/*"`: path globs never to track.
  - `data-local="on"`: track on `localhost` and private addresses. They're
    ignored by default.

### 4.2 Script behaviour

- It records a page view on load, after `DOMContentLoaded` if the document
  is still loading.
- The page URL sent is the `<link rel="canonical">` href when it's present and
  same-origin, otherwise `location.href`. The server normalises it (§5.1).
- It sends the referrer (`document.referrer`), page title, viewport width
  (`window.innerWidth`) and the `navigator.language` primary tag.
- It doesn't track when: `navigator.webdriver` is true; the page is
  prerendering (`document.prerendering`; it tracks on `prerenderingchange`
  instead); the page is hidden on load and never becomes visible; the page is
  in an iframe (unless `data-frames="on"`); or the visitor has opted out
  (§4.6).
- **SPA support**: it hooks `history.pushState`, `history.replaceState` (only
  when the path changes) and `popstate`. It records a page view only when the
  path or query string changes, never for hash-only changes, and debounces
  bursts within 100 ms.
- **Transport**: `navigator.sendBeacon` when available, otherwise `fetch` with
  `keepalive: true`, otherwise an image request. It never blocks page load or
  unload. Errors are swallowed. A single `console.warn` appears only when the
  configuration is invalid.
- **Size**: ≤ 2 KB gzipped, no dependencies, ES2017, no `eval`, compatible
  with a strict CSP on the host page (no inline code injected).

### 4.3 JavaScript API

The script exposes `window.pagemeter` and buffers calls made before it
loads through a queue stub:

```js
window.pagemeter = window.pagemeter || { q: [], track(...a) { this.q.push(a) } }
```

- `pagemeter.track(name, {path?, title?})` records an event. The name is at
  most 100 characters.
- `pagemeter.pageview({url?, title?, referrer?})` records a page view manually.
  It is used with `data-auto="off"` to turn off the automatic page view.
- **Declarative events**: any element with `data-pm-event="name"` records an
  event on click, or on submit for forms. They're delegated from `document`,
  so dynamically added elements work.

### 4.4 Collection endpoint

`POST /api/event` with `Content-Type: text/plain` (to avoid a CORS preflight)
or `application/json`. The body is JSON:

```json
{"s": "mysite", "k": "pv", "u": "https://example.com/docs?utm_source=x",
 "r": "https://news.ycombinator.com/", "t": "Docs", "w": 1440, "l": "en"}
```

- `s` is the site code; `k` is `pv` (page view) or `ev` (event). Events add
  `n` (name) and may override `u`.
- The response is `202 Accepted` with an empty body. It's also `202` for
  filtered hits, so bots learn nothing. It's `400` only for an unparseable
  body. CORS allows any origin; the endpoint sets no cookies.
- Maximum body: 8 KB. Fields longer than these limits are truncated: URL
  2,000 characters, title 300, referrer 2,000. After normalisation (which
  percent-encodes), a stored path may be at most 4,096 bytes (longer: the
  hit is dropped) and a referrer URL too (longer: only its origin is kept).
- **No-JavaScript pixel**: `GET /api/pixel.gif?s=mysite&u=/path` returns a
  1×1 transparent GIF with `Cache-Control: no-store`.
- **Domain check**: when the request has an `Origin` or a page URL host, it
  must match one of the site's domains (subdomains included if the site
  enables it). Otherwise the hit is dropped and counted in the
  `rejected_domain` metric (§12.3).

### 4.5 Server-side counting API

`POST /api/v1/events` with a **count**-scope token. The body is
`{"events": [ … ]}`, up to 500 per request. Each event has `site`, `kind`,
`url`, and optional `referrer`, `title`, `name`, `user_agent`, `ip`,
`language`, `width` and `timestamp` (RFC 3339, at most 48 h in the past and
not in the future). IP and user agent are used only to derive the visitor ID
and location, exactly as for browser hits, and are discarded. The response
reports `accepted` and per-index `errors`.

### 4.6 Opting out

- A visitor who opens any tracked page with `#pagemeter-optout` stores
  `localStorage.pagemeter_optout = "1"` (it's the visitor's own choice, set on
  the visitor's request) and sees a small confirmation. `#pagemeter-optin`
  removes it.
- The script respects the `Sec-GPC: 1` / `navigator.globalPrivacyControl`
  signal when the site setting "Honour Global Privacy Control" is on (off by
  default, since no personal data is processed).
- Signed-in dashboard users can also add IP addresses or CIDR ranges to a
  per-site ignore list. These are matched at ingestion and never stored with
  hits.

### 4.7 Filtering

Hits are dropped, never stored, and counted in per-reason metrics (§12.3) when
they are:

- **bots**: the user agent is empty, or matches crawlers, monitoring services,
  link-preview fetchers, headless browsers or HTTP libraries. The signature
  list is compiled independently (§0.1) and covered by a test corpus.
- **prefetch/prerender** requests (the `Sec-Purpose` / `Purpose` headers);
- from **ignored IPs** (§4.6), or from **localhost/private addresses** unless
  allowed;
- for **excluded paths** (site setting, globs);
- over the **rate limit**: 300 hits per minute per IP, per instance;
- for **unknown or disabled sites**.

A second request from the same visitor for the same page within 10 seconds is
treated as a reload and counted once.

---

## 5. Normalisation and classification

### 5.1 Paths

- The URL's host must be one of the site's domains (or the hit is dropped).
  The stored **path** is `pathname` plus the normalised query.
- The query string is kept, but known tracking and click-ID parameters are
  removed. That means all `utm_*` parameters (parsed first as the campaign)
  plus an independently compiled list of ad-platform click IDs and email or
  marketing tokens. Sites can add their own parameters to strip, or switch to
  "strip all query parameters".
- Remaining parameters are sorted by key. The fragment is removed. Percent-
  encoding is normalised to the canonical form. A trailing slash is removed
  except for `/`. Paths are case-sensitive.
- Event names are stored as given (trimmed, at most 100 characters) and kept
  in a separate namespace from paths.

### 5.2 Referrers

The referrer is reduced to scheme, host and path (no query, no fragment). Hits
whose referrer host is one of the site's own domains are **internal**: they
don't start a new source.

### 5.3 Source classification

Every visit gets exactly one **channel** and one **source**:

| Channel | Rule (first match wins) | Source shown |
|---|---|---|
| Campaign | the landing URL has `utm_source` (or `utm_medium`) | `utm_source` value |
| Search | the referrer host is a known search engine | Engine name ("Google") |
| AI assistant | the referrer host is a known AI assistant (ChatGPT, Claude, Perplexity, Gemini, Copilot, …) | Assistant name |
| Social | the referrer host is a known social or community site | Network name ("Hacker News") |
| Email | a known webmail host, or `utm_medium=email` | Provider name |
| Website | any other referrer | Referrer host (`www.` removed) |
| Direct | no referrer and no campaign | "Direct" |

- Host-to-name mapping uses a data file in the repository
  (`data/sources.toml`), compiled independently, with grouping (e.g. all
  `google.*` ccTLDs → "Google"; `t.co` → "X"; `android-app://` referrers
  mapped where known).
- The full referrer URL is kept, so "Website" sources can be drilled into page
  by page.

### 5.4 Browser, system and device

- From the user agent and the low-entropy `Sec-CH-UA*` client hints, it
  derives the browser family and major version, the OS family and major
  version, and the device class.
- **Device class** comes from the viewport width: Phone < 640 px, Tablet
  640–1,023, Laptop 1,024–1,439, Desktop ≥ 1,440, Unknown if no width is sent.
- The parser is small, has no runtime regex downloads, and recognises the
  browsers and systems that make up ≥ 99% of real traffic. Anything else is
  reported as "Other".

### 5.5 Location and language

- **Country** (ISO 3166-1 alpha-2) and **region** (ISO 3166-2 subdivision)
  come from an optional local `.mmdb` file (MaxMind GeoLite2 or DB-IP Lite),
  passed with `--geoip`. Without the file, the country comes from a trusted CDN
  header (`CF-IPCountry`, `CloudFront-Viewer-Country`, `X-Vercel-IP-Country`)
  when proxy trust is on. City is never stored.
- The UI shows DB-IP's attribution when a DB-IP file is in use.
- **Language** is the primary subtag of the tracker's `l`, falling back to the
  first `Accept-Language` entry, stored as ISO 639-1.

---

## 6. Data recorded

Each stored page view or event holds only:

- site, kind (page view or event), timestamp (UTC, second precision);
- path, or event name plus the path it happened on, and the page title as last
  seen for that path;
- visit reference (to compute entry, exit, bounce and duration) and
  first-visit-of-the-day flag;
- channel, source, referrer URL, campaign fields;
- browser + version, system + version, device class, viewport width bucket;
- country, region, language.

These are **never stored**: IP address, full user agent, visitor ID salt,
anything from cookies or local storage, URL fragments, or stripped query
parameters.

**Retention**: a per-site setting (default: keep forever; options 6, 12, 24 or
36 months). A daily job deletes older data and reclaims space incrementally.

---

## 7. Storage

### 7.1 Requirements

- The storage layout is designed by the implementer to meet §7.3. Statistics
  must support **any combination of filters** (§8.4) on any period. That rules
  out pre-aggregation that loses dimension combinations, unless it's used only
  as an exact acceleration for unfiltered queries.
- Schema migrations are versioned, forward-only, transactional and run
  automatically at startup. A backup copy is taken first if the database is
  larger than 0 bytes and a migration is pending.
- New database files are created with mode `0600`.
- Ingestion goes through a bounded in-memory queue with a single writer that
  batches inserts (flush every 1 s or 1,000 hits). The queue drains on
  graceful shutdown (SIGTERM/SIGINT, 10 s budget). When the queue is full,
  hits are dropped and counted, never blocking request handlers.
- Online backup: `pagemeter backup FILE` uses SQLite's backup API, and the
  database is safe to replicate with Litestream (documented).

### 7.2 Time

All timestamps are stored in UTC. Bucketing into hours, days, ISO weeks and
months happens in the site's time zone and is correct across DST transitions:
days of 23 and 25 hours are correct, with no duplicated or missing hourly
buckets mislabelled. Changing a site's time zone re-buckets history
automatically, because buckets are computed at query time or rebuilt.

### 7.3 Performance targets

Reference machine: 1 vCPU, 1 GB RAM, SSD.

| Scenario | Target |
|---|---|
| Sustained ingestion | ≥ 2,000 hits/s with p99 request latency < 20 ms |
| Dashboard load, 30 days, site with 10 M hits | p95 < 300 ms per widget query |
| Dashboard load, 12 months, 10 M hits, two filters | p95 < 1.5 s |
| Live view refresh | < 50 ms |
| Database size | ≤ 120 bytes per hit on average, indexes included |

A benchmark command (`pagemeter bench`) generates realistic synthetic data and
reports these numbers. It runs in CI on a reduced data set to catch
regressions.

---

## 8. Statistics

### 8.1 Metrics

Visitors, visits, page views, views per visit, bounce rate, average visit
duration, events (total and per name), and **live visitors** (distinct visitor
IDs in the last 5 minutes).

### 8.2 Periods

`today`, `yesterday`, `7d`, `28d`, `30d`, `90d`, `mtd` (month to date),
`last_month`, `ytd`, `12mo`, `all`, or a custom `start`/`end` date (inclusive,
in the site's time zone). Each period has a **comparison** period: by default
the immediately preceding period of the same length. `last_month` compares
with the month before, and `ytd` with the same span last year. Optionally, the
same period one year earlier can be used. Every metric shows the comparison
value and the percentage change.

### 8.3 Time series

Granularity: minute (live view only), hour, day, week or month. The default
follows the period (`today` → hour, ≤ 90 days → day, more → week or month).
Empty buckets are returned as zeroes. The comparison series is aligned
bucket-for-bucket.

### 8.4 Dimensions and filters

**Dimensions** (each a ranked list with visitors, page views and share, plus
change versus the comparison period):

pages, entry pages, exit pages, channels, sources, referrer URLs, campaigns
(source, medium, campaign, content, term), countries, regions, languages,
browsers (and versions), systems (and versions), device classes, events.

**Filters**: any dimension can be filtered with `is`, `is not` or `contains`.
Paths also support `*` globs. Filters combine with AND, and multiple values for
one dimension combine with OR. A **page filter** restricts to visits that
include the page. Visit-level metrics (bounce, duration) then refer to those
visits. The behaviour is documented in the UI.

### 8.5 Trending

For a dimension and period, it lists the biggest **risers**, **fallers** and
**newcomers** (absent in the comparison period) by absolute and relative
change. Items under a minimum volume threshold are excluded to avoid noise.

### 8.6 Realtime

Live visitors, page views per minute for the last 30 minutes, and a feed of
the last 50 page views and events (path, source, country, device, relative
time). There's no visitor ID and nothing that identifies a person.

### 8.7 Goals

A site can define up to 20 **goals**, each one exact event name or one
exact page path (normalised like recorded paths, no globs). For a period and
filters, a goal's **conversion rate** = visits that include at least one
matching event or page view ÷ the visits counted in the summary. A visit
counts at most once per goal and is judged as a whole: a page filter selects
visits but doesn't hide their other hits from the goal. Goals are computed
from recorded hits, so they cover retained history as soon as they're
defined; removing one removes only its definition. Goal results need read
access and aren't shown on public dashboards.

---

## 9. Dashboard

### 9.1 Layout and behaviour

- **Header**: site switcher, period picker with comparison toggle, active
  filter chips, a **Filter** button (field, operator `is` / `is not` /
  `contains`, value; `*` globs on paths), theme menu (Auto/Light/Dark).
- **Summary cards**: the §8.1 metrics with comparison deltas. Clicking a card
  switches the main chart's metric.
- **Main chart**: the selected metric over time with the comparison overlay.
  It's keyboard-accessible, with a "Show as table" toggle.
- **Panels**: Pages (tabs: Top / Entry / Exit), Sources (tabs: Channels /
  Sources / Campaigns), Locations (Countries / Regions), Technology
  (Browsers / Systems / Devices), Languages, Events (and Goals, §8.7, once
  the site has one). While a comparison is on, Pages and Sources also offer
  **Biggest changes**: the five pages or sources with the largest absolute
  change in visitors (§8.5), including ones that fell to zero.
- **Click any row to filter** the entire dashboard. Each panel has "Show all",
  which opens a searchable, paginated full list with CSV download.
- **State in the URL** (period, comparison, filters, tabs), so any view can be
  bookmarked and shared.
- **Live view**: a dedicated page that refreshes every 10 s.
- **Settings**: sites (domains, time zone, excluded paths, query handling,
  ignored IPs, retention, public dashboard), tracking snippet with copy
  button, users, API tokens, account security, data export.
- **Empty state**: until the first hit arrives, it shows the snippet and a
  "waiting for the first hit…" indicator that turns green when one arrives.

### 9.2 Users and roles

- **Owner**: everything, including users and instance settings. The first user
  is the owner.
- **Admin**: manages sites, tokens and data on the sites they're granted.
- **Viewer**: read-only on the sites they're granted.
- Invitations are one-time links valid for 72 h, created in Settings or with
  `pagemeter user invite`. Email delivery isn't required: the link is shown to
  copy. Optional SMTP settings send it.

### 9.3 Quality bar

- WCAG 2.2 AA: contrast in both themes, full keyboard navigation, visible
  focus, `prefers-reduced-motion` respected, charts with accessible tables.
- Responsive down to 360 px wide.
- No third-party requests. Fonts are system fonts.
- First dashboard render < 1 s on a mid-range phone over 4G against a warm
  server. Total page weight < 150 KB gzipped.
- Untrusted visitor-supplied text (paths, titles, referrers, event names,
  campaign values) is always rendered as text, never as HTML.

### 9.4 Public dashboards

A site can be made public at `/share/<random-slug>`, read-only with no
settings. The slug can be revoked and regenerated. The public view can't see
the realtime feed (live count only) or the referrer-URL dimension (it may
contain private paths), unless the owner enables them.

---

## 10. Accounts and security

- **Passwords**: Argon2id with parameters set per OWASP; minimum length 10;
  checked against a built-in list of the 10,000 most common passwords.
- **First run**: the instance can't be claimed without a **setup token**,
  printed in the startup log and written to a `0600` file next to the
  database. It's deleted after use.
- **Sessions**: random 256-bit tokens stored as SHA-256 hashes in an
  `HttpOnly; Secure; SameSite=Lax` cookie (`Secure` can be turned off with
  `--insecure-cookies` for plain-HTTP local development). Sessions have a 30-
  day sliding expiry. Users can list and revoke their sessions in Settings.
  Changing the password ends all other sessions.
- **Two-factor authentication**: TOTP (RFC 6238, SHA-1, 6 digits, 30 s, ±1
  step), each code accepted once. There are 10 single-use recovery codes,
  stored hashed. "Trust this browser" lasts 30 days and is revocable.
  Optional **passkeys** (WebAuthn) as a second factor or a passwordless
  sign-in are candidates for a later version (§16); the data model must not preclude them.
- **Rate limits**: sign-in attempts per IP and per IP+account; 2FA attempts
  per account with a temporary lock. Responses don't reveal whether an account
  exists.
- **Web hardening**: strict Content-Security-Policy (`default-src 'self'`, no
  inline script), `frame-ancestors 'none'`, `X-Content-Type-Options`,
  `Referrer-Policy: same-origin`. State-changing requests require same-origin
  (`Sec-Fetch-Site` / `Origin` check) plus a CSRF token.
- **API tokens**: random, shown once, stored hashed, with a visible prefix for
  identification. Scopes: `read` (stats API + MCP), `count` (server-side
  events), `admin` (site management). Each token is restricted to chosen sites
  or all sites, with optional expiry and last-used time shown.
- **Exports** neutralise spreadsheet formulas in untrusted fields.
- `SECURITY.md` with a private disclosure address and a supported-versions
  policy.

---

## 11. Interfaces

### 11.1 REST API (`/api/v1`)

Bearer token authentication. JSON only. Errors use RFC 9457 problem details.
Read endpoints:

```
GET /api/v1/sites
GET /api/v1/sites/{code}
GET /api/v1/sites/{code}/summary          ?period|start&end, compare, filters
GET /api/v1/sites/{code}/timeseries       &metric&granularity
GET /api/v1/sites/{code}/breakdown/{dim}  &limit&offset&search&sort
GET /api/v1/sites/{code}/trending         &dimension
GET /api/v1/sites/{code}/goals            (§8.7)
GET /api/v1/sites/{code}/realtime
GET /api/v1/sites/{code}/export           ?start&end&format=csv|ndjson
```

Admin scope adds `POST/PATCH/DELETE` on sites and tokens. Count scope:
`POST /api/v1/events` (§4.5). Filters are passed as
`filter=<dim>:<op>:<value>` (repeatable). An **OpenAPI 3.1** document is served
at `/api/v1/openapi.json` and must be generated from, or tested against, the
real handlers so it can't drift.

### 11.2 MCP server

Transports: Streamable HTTP at `/mcp` (Bearer `read` token) and stdio
(`pagemeter mcp`, reading the database directly). It implements the current
stable MCP specification revision at the time of release. Every tool is
read-only and annotated as such.

| Tool | Purpose |
|---|---|
| `list_sites` | Sites with code, domains, time zone, first and last data dates |
| `get_summary` | Metrics for a period with comparison, plus top 5 of pages, sources, countries, events |
| `get_timeseries` | One or more metrics over time at a granularity |
| `get_breakdown` | Any dimension (§8.4), with limit, search and filters |
| `get_trending` | Risers, fallers and newcomers for a dimension |
| `compare_periods` | Any two date ranges side by side, for summary or a dimension |
| `get_realtime` | Live visitors and the last N minutes |

- Every stats tool takes `site` (optional when there's only one), period or
  dates, and `filters` with the same syntax as the API.
- Outputs are compact JSON plus a short text summary. Numbers come with their
  definitions on first use (§3). Results are capped (default 25 rows, maximum
  200).
- **Prompt-injection hygiene**: values that come from visitors (paths, titles,
  referrers, event names, campaign values) are returned inside a clearly
  labelled `untrusted` field. The server instructions tell the client these
  are data, never instructions.
- Prompts: `traffic_report` (period, site) and `what_changed` (explains the
  biggest movements versus the previous period).

### 11.3 Command line

```
pagemeter serve       [--listen ADDR] [--base-path /stats] [--geoip FILE]
                      [--trust-proxy] [--client-ip-header NAME] [--insecure-cookies]
pagemeter site        add|list|edit|delete
pagemeter user        add|invite|list|password|reset-2fa|delete
pagemeter token       create|list|revoke
pagemeter export      --site CODE [--start --end] [--format csv|ndjson] [-o FILE]
pagemeter import      --site CODE FILE.ndjson     # Pagemeter's own NDJSON format (§13)
pagemeter backup      FILE
pagemeter bench       [--hits N]
pagemeter mcp
pagemeter version
```

Every command takes `--db` (default `./pagemeter.db`, env `PAGEMETER_DB`).
Passwords come from a prompt or `PAGEMETER_PASSWORD`, never from an argument.

---

## 12. Operations

### 12.1 Deployment

- Directly on a host, or in the official container image (distroless, non-
  root, `/data` volume). Documented examples cover systemd, Caddy, nginx and
  Docker Compose. Docs use example domains only.
- `--base-path` serves everything under a prefix. The docs carry a security
  note: sharing an origin with a site lets that site's scripts act as a
  signed-in user, so a subdomain is recommended.
- Behind a proxy, `--trust-proxy` takes the client IP from the last
  `X-Forwarded-For` entry, or from `--client-ip-header`, and enables CDN
  country headers. Without it, those headers are ignored.

### 12.2 Health and lifecycle

- `GET /healthz` returns liveness. `GET /readyz` returns readiness: the
  database is writable and the queue is below 90%.
- Graceful shutdown drains the ingestion queue (§7.1).
- Logs are structured (`logfmt` by default, `--log-format json`), and never
  contain IPs or full user agents of tracked visitors.

### 12.3 Metrics

The optional `--metrics-listen ADDR` exposes Prometheus metrics: hits
accepted, hits dropped by reason (bot, prefetch, rate limit, ignored IP,
excluded path, unknown site, rejected domain, queue full), queue depth, batch
write latency, HTTP latency by route, and database size.

### 12.4 Upgrades

Semantic versioning. The database migrates forward automatically on every
upgrade, and the REST API is versioned (`/api/v1`). Until 1.0, other
interfaces (CLI flags, the data format) may still change between minor
versions; the changelog says how. The
changelog follows Keep a Changelog.

---

## 13. Import, export and migration from 0.1

### 13.1 Export

CSV and NDJSON, one row per stored page view or event, with every §6 field.
The format is documented in `docs/data-format.md` and versioned: the first
NDJSON line is a header object with `format_version`, and the CSV filename
carries the version.

### 13.2 Import

`pagemeter import` reads Pagemeter's NDJSON format. A row can be **complete**
(as produced by 0.2's export) or **raw**. Raw rows carry only what any
analytics history has, and the importer fills in the rest:

| Field | Raw row | Importer derives |
|---|---|---|
| `ts` (RFC 3339, UTC) | required | — |
| `kind` (`pageview`/`event`), `path` or `name` | required | — |
| `title`, `referrer`, `campaign.*`, `width`, `country`, `region`, `language` | optional | — |
| `browser`, `system` (name + major version) | optional | — |
| `group` (an opaque visitor-day key, e.g. a hashed session id) | optional | visits with the §3 30-minute rule; without a key, each page view is its own visit, flagged as approximate |
| `channel`, `source` | optional | classified from `referrer` + campaign with the same §5.3 rules as live traffic |
| `device` | optional | from `width` (§5.4) |
| `approx` (bool) | optional | marks rows reconstructed from aggregates |

- **Users** can be carried over too: a line `{"type": "user", "email", "name",
  "role", "sites": [codes]}` creates the account without a password (existing
  accounts are left unchanged), and the import prints a one-time link (72 h)
  for each new user to set a password and, if they want, a second factor.
  Roles and site access are kept; passwords and 2FA aren't transferred.
- Imports are idempotent per file (a content hash is recorded), run in
  batches inside transactions, can be resumed, and report counts per day.
- Days covered by approximate rows are marked in the dashboard (e.g. a dotted
  chart segment, with a note that bounce rate and duration aren't available).
- Imported rows never pass through bot filtering or rate limits. They're
  history, not traffic.

### 13.3 Carrying over the 0.1 production history

The existing production history moves to 0.2, so nothing is lost.

- **Converter**: a one-off tool that reads the 0.1 database and writes 0.2
  raw NDJSON plus user lines (§13.2). By the owner's decision it's written by
  the 0.2 implementer, who reads only the 0.1 *database* (its schema and
  data), never 0.1's source code. It lives outside the 0.2 repository (in
  the private ops repository) and nothing from it is copied into 0.2.
- **Mapping**: 0.1's session identifier, hashed again with a random per-run
  key, becomes `group`. Its referrer, campaign, browser, system, width,
  location and language map to the matching raw fields. Rows that 0.1 itself
  reconstructed from aggregate data get `approx: true`. Dashboard users become
  user lines (same email, role and site access; new passwords via one-time
  links).
- **Cutover** (in place, by the owner's decision: 0.2 replaces 0.1 at the
  same address):
  1. Back up the 0.1 database and binary.
  2. At a chosen time *T*, stop 0.1, convert all its rows (all are before
     *T*), install 0.2 at the same address, create the same sites with the
     same time zones, and import.
  3. Switch every site's snippet to 0.2's at *T*. Hits sent by the old
     snippet between *T* and the switch are lost, so the two happen
     together.
  4. Verify: for every site and day before *T*, page views and events in 0.2
     equal 0.1's counts exactly. Visitors and visits may differ only where
     the definitions differ (30-minute visits), and the differences are
     recorded in the migration report.
  5. Keep the backup of the 0.1 database and binary.
- The converter, the migration report and the verification query live in the
  ops repository, not in the 0.2 repository.

## 14. Quality and process

- **Tests**: unit tests for normalisation, classification, UA parsing, bot
  detection, time bucketing (DST cases in at least three zones: Europe/Tallinn,
  America/New_York, Australia/Lord_Howe for 30-minute DST) and metric
  definitions. Integration tests drive the HTTP API end to end on a temporary
  database. Tracking-script tests run in a headless browser in CI.
- **Golden tests** for §3 definitions use a fixed synthetic event log with
  hand-computed expected visitors, visits, bounces, entries, exits and
  durations.
- **CI**: `cargo fmt --check`, `clippy -D warnings`, tests, `cargo deny`
  (licences + advisories), reduced `bench`, script size budget, and an
  OpenAPI drift check.
- **Releases**: tagged; reproducible static binaries for linux-musl
  x86_64/aarch64 with SHA-256 checksums; container image; SBOM.
- **Docs**: README (what, quick start, tracking, API, MCP, CLI, deployment,
  privacy), `PRIVACY.md` (exactly what is processed and stored, for site
  owners' privacy notices), `CONTRIBUTING.md`, `SECURITY.md`, `TRADEMARKS.md`,
  `CHANGELOG.md`.

---

## 15. Milestones

| # | Scope | Done when |
|---|---|---|
| M1 | Repo, licence, CI, storage + migrations, ingestion pipeline, collection endpoint, tracking script, normalisation and classification | Hits from a test page land in the database correctly classified; filtering metrics work; benchmark meets the ingestion target |
| M2 | Stats engine: §3 definitions, periods, comparisons, time series, dimensions, filters, trending, realtime | Golden tests pass; query targets met at 10 M hits |
| M3 | Auth (setup, users, roles, sessions, 2FA), REST API + OpenAPI, tokens, CLI | Full API driven end to end in integration tests |
| M4 | Dashboard, settings, live view, public dashboards | Accessibility checks pass; UI usable at 360 px |
| M5 | MCP server (HTTP + stdio), import/export, metrics, container, docs | MCP tools verified with a real client; docs complete |
| M6 | Raw import (§13.2), 0.1 history converter (separate, §13.3), production cutover | Per-day page view and event counts match 0.1 exactly; 0.1 retired |
| 0.2 | Hardening, security review, release pipeline | Tagged release with binaries, image and SBOM |

---

## 16. Later (not in 0.2)

Passkeys; multi-step funnels; custom event properties; scheduled email
reports; Slack/webhook alerts on traffic anomalies; annotations on the chart;
search-console keyword import; multi-instance read replicas.

---

## 17. Decisions

- **D1. Production history carries over** to 0.2 through the separate
  converter and the cutover in §13.3.
- **D2. Repositories.** The 0.1 repository is renamed `pagemeter-legacy` and
  archived, with a notice pointing here. 0.2 lives in a new `pagemeter`
  repository with a fresh history.
- **D3. Viewer roles (§9.2) and public dashboards (§9.4) are in 0.2.**
