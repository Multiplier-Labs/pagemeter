# REST API

The complete reference is the OpenAPI 3.1 document, served by every
instance at `/api/v1/openapi.json` and published in
[openapi.json](openapi.json). It's generated from the server's handlers, and
a test keeps the published copy in step. This page is a short guide.

## Authentication

Send an API token as a bearer token:

```sh
curl -H "Authorization: Bearer pm_k3x9q2ab_..." https://stats.example.com/api/v1/sites
```

Create tokens in the dashboard (Settings → API tokens) or with
`pagemeter token create`. A token is shown once; Pagemeter stores only a
hash and shows the `pm_<prefix>` part in listings.

| Scope | Allows |
|---|---|
| `read` | Statistics endpoints, export, and the MCP server |
| `count` | `POST /api/v1/events` (server-side counting) |
| `admin` | Creating, changing and deleting sites and tokens |

A token is limited to chosen sites or covers all sites, may expire, and can
never do more than the user who created it (tokens made with the CLI act
for the instance).

The dashboard uses the same API with its session cookie; such requests
must be same-origin and send `X-CSRF-Token` when they change something.

## Errors

Errors use RFC 9457 problem details (`application/problem+json`):

```json
{"type": "https://pagemeter.org/problems/invalid-request", "title": "Bad Request",
 "status": 400, "detail": "unknown dimension \"pages\""}
```

`429` responses carry `Retry-After`.

## Statistics

```text
GET /api/v1/sites
GET /api/v1/sites/{code}
GET /api/v1/sites/{code}/summary
GET /api/v1/sites/{code}/timeseries      ?metric=visitors,pageviews&granularity=day
GET /api/v1/sites/{code}/breakdown/{dimension}  ?limit&offset&search&sort&sparkline
GET /api/v1/sites/{code}/trending        ?dimension=page&limit=10
GET /api/v1/sites/{code}/goals
GET /api/v1/sites/{code}/realtime        ?feed=50
GET /api/v1/sites/{code}/export          ?start&end&format=csv|ndjson
```

Shared parameters:

- `period`: `today`, `yesterday`, `7d`, `28d`, `30d` (default), `90d`,
  `mtd`, `last_month`, `ytd`, `12mo`, `all`; or `start` and `end`
  (`YYYY-MM-DD`, inclusive, in the site's time zone).
- `compare`: `previous` (default), `year` or `none`.
- `filter=<dimension>:<op>:<value>`, repeatable. Ops: `is`, `is_not`,
  `contains`. `|` separates alternatives (OR); different filters combine
  with AND. Paths accept `*` globs with `is`. At most 20 filters and 100
  values per dimension and op (repeats are combined); values up to 2,000
  bytes, `contains` values up to 200.

A statistics query that runs longer than 60 seconds (10 on public
dashboards) is stopped with `503` and problem type `timeout`.

Dimensions: `page`, `entry_page`, `exit_page`, `channel`, `source`,
`referrer`, `utm_source`, `utm_medium`, `utm_campaign`, `utm_content`,
`utm_term`, `country`, `region`, `language`, `browser`, `browser_version`,
`system`, `system_version`, `device`, `event`.

Metrics: `visitors`, `visits`, `pageviews`, `views_per_visit`,
`bounce_rate` (0–1), `visit_duration` (seconds), `events`. Their exact
definitions are in [§3 of the specification](SPEC.md#3-concepts-and-definitions)
and in the OpenAPI descriptions.

```sh
curl -H "Authorization: Bearer $TOKEN" \
  "https://stats.example.com/api/v1/sites/blog/breakdown/source?period=7d&filter=country:is:EE|FI&limit=5"
```

Values that come from visitors (paths, titles, referrers, event names,
campaign values) are untrusted text: escape them before displaying them.

### Goals

A goal is one exact event name or one exact page path. `GET …/goals` returns
each of the site's goals with its conversion rate for the period and
filters: `visits` is the summary's visit count, `conversions` the visits
among them with at least one matching event (or page view of the path),
counting each visit once, and `rate` is `conversions ÷ visits` (null without
visits). A visit is judged as a whole, so under a page filter its other hits
still count towards the goal. `approximate` is true when the period includes
imported days rebuilt from aggregates. Goals work on all retained data as
soon as they're added, and aren't available on public dashboards.

```text
POST   /api/v1/sites/{code}/goals        {"label": "Newsletter signup", "kind": "event", "value": "signup"}
DELETE /api/v1/sites/{code}/goals/{id}   admin scope
```

`kind` is `event` or `page`; page paths are normalised like recorded ones
(`/thanks/` → `/thanks`), and `*` isn't allowed. A site has at most 20 goals;
`GET /api/v1/sites/{code}` lists them under `goals`.

## Server-side counting

With a `count` token, a backend can record page views and events (up to 500
per request; timestamps up to 48 hours in the past):

```sh
curl -X POST -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  https://stats.example.com/api/v1/events -d '{"events": [
    {"site": "blog", "kind": "event", "name": "signup", "url": "https://blog.example.com/join",
     "ip": "203.0.113.7", "user_agent": "Mozilla/5.0 ...", "timestamp": "2026-11-29T10:00:00Z"}
  ]}'
```

The response is `{"accepted": 1, "errors": []}`; `errors` lists rejected
events by index. The IP and user agent are used only to derive the daily
visitor ID and location, then discarded, as for browser hits.

## Sites, tokens, users

```text
POST|PATCH|DELETE /api/v1/sites[/{code}]     admin scope
GET|POST /api/v1/tokens, DELETE /api/v1/tokens/{id}
```

User, invitation and account endpoints (`/api/v1/users`, `/invites`, `/me`,
`/auth/…`) are for the dashboard; see the OpenAPI document.

## Public dashboards

A site made public has read-only endpoints without authentication at
`/api/v1/share/{slug}/…` (summary, timeseries, breakdown, trending,
realtime). Referrer URLs and the live feed are only available if the owner
enabled them.
