# Command line

```text
pagemeter [--db FILE] [--log-format logfmt|json] <command>
```

Every command works on the database given by `--db` (default
`./pagemeter.db`, env `PAGEMETER_DB`). Every flag has a `PAGEMETER_*`
environment variable; `pagemeter <command> --help` lists them. Passwords
come from a prompt or `PAGEMETER_PASSWORD`, never from an argument.

Run CLI commands as the same OS user as the server. Changes to sites reach
a running server within a few seconds.

## serve

```sh
pagemeter serve --listen 127.0.0.1:8080 --trust-proxy --geoip /var/lib/pagemeter/geo.mmdb
```

Options: `--listen`, `--base-path`, `--geoip`, `--trust-proxy`,
`--client-ip-header`, `--insecure-cookies`, `--metrics-listen`,
`--public-url`, `--smtp-url`, `--smtp-from`, `--queue-size`. See the
[configuration reference](deployment.md#configuration-reference).

## site

```sh
pagemeter site add blog --domain blog.example.com --domain www.blog.example.com \
  --name "Blog" --timezone Europe/Tallinn
pagemeter site list [--json]
pagemeter site edit blog --add-domain docs.example.com --exclude-paths '/admin/*,/preview/*' \
  --ignore-ip 203.0.113.0/24 --retention 24 --honour-gpc true
pagemeter site delete blog --yes          # deletes all its data
```

Settings for `add` and `edit`: `--subdomains true|false` (count subdomains
as the site), `--allow-local true|false`, `--honour-gpc true|false`,
`--strip-all-query true|false`, `--strip-params a,b` (extra query
parameters to remove), `--exclude-paths` (globs), `--ignore-ip`
(repeatable), `--retention 6|12|24|36|forever`. `edit` also takes
`--name`, `--timezone`, `--enabled true|false`, `--remove-domain` and
`--unignore-ip`.

## user

```sh
pagemeter user add you@example.com --role owner            # prompts for a password
pagemeter user add ana@example.com --role viewer --site blog --no-password \
  --url https://stats.example.com                          # prints a one-time link
pagemeter user invite bo@example.com --role admin --site blog
pagemeter user list [--json]
pagemeter user password ana@example.com                    # set it; ends her sessions
pagemeter user password ana@example.com --link             # or print a link
pagemeter user reset-2fa ana@example.com
pagemeter user delete ana@example.com --yes
```

Roles: `owner`, `admin` (manages the sites given with `--site`), `viewer`.
Links are valid for 72 hours; `--url` (or `PAGEMETER_URL`) makes them full
URLs. When the server runs under a base path, set `PAGEMETER_BASE_PATH`
for these commands too, or include the base path in the URL. The last
owner can't be deleted.

## token

```sh
pagemeter token create --name ci --scope read --site blog [--expires-days 90]
pagemeter token create --name backend --scope count --all-sites
pagemeter token list [--json]
pagemeter token revoke pm_k3x9q2ab
```

The token is printed once, on standard output. Scopes: `read`, `count`,
`admin` (repeat `--scope` for several).

## export and import

```sh
pagemeter export --site blog --start 2026-01-01 --end 2026-06-30 --format csv -o blog.csv
pagemeter import --site blog history.ndjson --url https://stats.example.com
```

Export writes every stored page view and event (CSV or NDJSON) to a file
or standard output. Import reads Pagemeter's NDJSON format: complete rows
from an export, or raw rows from another analytics history, plus user
records (who then get one-time links to set a password; `--url` or
`PAGEMETER_URL` prints them as full links). Imports are idempotent per file
and can be resumed by running the same command again. The report lists page
views and events per day in the site's time zone, to compare with the
source. Export defaults to NDJSON; `--start`/`--end` are inclusive dates in
the site's time zone. The format is in [data-format.md](data-format.md).

## backup

```sh
pagemeter backup /backups/pagemeter-2026-11-29.db
```

A consistent copy made with SQLite's online backup API while the server
runs. The destination must not exist.

## mcp

```sh
pagemeter mcp --db /var/lib/pagemeter/pagemeter.db
```

The MCP server over stdio, reading the database directly. For remote
clients use the Streamable HTTP endpoint `/mcp` with a `read` token
instead; see the [README](../README.md#mcp-server).

## bench

```sh
pagemeter bench                       # ingestion and 10 M-hit query benchmarks
pagemeter bench --only ingest --hits 50000 --check
```

Generates synthetic traffic and reports ingestion throughput and latency,
query times and storage per hit against the targets in §7.3 of the
specification. `--check` exits with an error when a target is missed.

## version

```sh
pagemeter version
```
