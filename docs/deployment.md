# Deploying Pagemeter

Pagemeter is one binary and one SQLite file. It needs no other services. A
1-vCPU, 512 MB server is enough for most sites.

The examples use `stats.example.com` for the Pagemeter instance and
`example.com` for a tracked site. Ready-to-edit files are in
[`deploy/`](../deploy).

## Contents

- [Installing the binary](#installing-the-binary)
- [First run and the setup token](#first-run-and-the-setup-token)
- [systemd](#systemd)
- [Behind a reverse proxy](#behind-a-reverse-proxy) (Caddy, nginx)
- [Docker and Compose](#docker-and-compose)
- [Serving under a path](#serving-under-a-path)
- [Configuration reference](#configuration-reference)
- [Country and region (GeoIP)](#country-and-region-geoip)
- [Invitation emails (SMTP)](#invitation-emails-smtp)
- [Backups and Litestream](#backups-and-litestream)
- [Health checks, metrics and logs](#health-checks-metrics-and-logs)
- [Upgrades](#upgrades)
- [Moving from Pagemeter 0.1](#moving-from-pagemeter-01)

## Installing the binary

Each [GitHub release](https://github.com/Multiplier-Labs/pagemeter/releases)
has static Linux binaries for x86_64 and aarch64, with SHA-256 checksums
and an SBOM. The install script picks the right one, checks it and puts it
in `/usr/local/bin`:

```sh
curl -fsSL https://pagemeter.org/install.sh | sh
# or, as a systemd service (see below):
curl -fsSL https://pagemeter.org/install.sh | sudo sh -s -- --systemd --url https://stats.example.com
```

Options: `--version X.Y.Z` (default: the latest release), `--bin-dir DIR`,
`--systemd`, `--url URL` and `--listen ADDR` (written to a drop-in,
`/etc/systemd/system/pagemeter.service.d/install.conf`). Running it again
installs the latest binary and, with `--systemd`, restarts the service; an
existing unit is left as it is. `pagemeter.org/install.sh` redirects to
the `install.sh` attached to the latest release
([source](../scripts/install.sh)).

Or build a static binary yourself:

```sh
rustup target add x86_64-unknown-linux-musl   # needs musl-tools (Debian/Ubuntu)
cargo build --release --locked --target x86_64-unknown-linux-musl
sudo install -m 0755 target/x86_64-unknown-linux-musl/release/pagemeter /usr/local/bin/
```

Or build the container image (below) and copy `/pagemeter` out of it.

## First run and the setup token

When the database has no users, Pagemeter generates a **setup token**,
prints it in the log and writes it to `<database>.setup-token` (for example
`/var/lib/pagemeter/pagemeter.db.setup-token`, mode 0600). Nobody can claim
the instance without it.

Open the dashboard, enter the token and create the owner account. The token
file is then deleted. Alternatively, create the owner on the command line:

```sh
sudo -u pagemeter env PAGEMETER_DB=/var/lib/pagemeter/pagemeter.db \
  pagemeter user add you@example.com --role owner   # prompts for a password
```

New database files are created with mode 0600.

## systemd

`install.sh --systemd` does the following for you. By hand, create a user
and install the unit from
[`deploy/systemd/pagemeter.service`](../deploy/systemd/pagemeter.service):

```sh
sudo useradd --system --home-dir /var/lib/pagemeter --shell /usr/sbin/nologin pagemeter
sudo cp deploy/systemd/pagemeter.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now pagemeter
journalctl -u pagemeter   # shows the setup token on first start
```

The unit keeps the database in `/var/lib/pagemeter` (`StateDirectory`),
listens on `127.0.0.1:8080` for a reverse proxy on the same machine, and is
hardened (`ProtectSystem=strict`, `NoNewPrivileges`, no capabilities, a
system-call filter, `UMask=0077`). Settings go in `Environment=` lines or an
`EnvironmentFile`.

Run CLI commands as the same user, against the same database:

```sh
sudo -u pagemeter env PAGEMETER_DB=/var/lib/pagemeter/pagemeter.db pagemeter site list
```

Site changes made with the CLI reach the running server within a few
seconds.

## Behind a reverse proxy

Terminate HTTPS at a reverse proxy and pass requests through unchanged.
Run Pagemeter with `--trust-proxy` (`PAGEMETER_TRUST_PROXY=true`) so it
takes the visitor's IP from the **last** `X-Forwarded-For` entry, which is
the one your proxy adds. Without `--trust-proxy` forwarding headers are
ignored, and every visitor would appear to come from the proxy.

If another proxy or CDN sits in front of yours, the last entry is that
CDN's address. Use `--client-ip-header` with the CDN's client-IP header
instead (for example `--client-ip-header CF-Connecting-IP` behind
Cloudflare). With `--trust-proxy`, the country also comes from
`CF-IPCountry`, `CloudFront-Viewer-Country` or `X-Vercel-IP-Country` when
no GeoIP file is configured.

Don't add CORS headers in the proxy. The collection endpoints
(`/api/event`, `/api/pixel.gif`) and the script (`/p.js`) set their own
(any origin may send hits); the dashboard and API must stay same-origin.
Pagemeter also sets its own security headers (Content-Security-Policy,
`X-Content-Type-Options`, `Referrer-Policy`, `X-Frame-Options`).

### Caddy

[`deploy/caddy/Caddyfile`](../deploy/caddy/Caddyfile):

```caddy
stats.example.com {
	encode zstd gzip
	reverse_proxy 127.0.0.1:8080
}
```

Caddy obtains certificates automatically and adds `X-Forwarded-For`.

### nginx

[`deploy/nginx/pagemeter.conf`](../deploy/nginx/pagemeter.conf) (HTTPS
certificates not shown):

```nginx
location / {
    proxy_pass http://127.0.0.1:8080;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_buffering off;   # exports and MCP stream responses
}
```

## Docker and Compose

The image is a static binary on `gcr.io/distroless/static-debian12:nonroot`:
no shell, runs as uid 65532, database in the `/data` volume.

```sh
docker build -t pagemeter .
docker run -d --name pagemeter -p 127.0.0.1:8080:8080 \
  -e PAGEMETER_TRUST_PROXY=true \
  -v pagemeter-data:/data pagemeter
docker logs pagemeter              # the setup token
docker exec -it pagemeter /pagemeter site list
```

[`deploy/compose/docker-compose.yml`](../deploy/compose/docker-compose.yml)
runs Pagemeter with Caddy in front. The image has no `HEALTHCHECK` (there is
no shell or curl inside); use your orchestrator's HTTP check instead, for
example Kubernetes `httpGet` probes on `/healthz` (liveness) and `/readyz`
(readiness), or an uptime monitor through the proxy.

Defaults in the image: `PAGEMETER_DB=/data/pagemeter.db`,
`PAGEMETER_LISTEN=0.0.0.0:8080`. When you mount a host directory instead of
a named volume, make it writable by uid 65532.

## Serving under a path

`--base-path /stats` serves everything (dashboard, API, `/p.js`,
`/api/event`, health checks) under `/stats`. The snippet then uses
`https://example.com/stats/p.js`, and the script finds the collection
endpoint next to itself.

> **Security note.** Serving Pagemeter on the same origin as a tracked site
> (for example `https://example.com/stats`) lets any script on that site,
> including third-party ones, act as a signed-in Pagemeter user in the same
> browser. Prefer a separate subdomain such as `stats.example.com`.

## Configuration reference

Every flag has an environment variable. `pagemeter serve --help` lists them.

| Flag | Environment | Default | Purpose |
|---|---|---|---|
| `--db` | `PAGEMETER_DB` | `./pagemeter.db` | Database file (all commands) |
| `--listen` | `PAGEMETER_LISTEN` | `127.0.0.1:8080` | Address and port |
| `--base-path` | `PAGEMETER_BASE_PATH` | (none) | Serve under a path prefix |
| `--trust-proxy` | `PAGEMETER_TRUST_PROXY` | off | Use `X-Forwarded-For`/CDN headers |
| `--client-ip-header` | `PAGEMETER_CLIENT_IP_HEADER` | (none) | Header with the client IP (needs `--trust-proxy`) |
| `--geoip` | `PAGEMETER_GEOIP` | (none) | `.mmdb` file for country and region |
| `--metrics-listen` | `PAGEMETER_METRICS_LISTEN` | (none) | Prometheus metrics address |
| `--public-url` | `PAGEMETER_URL` | (none) | Public URL, for links in emails |
| `--smtp-url` | `PAGEMETER_SMTP_URL` | (none) | SMTP server for invitation emails |
| `--smtp-from` | `PAGEMETER_SMTP_FROM` | (none) | Sender address |
| `--insecure-cookies` | `PAGEMETER_INSECURE_COOKIES` | off | Plain-HTTP local development only |
| `--queue-size` | `PAGEMETER_QUEUE_SIZE` | 20000 | Ingestion queue capacity |
| `--log-format` | `PAGEMETER_LOG_FORMAT` | `logfmt` | `logfmt` or `json` |
| | `PAGEMETER_LOG` | `info` | Log level/filter (`warn`, `debug`, …) |

## Country and region (GeoIP)

Pass a local MaxMind GeoLite2 or DB-IP Lite database, country or city
edition:

```sh
pagemeter serve --geoip /var/lib/pagemeter/dbip-city-lite.mmdb
```

Only the country and the first subdivision (region) are used; cities are
never stored. With a DB-IP file, the dashboard shows the attribution DB-IP's
licence asks for automatically. Update the file monthly and restart.
Without a file, the country comes from a CDN header when `--trust-proxy` is
on, and is otherwise unknown.

## Invitation emails (SMTP)

Invitation and password links are always shown in the dashboard to copy.
To also email them, set all three:

```sh
PAGEMETER_URL=https://stats.example.com
PAGEMETER_SMTP_URL=smtps://user:password@smtp.example.com:465
# or STARTTLS: smtp://user:password@smtp.example.com:587?tls=required
PAGEMETER_SMTP_FROM="Pagemeter <stats@example.com>"
```

Links in emails are built from `PAGEMETER_URL`, never from request
headers. Under `--base-path`, `PAGEMETER_URL` may be given with or without
the base path; links include it once either way.

Mail is always encrypted: `smtps://`, or `smtp://` with `?tls=required`.
Plain `smtp://` (or `tls=opportunistic`, which an attacker on the network
can downgrade) is refused at start, except to a server on the same machine
(`localhost`, `127.0.0.1`, `::1`).

## Backups and Litestream

The database runs in WAL mode; copy it with the online backup command, not
`cp`, while the server runs:

```sh
pagemeter backup /backups/pagemeter-$(date +%F).db   # the file must not exist
```

Before applying a schema migration on upgrade, Pagemeter makes its own copy
next to the database (`pagemeter.db.v<N>-<timestamp>.bak`).

For continuous replication, run [Litestream](https://litestream.io) next to
Pagemeter, with
[`deploy/litestream/litestream.yml`](../deploy/litestream/litestream.yml):

```sh
litestream replicate -config /etc/litestream.yml
litestream restore -config /etc/litestream.yml /var/lib/pagemeter/pagemeter.db
```

Litestream reads the WAL, so run it as the same user and keep the `-wal`
and `-shm` files next to the database. Stop Pagemeter before restoring.

## Health checks, metrics and logs

- `GET /healthz`: liveness (`200 ok`).
- `GET /readyz`: readiness: the last database write succeeded and the
  ingestion queue is below 90% full; otherwise `503`.

`--metrics-listen 127.0.0.1:9090` serves Prometheus metrics at `/metrics`
on a separate address (keep it private):

| Metric | Type | Meaning |
|---|---|---|
| `pagemeter_hits_accepted_total` | counter | Hits accepted into the ingestion queue |
| `pagemeter_hits_dropped_total{reason}` | counter | Hits dropped: `bot`, `prefetch`, `rate_limit`, `ignored_ip`, `local_address`, `excluded_path`, `unknown_site`, `rejected_domain`, `gpc`, `invalid`, `reload`, `queue_full`, `write_error` |
| `pagemeter_queue_depth` / `pagemeter_queue_capacity` | gauge | Ingestion queue fill |
| `pagemeter_batch_write_seconds` | histogram | Time to write one batch |
| `pagemeter_http_request_seconds{route}` | histogram | Request latency by route |
| `pagemeter_database_bytes` | gauge | Database file plus WAL size |

Logs go to standard error in logfmt (`--log-format json` for JSON) at
level `PAGEMETER_LOG` (default `info`). They never contain visitors' IP
addresses or user agents.

On SIGTERM or SIGINT, Pagemeter stops accepting connections and writes the
queued hits (up to 10 seconds) before exiting.

## Upgrades

Replace the binary (or image) and restart. Schema migrations run
automatically at startup, forward-only and in a transaction, after a backup
copy of the database. A binary refuses to open a database written by a
newer version. Pagemeter follows semantic versioning; see
[CHANGELOG.md](../CHANGELOG.md).

## Moving from Pagemeter 0.1

Pagemeter 0.2 can't open a 0.1 database. History and users move over with a
one-off converter (kept outside this repository; see SPEC §13.3) that writes
[Pagemeter's NDJSON format](data-format.md), and `pagemeter import`:

1. Back up the 0.1 database and binary.
2. Stop 0.1, convert its data, install 0.2 at the same address, create the
   same sites with the same time zones, and import (`pagemeter import --site
   CODE FILE.ndjson`). Imported users get one-time links to set a password.
3. At the same time, switch every site's snippet to the 0.2 one
   (`<script defer data-site="CODE" src="https://…/p.js"></script>`): 0.2
   doesn't answer 0.1's tracking endpoints.
4. Check that page views and events per day match 0.1 exactly (the import
   report lists them).
5. Keep the backup.
