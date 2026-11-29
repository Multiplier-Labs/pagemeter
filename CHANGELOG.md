# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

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
