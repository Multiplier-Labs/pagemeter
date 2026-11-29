-- SPDX-License-Identifier: MIT OR Apache-2.0
--
-- Goals: an outcome a site owner wants to measure, as one exact event name
-- or one exact page path. Results are computed from recorded hits at query
-- time, so a goal works on retained history as soon as it's saved, and
-- removing one removes only its definition.

CREATE TABLE goals (
    id         INTEGER PRIMARY KEY,
    site_id    INTEGER NOT NULL REFERENCES sites (id) ON DELETE CASCADE,
    label      TEXT    NOT NULL,
    kind       TEXT    NOT NULL CHECK (kind IN ('event', 'page')),
    -- An event name, or a normalised path (with query, if the site keeps it).
    value      TEXT    NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE (site_id, kind, value)
) STRICT;

CREATE INDEX goals_site ON goals (site_id);
