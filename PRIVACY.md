# Privacy

This document describes exactly what Pagemeter processes and stores, so
site owners can describe it accurately in their own privacy notice.

Pagemeter is designed so that sites can run it without a consent banner:
nothing is stored on a visitor's device (except an opt-out flag the visitor
asks for), and no personal data is retained. **That is a design goal, not
legal advice.** Whether your use needs consent depends on your jurisdiction,
your configuration and what else your site does; check with your own
advisers.

## Visitors of tracked sites

### What the tracking script does

- Sends a page view when a page loads (and on in-app navigations), and
  events you define. The request contains: the site code, the page URL (the
  canonical URL if the page declares one on the same origin), the referrer,
  the page title, the viewport width, the browser's primary language tag,
  and for events the event name.
- Sets **no cookies** and stores **nothing** in the browser, with one
  exception: a visitor who opens a tracked page with `#pagemeter-optout`
  gets `localStorage.pagemeter_optout = "1"`, at their own request, so they
  stay opted out. `#pagemeter-optin` removes it.
- Doesn't run for automated browsers, prerendered pages that are never
  shown, pages hidden from the start, pages in frames (unless enabled), or
  opted-out visitors.
- Optionally honours Global Privacy Control (`Sec-GPC: 1`): a per-site
  setting, off by default.

### What the server processes in memory only

These are used while handling a request and **never written to disk or
logs**:

- **IP address and user agent**: combined with the site and a secret salt
  into a **visitor ID** (a keyed BLAKE3 hash). The salt is random, kept only
  in memory, replaced every day at 00:00 UTC and lost on restart, so the ID
  can't be reversed and can't link a visitor across days. Visitor IDs are
  never stored; they only group page views into visits while the server
  runs.
- The IP address is also used to look up the **country and region** (from
  a local GeoIP file, if configured, or a trusted CDN header), to apply the
  site's ignored IP ranges, to ignore local addresses, and for rate
  limiting (300 hits per minute per IP, counters held in memory for a
  minute).
- The user agent is also used to detect bots and to derive the browser and
  operating system family and major version.

### What is stored

For each page view or event, and nothing else:

| Field | Notes |
|---|---|
| Site, kind (page view or event), time | UTC, to the second |
| Page path | Path and query; known tracking and click-ID parameters, all `utm_*` parameters and the URL fragment are removed (sites can strip all parameters) |
| Page title | As last seen for that path |
| Event name | For events |
| Visit reference | Groups the page views and events of one visit (no gap over 30 minutes) |
| "First time today" flags | Whether the hit starts its visit, whether the visit is the visitor's first of the day, and whether it's the visitor's first view of that page, first time sending that event, or first visit from that source/campaign/entry page that day. These make visitor counts possible without storing any visitor identifier. |
| Channel and source | E.g. "Search" / "Google", derived from the referrer and campaign tags of the visit's first page view |
| Referrer URL | Scheme, host and path only (no query or fragment) |
| Campaign | `utm_source`, `utm_medium`, `utm_campaign`, `utm_content`, `utm_term` |
| Browser, operating system | Family and major version, e.g. "Firefox 133", "macOS 10" |
| Device class and viewport width | Phone, tablet, laptop or desktop; the width rounded down to 50 px |
| Country, region, language | ISO codes; the region is a subdivision such as `EE-37`; city is never stored |

**Never stored**: IP addresses, full user agents, visitor IDs or the salt,
cookies or anything from browser storage, URL fragments, stripped query
parameters.

### Retention

Per site: keep forever (the default) or 6, 12, 24 or 36 months. A daily job
deletes older data. Deleting a site deletes all its data.

### Logs

Logs never contain visitors' IP addresses or user agents.

## Users of the dashboard

For people who sign in to Pagemeter (owners, admins and viewers):

- **Account**: email address, display name, role and which sites they can
  access.
- **Password**: an Argon2id hash only.
- **Two-factor authentication**: the TOTP secret while it's enabled, the
  last used code step (so each code works once), and SHA-256 hashes of
  unused recovery codes.
- **Sessions**: a SHA-256 hash of the session token, a CSRF token, a summary
  of the browser and system (for example "Firefox on Linux", not the user
  agent and not the IP address), and creation, last-use and expiry times.
  Sessions expire 30 days after last use and can be revoked in Settings.
- **Trusted browsers** ("skip two-factor for 30 days"): a token hash and the
  same browser summary.
- **Invitations and password links**: the invited email address, role and
  sites, a token hash, and expiry (72 hours).
- **API tokens**: a hash, a short visible prefix, the name, scopes, sites,
  expiry and last-used time.
- The dashboard remembers the chosen colour theme in the user's own browser
  (`localStorage`), and sets two cookies: the session cookie (`HttpOnly`,
  `Secure`, `SameSite=Lax`) and, if chosen, the trusted-browser cookie.

Sign-in rate limits keep counters per IP address in memory only.

## Text for your privacy notice

Adapt as needed:

> We use Pagemeter, a self-hosted analytics tool, to count visits to this
> site. It doesn't use cookies or store anything on your device, and it
> doesn't store your IP address or any identifier for you. When you visit a
> page, we record the page, the referring site, campaign tags in the link,
> your browser and operating system (name and major version), device type
> and screen width (approximately), country and region, and language.
> Visits are counted with a temporary code derived from your IP address and
> browser that is changed every day and never stored, so we can't recognise
> you across days. The data stays on our own server
> [and is deleted after N months]. To opt out, open
> `https://example.com/#pagemeter-optout`.
