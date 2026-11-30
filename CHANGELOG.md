# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Fixed

- API error responses use `https://pagemeter.org/problems/…` as the problem
  `type` URI; it pointed at the wrong domain (`pagemeter.io`).

## [0.3.0] - 2026-11-29

### Added

- **Goals.** In a site's settings, owners and admins can mark one exact
  event name (`signup`) or page path (`/thanks`) as a goal. The overview's
  Events panel gets a Goals tab with each goal's conversion rate, such as
  "12 of 300 visits · 4%", for the selected period and filters. A visit
  counts once per goal; goals apply to all retained data at once. API:
  `GET/POST /api/v1/sites/{code}/goals`, `DELETE …/goals/{id}`. Not shown
  on public dashboards.
- **Filter button** next to the period picker: choose a field, `is`,
  `is not` or `contains`, and a value (with suggestions; `/docs/*` globs on
  paths). Filters stay in the URL as before.
- **Biggest changes** tab in the Pages and Sources panels while a
  comparison is on: the five pages or sources that gained or lost the most
  visitors (e.g. "/pricing · 250 → 50 · −200"), including ones that dropped
  to zero, with new ones marked.

### Fixed

- Sign-in attempts with an over-long email address or password are refused
  before they reach the rate limiter, and expired rate-limit windows are
  pruned on a timer, so the limiter's memory stays bounded.
- With the in-memory visitor table full, every new visitor's hit rescanned
  the whole table and was then recorded without visit state, slowing
  ingestion and inflating visits for every site. The table is now pruned at
  most every 10 seconds, and under pressure forgets single-action visitors
  last seen over two minutes ago.
- Compaction takes the write lock before reading, so a busy day no longer
  fails it with "database is locked"; a day that fails no longer stops the
  other days from being compacted.
- A segment whose stored row count doesn't fit its data is reported as
  corrupt instead of sizing an allocation.
- Invitation and password links were wrong under `--base-path`: the
  dashboard showed the base path twice and the CLI left it out. Email links
  now include it once whether or not `PAGEMETER_URL` contains it.
- A corrected import file after a failed import re-imported the rows the
  failed run had committed. Files are now checked in full before anything
  is written. Imported rows get live traffic's limits on timestamps and
  text.
- Two simultaneous uses of one invitation or password link could both
  succeed.
- `GET /api/v1/tokens` (and `pagemeter token list`) listed every token twice
  for owners. An admin token limited to some sites could list and revoke
  its creator's tokens for other sites; it now manages only tokens limited
  to its own sites.
- `pagemeter backup` to a path holding a dangling symlink followed it and
  created a world-readable copy; the destination must now be a new file.
- A setup-token file that wasn't private to the database's owner was
  trusted; it's now replaced.
- `pagemeter serve --help` no longer prints the value of
  `PAGEMETER_SMTP_URL`.
- MCP tools no longer return database error text to clients.
- Dashboard: switching period or site before the page had loaded could
  leave a stale page that ignored later clicks; after the first hit on a new
  site, Settings › Sites failed with "Invalid time value"; CSV downloads
  from public dashboards were missing rows; recovery codes could be lost if
  refreshing the account failed right after they were made; the online
  counter kept polling after sign-out; comparison captions read "vs previous
  last 28 days".
- Tracker: the local-address check matched public hosts such as `10.com`;
  markup named `currentScript` could redirect hits; the opt-out
  confirmation appeared even when storage was blocked; `pageview(null)` and
  `track(name, null)` threw.
- Statistics queries that pass their deadline stop: work still waiting
  doesn't start, and every later SQL statement fails, instead of a single
  interrupt that could miss. At most one query per CPU core (2 to 16) runs
  at once.
- The sign-in and public-dashboard rate limiter expires windows one by one
  instead of rescanning its whole table, and once 100,000 keys are tracked
  refuses new ones until windows expire, keeping existing counters.
- The setup token is checked on the file actually read, so it can't be
  swapped between the check and the read. `pagemeter backup` writes the
  copy in a private directory and links it into place, so nothing at the
  destination can redirect it.
- SMTP URLs with more than one `tls` parameter are refused: the mail
  library uses the first, so `?tls=opportunistic&tls=required` could
  send links unencrypted.
- MCP results put browser and system names under `untrusted`, since an
  import can set them to any short phrase.
- Re-importing an export keeps page paths and referrers longer than 2,000
  characters intact instead of cutting them; such raw rows are still cut.

### Changed

- Plain or downgradable SMTP (`smtp://` without `?tls=required`) is refused
  except to a local server.
- Statistics queries stop after 60 seconds (10 on public dashboards), and
  when the client goes away, with `503`. `contains` filter values are
  limited to 200 bytes, and repeated filters to 100 values combined.
- Stored paths and referrer URLs are limited to 4,096 bytes after
  normalisation (longer paths are dropped; longer referrers keep their
  origin).
- Releases: workflow actions are pinned to commits and build tools to
  versions, a release must be tagged on `main` with the version in
  `Cargo.toml`, and the systemd unit ships inside the checksummed archive.
  The install script runs only once fully downloaded, checks `--bin-dir`,
  and refuses `%` in values written to the unit.

## [0.2.3] - 2026-11-29

### Added

- Releases also carry the binaries under version-less names
  (`pagemeter-linux-x86_64.tar.gz`, `pagemeter-linux-aarch64.tar.gz`, each
  with a `.sha256`), so `releases/latest/download/…` links always get the
  newest release.

### Fixed

- The chart's y axis showed fractional labels such as 6.25 and 18.75 for
  whole-number metrics. Counts and durations now get whole-number steps,
  and the axis uses four or five steps so it stays close to the data.

## [0.2.2] - 2026-11-29

### Added

- An install script (`scripts/install.sh`, served at
  `https://pagemeter.org/install.sh` and attached to each release): it
  downloads the release binary for the machine, checks its checksum and
  installs it, and with `--systemd` sets up the service.

### Fixed

- The release workflow's publish step failed downloading the container
  build record; it now downloads only the binaries and the SBOM.
- Dropdown arrows sat flush against the right border in Safari; selects now
  draw their own chevron (light and dark), inset from the edge.

## [0.2.1] - 2026-11-29

### Fixed

- The overview failed to load ("Cannot access 'approx' before
  initialization") for sites with imported approximate days.
- The accessibility test now also fails on script errors and on error
  messages shown in the page, and its data includes an approximate day.

## [0.2.0] - 2026-11-29

The first release of the rewrite (the earlier 0.1 is archived as
`pagemeter-legacy`).

### Added

- M1: SQLite storage with versioned, transactional, forward-only migrations
  (backup taken before a pending migration; new files are mode 0600).
- Ingestion pipeline: bounded queue, single batching writer (1 s / 1,000
  hits), graceful drain on shutdown, daily-rotating in-memory visitor salt,
  30-minute visits, reload deduplication, per-IP rate limiting and filtering
  of bots, prefetches, ignored and local IPs, excluded paths, unknown sites
  and foreign domains.
- Collection endpoint `POST /api/event`, no-JavaScript pixel
  `GET /api/pixel.gif`, tracker script `GET /p.js` (under 2 KB gzipped),
  `/healthz`, `/readyz` and Prometheus metrics on `--metrics-listen`.
- URL normalisation, campaign parsing, tracking-parameter stripping, source
  classification (`data/sources.toml`), user-agent and client-hint parsing,
  bot detection (`data/bots.toml`), country and region lookup.
- CLI: `serve`, `site add|list|edit|delete`, `backup`, `bench`, `version`.
- Daily retention job.
- M2: statistics engine with the §3 definitions: summary metrics with
  comparisons, DST-correct time series (minute to month), breakdowns of
  every §8.4 dimension with search, sorting and pagination, `is` /
  `is_not` / `contains` filters with globs, trending (risers, fallers,
  newcomers) and realtime (live visitors, per-minute views, feed).
- Periods `today` … `all` and custom ranges, with previous-period and
  year-earlier comparisons (§8.2).
- Columnar day segments: closed UTC days are compacted into varint-encoded
  columns (about 30 bytes per hit) and scanned in Rust; a `visits` table
  and per-day "first time" flags make visitor counts additive.
- `pagemeter bench` also generates a year of synthetic traffic and times the
  dashboard's widget queries against the §7.3 targets.
- Golden tests: a hand-computed event log checked against both raw rows and
  compacted segments.
- M3: accounts per §9.2/§10: setup token (logged and in a 0600 file),
  owner/admin/viewer roles with per-site access, Argon2id passwords checked
  against the 10,000 most common, 30-day sliding sessions with CSRF and
  same-origin checks, TOTP with single-use codes, recovery codes and
  "trust this browser", sign-in and 2FA rate limits and lockout, one-time
  invitation and password links (optionally emailed over SMTP).
- REST API `/api/v1` with RFC 9457 problem details and an OpenAPI 3.1
  document generated from the handlers: sites, statistics, account, users,
  invitations, API tokens (read/count/admin scopes, site restrictions,
  expiry) and server-side counting (`POST /api/v1/events`, up to 48 h back).
- CLI: `user add|invite|list|password|reset-2fa|delete`,
  `token create|list|revoke`.
- Security headers: CSP with `frame-ancestors 'none'`, nosniff,
  `Referrer-Policy: same-origin`.
- M4: the dashboard, embedded in the binary with no build step: overview
  (period picker, comparison, filter chips, metric cards, accessible SVG
  chart with a table view, panels with tabs, sparklines, "Show all" with
  search, pagination and CSV), live view, settings (sites, tracking
  snippet, users and invitations, API tokens, account security with TOTP
  QR enrolment), sign-in, setup and invitation pages, light/dark/auto
  themes. Same look as 0.1, rebuilt from screenshots.
- Public dashboards at `/share/<slug>` (revocable; live feed and referrer
  URLs only if enabled).
- Accessibility: axe-core (WCAG 2.0–2.2 A/AA) checks of every page at
  1280 px and 360 px in both themes, colour-token contrast checks, page
  weight budget.
- Export: CSV and NDJSON (`GET /api/v1/sites/{code}/export`, `pagemeter
  export`), format version 1, spreadsheet formulas neutralised.
- M5: MCP server over Streamable HTTP (`/mcp`, read-scope token) and stdio
  (`pagemeter mcp`): seven read-only tools, `traffic_report` and
  `what_changed` prompts, definitions on first use, visitor-supplied values
  only inside `untrusted` objects; protocol revisions up to 2026-07-28.
- Import (`pagemeter import`): exports round-trip exactly; raw history with
  visit grouping and classification; users carried over with one-time
  password links; idempotent per file, resumable, per-day report;
  approximate days drawn dotted in the chart (docs/data-format.md).
- Container image (distroless, non-root, `/data`), deployment docs and
  examples (systemd, Caddy, nginx, Docker Compose, Litestream), README,
  PRIVACY.md, SECURITY.md, docs for tracking, API and CLI.
- Release workflow: reproducible static musl binaries for x86_64 and
  aarch64 with checksums, multi-arch image, SBOM.

### Security

Fixes from the pre-release security review:

- Password hashing runs on two dedicated threads, bounding memory under
  bursts of sign-in attempts (30 parallel attempts used to take 600 MB).
- Public dashboards: hidden referrer URLs could be probed with a filter
  that had leading spaces; breakdowns are capped at 100 rows, sparklines at
  92 days and periods at three years; disabled sites aren't served.
- A token made by an expiring admin token can't outlive it.
- With `--trust-proxy`, the client IP comes from the last entry of the last
  `X-Forwarded-For` header.
- Rate limits treat an IPv6 /64 as one client; sign-in also has a
  per-account limit across all IPs; limit windows expire by their own
  length.
- Second-factor checks count the attempt before checking, and a TOTP code
  is accepted once even under concurrent requests.
- Sessions waiting for the second factor expire after 10 minutes; a new
  password revokes trusted browsers.
- Visitor state in memory is capped (150,000 per day).
- Importing owner accounts needs `--allow-owner`.
- The counting API answers unknown and inaccessible sites alike.
- CSV export neutralises formulas after leading spaces or newlines and
  with full-width signs.
