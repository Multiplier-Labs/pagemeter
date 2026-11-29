# Pagemeter data format (version 1)

Pagemeter exports and imports **NDJSON**: one JSON object per line, UTF-8.
`pagemeter export` and `GET /api/v1/sites/{code}/export` write it;
`pagemeter import --site CODE FILE.ndjson` reads it. CSV exports carry the
same columns (file name `pagemeter-<site>-v1.csv`) and are for
spreadsheets, not for import.

## Header

The first line of an export describes the file:

```json
{"format_version": 1, "kind": "pagemeter-export", "site": "blog", "timezone": "Europe/Tallinn",
 "exported_at": "2026-11-29T12:00:00Z", "start": null, "end": null}
```

Importers reject files with a `format_version` newer than they support. The
header is optional on import.

## Rows

Each other line is one page view or event. Rows should be in timestamp
order (exports are).

The whole file is checked before anything is written, so a bad line (named
with its number) leaves the site unchanged: fix it and run the import again.
Timestamps must lie between 1991 and now. Text gets the same limits as live
traffic (path 2,000 characters, title 300, referrer 2,000); browser and
system names longer than 40 characters or with unusual characters become
`Other`, versions must be digits and dots, and regions ISO 3166-2 codes.

| Field | Type | Notes |
|---|---|---|
| `ts` | string | RFC 3339, UTC. **Required.** |
| `kind` | string | `pageview` (default) or `event`. |
| `path` | string | Normalised path with query, e.g. `/docs?a=1`. Required for page views; for events, the page it happened on (default `/`). |
| `title` | string | Page title (page views). |
| `name` | string | Event name (events), at most 100 characters. Required for events. |
| `referrer` | string | Referrer URL (scheme, host, path). |
| `utm_source`, `utm_medium`, `utm_campaign`, `utm_content`, `utm_term` | string | Campaign. Raw rows may instead give `"campaign": {"source": …, "medium": …, …}`, or leave `utm_*` parameters in `path`. |
| `channel` | string | `direct`, `website`, `search`, `social`, `email`, `ai` or `campaign`. With `source`; otherwise both are classified from `referrer` and the campaign exactly like live traffic. |
| `source` | string | Source name, e.g. `Google`. |
| `browser`, `browser_version` | string | e.g. `Firefox`, `133`; raw rows may write `"browser": "Firefox 133"`. |
| `system`, `system_version` | string | e.g. `macOS`, `10`. |
| `device` | string | `phone`, `tablet`, `laptop`, `desktop` or `unknown`; otherwise from `width`. |
| `width` | number | Viewport width in px (exports: rounded down to a multiple of 50). |
| `country` | string | ISO 3166-1 alpha-2. |
| `region` | string | ISO 3166-2, e.g. `EE-37`. |
| `language` | string | ISO 639-1. |
| `visit` | string | Exports: groups the rows of one visit (unique within the file only). |
| `visit_start` | boolean | Exports: the row starts its visit. |
| `first_visit` | boolean | Exports: the visit is its visitor's first of the day. |
| `hit_flags`, `visit_flags` | number | Exports: the per-day "first time" bits that make visitor counts exact (see `src/record.rs`). |
| `group` | string | Raw rows: an opaque visitor-day key (e.g. a hashed session id). |
| `approx` | boolean | Raw rows: the row was reconstructed from aggregate data. |

Empty strings mean "unknown". Unknown fields are ignored.

### Complete and raw rows

- **Complete rows** have `visit`, `hit_flags` and `visit_flags` (any export
  from 0.2 on). They're imported exactly: an export imported into an empty
  site gives identical statistics.
- **Raw rows** carry only what any analytics history has. The importer
  fills in the rest: visits from `group` with the 30-minute rule (without
  `group`, each page view is its own visit), channel and source from the
  referrer and campaign, device from the width. Days with rows that have no
  `group` or have `approx: true` are marked approximate: the dashboard draws
  them dotted and notes that visitors, bounce rate and duration there are
  approximate.

Imported rows never pass through bot filtering, rate limits or reload
deduplication: they're history, not traffic.

## Users

A line with `"type": "user"` carries an account over:

```json
{"type": "user", "email": "ann@example.com", "name": "Ann", "role": "admin", "sites": ["blog"]}
```

`role` is `owner`, `admin` or `viewer`; `sites` lists site codes for admins
and viewers. New accounts have no password: the import prints a one-time
link (valid 72 hours) for each, where the user sets a password (and can turn
on two-factor authentication). Existing accounts are left unchanged.

## Importing

```sh
pagemeter import --site blog history.ndjson --url https://stats.example.com
```

- Idempotent: importing the same file into the same site again does
  nothing (a content hash is recorded).
- Resumable: rows are committed in batches; if a run stops, running the
  same command again continues after the last committed batch.
- The report lists page views and events per day (in the site's time
  zone), to compare with the source.

## CSV

CSV columns are the row fields above in this order: `ts, kind, path, title,
name, visit, visit_start, first_visit, hit_flags, visit_flags, channel,
source, referrer, utm_source, utm_medium, utm_campaign, utm_content,
utm_term, browser, browser_version, system, system_version, device, width,
country, region, language`. Text that a spreadsheet would read as a formula
(starting with `=`, `+`, `-`, `@`, tab or carriage return) is prefixed with
`'`.
