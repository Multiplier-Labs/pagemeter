<p align="center"><img src="assets/brand/logo.svg" width="72" alt="Pagemeter logo"></p>

# Pagemeter

Self-hosted, privacy-friendly web analytics in one small binary and one
SQLite file, with a built-in MCP server so your AI assistant can answer
"where did traffic come from last week?" directly.

Website: **[pagemeter.org](https://pagemeter.org)**

- **Privacy by construction**: no cookies, no fingerprinting, no IP
  addresses on disk. Visitors are counted with a daily-rotating salted hash
  that lives only in memory. See [PRIVACY.md](PRIVACY.md).
- **One binary, one file**: Rust and SQLite, no external services. It runs
  on a 1-vCPU, 512 MB VPS.
- **Honest numbers**: every metric has a documented definition
  ([§3 of the specification](docs/SPEC.md#3-concepts-and-definitions)).
- **AI-native**: a read-only MCP server over Streamable HTTP and stdio, next
  to a REST API and a fast, accessible dashboard.

> **Status: early releases.** Since 0.2, Pagemeter is a new implementation, written
> from scratch against the [specification](docs/SPEC.md). The earlier 0.1 line is archived at
> [Multiplier-Labs/pagemeter-legacy](https://github.com/Multiplier-Labs/pagemeter-legacy)
> and is unrelated code under a different licence.

## Quick start

### Install script

On Linux (x86_64 or aarch64):

```sh
curl -fsSL https://pagemeter.org/install.sh | sh
```

It downloads the static binary from the latest
[GitHub release](https://github.com/Multiplier-Labs/pagemeter/releases),
checks its SHA-256 checksum and installs it to `/usr/local/bin` (or
`--bin-dir`). Add `--systemd` (as root) to also create a `pagemeter` user
and install, enable and start the hardened systemd unit; `--url` sets the
public URL. Running it again upgrades. The script is
[`scripts/install.sh`](scripts/install.sh); `--help` lists its options.

```sh
curl -fsSL https://pagemeter.org/install.sh | sudo sh -s -- --systemd --url https://stats.example.com
```

### From source

Rust stable, 1.88 or later:

```sh
cargo build --release
./target/release/pagemeter serve --listen 127.0.0.1:8080
```

On first start, with no users yet, Pagemeter logs a **setup token** and
writes it to `pagemeter.db.setup-token` next to the database (mode 0600).
Open `http://127.0.0.1:8080/`, enter the token and create the owner account.
The token file is deleted once the instance is claimed.

For plain-HTTP local testing add `--insecure-cookies` (session cookies are
`Secure` by default, so browsers only send them over HTTPS).

### Docker

```sh
docker build -t pagemeter .
docker run -d --name pagemeter -p 8080:8080 -v pagemeter-data:/data pagemeter
docker logs pagemeter   # shows the setup token
```

The image is distroless and runs as a non-root user; the database lives in
the `/data` volume. Put it behind a reverse proxy that terminates HTTPS;
see [docs/deployment.md](docs/deployment.md).

### Add a site

In the dashboard (Settings → Sites) or with the CLI:

```sh
pagemeter site add blog --domain blog.example.com --timezone Europe/Tallinn
```

## Tracking

Add the snippet to every page:

```html
<script defer data-site="blog" src="https://stats.example.com/p.js"></script>
```

The script is under 2 KB gzipped, sets no cookies and stores nothing on the
visitor's device. It records page views (including single-page-app
navigations), sends with `sendBeacon`, and doesn't track bots, prerendering,
hidden or framed pages, or visitors who opted out.

Optional attributes: `data-spa="off"`, `data-outbound="on"` (outbound link
clicks as `outbound:<host>` events), `data-files="on"` (downloads as
`file:<path>` events), `data-exclude="/admin/*,/preview/*"`, `data-local="on"`
(track on localhost), `data-frames="on"`, `data-auto="off"` (no automatic
page view), `data-endpoint` (custom collection URL).

Events from JavaScript or markup:

```js
pagemeter.track('signup')                       // an event
pagemeter.pageview({ url: '/virtual/page' })    // a manual page view
```

```html
<button data-pm-event="download-mac">Download</button>
```

Visitors can opt out by opening any tracked page with `#pagemeter-optout`
(and back in with `#pagemeter-optin`). Without JavaScript, use the pixel:
`<img src="https://stats.example.com/api/pixel.gif?s=blog&u=/path" alt="">`.

Backends can count server-side page views and events with a `count` token
(`POST /api/v1/events`). Details: [docs/tracking.md](docs/tracking.md).

## Dashboard

Overview with period picker and comparison, filters on any dimension
(click a row), summary cards, a chart with a table view, and panels for
pages, sources, locations, technology, languages and events; a live view;
settings for sites, users and invitations, API tokens and account security
(two-factor authentication with TOTP). Sites can be shared read-only at
`/share/<link>`. Light and dark themes, keyboard accessible (WCAG 2.2 AA),
usable down to 360 px wide.

Roles: **owner** (everything), **admin** (manages the sites they're
granted), **viewer** (reads the sites they're granted).

## REST API

`/api/v1`, Bearer-token authentication, JSON, errors as RFC 9457 problem
details. Tokens have scopes `read` (statistics, MCP), `count` (server-side
events) and `admin` (sites and tokens), and can be limited to chosen sites
and given an expiry.

```sh
curl -H "Authorization: Bearer pm_..." \
  "https://stats.example.com/api/v1/sites/blog/summary?period=7d&filter=country:is:EE"
```

The OpenAPI 3.1 document is served at `/api/v1/openapi.json` and published
in [docs/openapi.json](docs/openapi.json). Guide: [docs/api.md](docs/api.md).

## MCP server

Every tool is read-only: `list_sites`, `get_summary`, `get_timeseries`,
`get_breakdown`, `get_trending`, `compare_periods` and `get_realtime`, plus
the prompts `traffic_report` and `what_changed`. Values that come from
visitors (paths, titles, referrers, event names, campaigns) are returned in
a clearly labelled `untrusted` field.

- **Streamable HTTP** at `https://stats.example.com/mcp` with
  `Authorization: Bearer <read token>`.
- **stdio**: `pagemeter mcp --db /path/to/pagemeter.db` reads the database
  directly.

Claude Code:

```sh
claude mcp add --transport http pagemeter https://stats.example.com/mcp \
  --header "Authorization: Bearer pm_..."
# or, on the server itself:
claude mcp add pagemeter -- pagemeter mcp --db /var/lib/pagemeter/pagemeter.db
```

Claude Desktop (`claude_desktop_config.json`):

```json
{
  "mcpServers": {
    "pagemeter": {
      "command": "pagemeter",
      "args": ["mcp", "--db", "/var/lib/pagemeter/pagemeter.db"]
    }
  }
}
```

## Command line

```text
pagemeter serve    [--listen ADDR] [--base-path /stats] [--geoip FILE] [--trust-proxy] ...
pagemeter site     add|list|edit|delete
pagemeter user     add|invite|list|password|reset-2fa|delete
pagemeter token    create|list|revoke
pagemeter export   --site CODE [--start --end] [--format csv|ndjson] [-o FILE]
pagemeter import   --site CODE FILE.ndjson
pagemeter backup   FILE
pagemeter bench    [--hits N]
pagemeter mcp
pagemeter version
```

Every command takes `--db` (default `./pagemeter.db`, env `PAGEMETER_DB`),
and every flag has a `PAGEMETER_*` environment variable. Passwords come from
a prompt or `PAGEMETER_PASSWORD`, never from an argument. Reference:
[docs/cli.md](docs/cli.md).

## Deployment, operations and data

- [docs/deployment.md](docs/deployment.md): systemd, Caddy, nginx, Docker
  Compose, GeoIP, backups and Litestream, health checks, metrics, upgrades.
- [docs/data-format.md](docs/data-format.md): the export and import format.
- [PRIVACY.md](PRIVACY.md): what is processed and stored, for your privacy
  notice.
- [SECURITY.md](SECURITY.md): reporting vulnerabilities.
- [CONTRIBUTING.md](CONTRIBUTING.md), [CHANGELOG.md](CHANGELOG.md).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.

The Pagemeter name and logos are not covered by these licences; see
[TRADEMARKS.md](TRADEMARKS.md).
