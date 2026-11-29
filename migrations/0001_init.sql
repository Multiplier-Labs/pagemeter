-- SPDX-License-Identifier: MIT OR Apache-2.0
--
-- Initial schema. Hits are stored one row per page view or event; repeated
-- strings live in small dictionary tables so a hit row stays compact (§7.3).
-- Empty strings, not NULLs, mark "unknown" in dictionary keys so that UNIQUE
-- constraints deduplicate them.

CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- Bumped by triggers whenever site configuration changes, so a running
-- server notices edits made by the CLI.
INSERT INTO meta (key, value) VALUES ('config_version', 1);

CREATE TABLE sites (
    id                 INTEGER PRIMARY KEY,
    code               TEXT    NOT NULL UNIQUE,
    name               TEXT    NOT NULL,
    timezone           TEXT    NOT NULL,
    enabled            INTEGER NOT NULL DEFAULT 1,
    include_subdomains INTEGER NOT NULL DEFAULT 0,
    allow_local        INTEGER NOT NULL DEFAULT 0,
    honour_gpc         INTEGER NOT NULL DEFAULT 0,
    strip_all_query    INTEGER NOT NULL DEFAULT 0,
    -- Newline-separated lists.
    strip_params       TEXT    NOT NULL DEFAULT '',
    excluded_paths     TEXT    NOT NULL DEFAULT '',
    -- NULL keeps data forever.
    retention_months   INTEGER,
    -- Public dashboard at /share/<slug> (§9.4); NULL when not public. The
    -- live feed and the referrer-URL dimension are hidden unless enabled.
    public_slug        TEXT UNIQUE,
    public_feed        INTEGER NOT NULL DEFAULT 0,
    public_referrers   INTEGER NOT NULL DEFAULT 0,
    created_at         INTEGER NOT NULL
) STRICT;

CREATE TABLE site_domains (
    site_id INTEGER NOT NULL REFERENCES sites (id) ON DELETE CASCADE,
    domain  TEXT    NOT NULL,
    PRIMARY KEY (site_id, domain)
) STRICT, WITHOUT ROWID;

CREATE TABLE site_ignored_ips (
    site_id INTEGER NOT NULL REFERENCES sites (id) ON DELETE CASCADE,
    cidr    TEXT    NOT NULL,
    PRIMARY KEY (site_id, cidr)
) STRICT, WITHOUT ROWID;

CREATE TRIGGER sites_ins AFTER INSERT ON sites BEGIN
    UPDATE meta SET value = value + 1 WHERE key = 'config_version';
END;
CREATE TRIGGER sites_upd AFTER UPDATE ON sites BEGIN
    UPDATE meta SET value = value + 1 WHERE key = 'config_version';
END;
CREATE TRIGGER sites_del AFTER DELETE ON sites BEGIN
    UPDATE meta SET value = value + 1 WHERE key = 'config_version';
END;
CREATE TRIGGER site_domains_ins AFTER INSERT ON site_domains BEGIN
    UPDATE meta SET value = value + 1 WHERE key = 'config_version';
END;
CREATE TRIGGER site_domains_del AFTER DELETE ON site_domains BEGIN
    UPDATE meta SET value = value + 1 WHERE key = 'config_version';
END;
CREATE TRIGGER site_ignored_ips_ins AFTER INSERT ON site_ignored_ips BEGIN
    UPDATE meta SET value = value + 1 WHERE key = 'config_version';
END;
CREATE TRIGGER site_ignored_ips_del AFTER DELETE ON site_ignored_ips BEGIN
    UPDATE meta SET value = value + 1 WHERE key = 'config_version';
END;

-- Dictionaries -------------------------------------------------------------

CREATE TABLE paths (
    id      INTEGER PRIMARY KEY,
    site_id INTEGER NOT NULL REFERENCES sites (id) ON DELETE CASCADE,
    path    TEXT    NOT NULL,
    -- The page title as last seen for this path (§6).
    title   TEXT    NOT NULL DEFAULT '',
    UNIQUE (site_id, path)
) STRICT;

CREATE TABLE event_names (
    id      INTEGER PRIMARY KEY,
    site_id INTEGER NOT NULL REFERENCES sites (id) ON DELETE CASCADE,
    name    TEXT    NOT NULL,
    UNIQUE (site_id, name)
) STRICT;

CREATE TABLE sources (
    id   INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE
) STRICT;

CREATE TABLE referrers (
    id  INTEGER PRIMARY KEY,
    url TEXT NOT NULL UNIQUE
) STRICT;

CREATE TABLE campaigns (
    id       INTEGER PRIMARY KEY,
    source   TEXT NOT NULL,
    medium   TEXT NOT NULL,
    campaign TEXT NOT NULL,
    content  TEXT NOT NULL,
    term     TEXT NOT NULL,
    UNIQUE (source, medium, campaign, content, term)
) STRICT;

CREATE TABLE browsers (
    id      INTEGER PRIMARY KEY,
    name    TEXT NOT NULL,
    version TEXT NOT NULL,
    UNIQUE (name, version)
) STRICT;

CREATE TABLE systems (
    id      INTEGER PRIMARY KEY,
    name    TEXT NOT NULL,
    version TEXT NOT NULL,
    UNIQUE (name, version)
) STRICT;

CREATE TABLE locations (
    id      INTEGER PRIMARY KEY,
    -- ISO 3166-1 alpha-2, '' if unknown.
    country TEXT NOT NULL,
    -- ISO 3166-2 subdivision such as 'EE-37', '' if unknown.
    region  TEXT NOT NULL,
    UNIQUE (country, region)
) STRICT;

-- Hits ---------------------------------------------------------------------

CREATE TABLE hits (
    id          INTEGER PRIMARY KEY,
    site_id     INTEGER NOT NULL REFERENCES sites (id) ON DELETE CASCADE,
    -- Unix seconds, UTC.
    ts          INTEGER NOT NULL,
    -- 0 = page view, 1 = event.
    kind        INTEGER NOT NULL,
    -- The page (for events, the page the event happened on).
    path_id     INTEGER NOT NULL REFERENCES paths (id),
    event_id    INTEGER REFERENCES event_names (id),
    -- The id of the visit's first hit (= visits.id).
    visit_id    INTEGER NOT NULL,
    -- record::HIT_* bits: visit start, first visit of the visitor's (UTC,
    -- salt) day, first view of this page today, first time this event today.
    flags       INTEGER NOT NULL,
    -- classify::Channel discriminant; channel and source are the visit's.
    channel     INTEGER NOT NULL,
    source_id   INTEGER NOT NULL REFERENCES sources (id),
    referrer_id INTEGER REFERENCES referrers (id),
    campaign_id INTEGER REFERENCES campaigns (id),
    browser_id  INTEGER NOT NULL REFERENCES browsers (id),
    system_id   INTEGER NOT NULL REFERENCES systems (id),
    -- model::Device discriminant.
    device      INTEGER NOT NULL,
    -- Viewport width rounded down to a multiple of 50 px; NULL if not sent.
    width       INTEGER,
    location_id INTEGER NOT NULL REFERENCES locations (id),
    -- ISO 639-1, NULL if unknown.
    language    TEXT
) STRICT;

CREATE INDEX hits_site_ts ON hits (site_id, ts);

-- One row per visit, kept up to date by the writer. Visit-level metrics
-- (visitors, visits, bounces, duration, entry and exit pages) come from
-- here. Attributes are the visit's (its first hit's).
CREATE TABLE visits (
    -- The id of the visit's first hit.
    id            INTEGER PRIMARY KEY,
    site_id       INTEGER NOT NULL REFERENCES sites (id) ON DELETE CASCADE,
    start_ts      INTEGER NOT NULL,
    end_ts        INTEGER NOT NULL,
    pageviews     INTEGER NOT NULL,
    events        INTEGER NOT NULL,
    -- First and last page view; NULL while the visit has only events.
    entry_path_id INTEGER REFERENCES paths (id),
    exit_path_id  INTEGER REFERENCES paths (id),
    -- record::VISIT_* bits: first visit of the visitor's day, and first of
    -- the day with this channel, source, referrer, campaign, entry, exit.
    flags         INTEGER NOT NULL,
    channel       INTEGER NOT NULL,
    source_id     INTEGER NOT NULL REFERENCES sources (id),
    referrer_id   INTEGER REFERENCES referrers (id),
    campaign_id   INTEGER REFERENCES campaigns (id),
    browser_id    INTEGER NOT NULL REFERENCES browsers (id),
    system_id     INTEGER NOT NULL REFERENCES systems (id),
    device        INTEGER NOT NULL,
    width         INTEGER,
    location_id   INTEGER NOT NULL REFERENCES locations (id),
    language      TEXT
) STRICT;

CREATE INDEX visits_site_start ON visits (site_id, start_ts);

-- Columnar segments ----------------------------------------------------------
-- Closed UTC days are compacted from the hits and visits tables into one
-- segment per site and day: each column of the day's visits and hits is a
-- varint-encoded blob (segment::Column). Visits never span a UTC midnight
-- (the visitor salt rotates then), so a day's segment is self-contained.
-- A day's data is its segment plus any raw rows still in hits/visits.

CREATE TABLE segments (
    site_id INTEGER NOT NULL REFERENCES sites (id) ON DELETE CASCADE,
    -- UTC day number (unix seconds / 86400).
    day     INTEGER NOT NULL,
    hits    INTEGER NOT NULL,
    visits  INTEGER NOT NULL,
    PRIMARY KEY (site_id, day)
) STRICT, WITHOUT ROWID;

CREATE TABLE segment_columns (
    site_id INTEGER NOT NULL,
    day     INTEGER NOT NULL,
    name    TEXT    NOT NULL,
    data    BLOB    NOT NULL,
    UNIQUE (site_id, day, name),
    FOREIGN KEY (site_id, day) REFERENCES segments (site_id, day) ON DELETE CASCADE
) STRICT;

-- Accounts (SPEC §9.2, §10) ------------------------------------------------

CREATE TABLE users (
    id                  INTEGER PRIMARY KEY,
    email               TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    name                TEXT    NOT NULL DEFAULT '',
    -- 'owner', 'admin' or 'viewer'.
    role                TEXT    NOT NULL CHECK (role IN ('owner', 'admin', 'viewer')),
    -- Argon2id PHC string; NULL until the user sets a password (invited or
    -- imported users).
    password_hash       TEXT,
    password_changed_at INTEGER,
    -- TOTP (RFC 6238). The secret is set while enrolling and confirmed by
    -- totp_enabled; totp_last_step makes each code usable once.
    totp_secret         BLOB,
    totp_enabled        INTEGER NOT NULL DEFAULT 0,
    totp_last_step      INTEGER,
    -- Temporary 2FA lock after repeated failures (unix seconds).
    locked_until        INTEGER,
    created_at          INTEGER NOT NULL
) STRICT;

-- Sites an admin or viewer may access (owners see every site).
CREATE TABLE user_sites (
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    site_id INTEGER NOT NULL REFERENCES sites (id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, site_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE recovery_codes (
    user_id   INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- SHA-256 of the normalised code.
    code_hash BLOB    NOT NULL,
    used_at   INTEGER,
    PRIMARY KEY (user_id, code_hash)
) STRICT, WITHOUT ROWID;

-- Second factors beyond TOTP (WebAuthn passkeys from 1.1) get their own
-- table keyed by user, so a user can hold several credentials.

CREATE TABLE sessions (
    id           INTEGER PRIMARY KEY,
    -- SHA-256 of the 256-bit cookie token.
    token_hash   BLOB    NOT NULL UNIQUE,
    user_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- 1 until the second factor is verified.
    mfa_pending  INTEGER NOT NULL DEFAULT 0,
    csrf_token   TEXT    NOT NULL,
    -- "Firefox on Linux": a summary for the session list, not the user agent.
    client       TEXT    NOT NULL DEFAULT '',
    created_at   INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL,
    expires_at   INTEGER NOT NULL
) STRICT;

CREATE INDEX sessions_user ON sessions (user_id);

-- "Trust this browser" (30 days): skips the second factor on sign-in.
CREATE TABLE trusted_browsers (
    id         INTEGER PRIMARY KEY,
    token_hash BLOB    NOT NULL UNIQUE,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    client     TEXT    NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
) STRICT;

-- One-time links: invitations of new users, and password set/reset links
-- for existing (for example imported) users. Valid 72 hours.
CREATE TABLE invites (
    id         INTEGER PRIMARY KEY,
    token_hash BLOB    NOT NULL UNIQUE,
    email      TEXT    NOT NULL COLLATE NOCASE,
    role       TEXT    NOT NULL CHECK (role IN ('owner', 'admin', 'viewer')),
    -- JSON array of site codes for admins and viewers.
    sites      TEXT    NOT NULL DEFAULT '[]',
    -- Set for password links of an existing user.
    user_id    INTEGER REFERENCES users (id) ON DELETE CASCADE,
    created_by INTEGER REFERENCES users (id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_at    INTEGER
) STRICT;

-- API tokens (§10): shown once, stored hashed, identified by a prefix.
CREATE TABLE api_tokens (
    id           INTEGER PRIMARY KEY,
    prefix       TEXT    NOT NULL UNIQUE,
    token_hash   BLOB    NOT NULL,
    name         TEXT    NOT NULL,
    -- Bit set: 1 = read, 2 = count, 4 = admin.
    scopes       INTEGER NOT NULL,
    -- 1 = every site (including future ones), 0 = the sites in token_sites.
    all_sites    INTEGER NOT NULL,
    -- The token acts with at most its creator's permissions; NULL for
    -- tokens made with the CLI, which act as the instance.
    user_id      INTEGER REFERENCES users (id) ON DELETE CASCADE,
    created_at   INTEGER NOT NULL,
    expires_at   INTEGER,
    last_used_at INTEGER
) STRICT;

CREATE TABLE token_sites (
    token_id INTEGER NOT NULL REFERENCES api_tokens (id) ON DELETE CASCADE,
    site_id  INTEGER NOT NULL REFERENCES sites (id) ON DELETE CASCADE,
    PRIMARY KEY (token_id, site_id)
) STRICT, WITHOUT ROWID;

-- Imports (§13.2) ------------------------------------------------------------

-- One row per imported file and site. Re-importing a finished file is a
-- no-op (idempotent by content hash); an unfinished one resumes after
-- `lines_done`. While `finished_at` is NULL and `heartbeat_at` is recent,
-- compaction leaves the site alone.
CREATE TABLE imports (
    id           INTEGER PRIMARY KEY,
    site_id      INTEGER NOT NULL REFERENCES sites (id) ON DELETE CASCADE,
    file_hash    TEXT    NOT NULL,
    file_name    TEXT    NOT NULL,
    lines_done   INTEGER NOT NULL DEFAULT 0,
    rows         INTEGER NOT NULL DEFAULT 0,
    started_at   INTEGER NOT NULL,
    heartbeat_at INTEGER NOT NULL,
    finished_at  INTEGER,
    UNIQUE (site_id, file_hash)
) STRICT;

-- UTC days with rows reconstructed from aggregates (`approx: true`) or raw
-- rows without a visit key: visitors, bounce rate and duration there are
-- approximate, and the dashboard says so.
CREATE TABLE approx_days (
    site_id INTEGER NOT NULL REFERENCES sites (id) ON DELETE CASCADE,
    day     INTEGER NOT NULL,
    PRIMARY KEY (site_id, day)
) STRICT, WITHOUT ROWID;
