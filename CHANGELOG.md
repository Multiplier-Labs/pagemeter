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
