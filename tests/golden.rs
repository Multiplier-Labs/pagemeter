// SPDX-License-Identifier: MIT OR Apache-2.0

//! Golden tests for the §3 definitions (SPEC §14).
//!
//! A fixed synthetic event log is recorded through the real [`Recorder`],
//! and every statistic is compared with a value computed **by hand** from
//! the definitions in SPEC §3 and §8 and in the module docs of `stats`,
//! `stats::filter` and `record`. The computation is written next to each
//! expected literal. Mismatches are collected and reported together, so one
//! run lists every disagreement.
//!
//! # The site
//!
//! `golden`, time zone Europe/Tallinn, which is UTC+2 in January: local day
//! D runs from D-1 22:00Z to D 22:00Z. The salt (and so the visitor ID)
//! rotates at 00:00Z, i.e. 02:00 local, inside a local day.
//!
//! # The event log (all times UTC, 2026-01)
//!
//! Visits are named by letter; `pv` is a page view, `ev` an event. Only a
//! visit's first hit carries its external source; later hits are internal
//! navigation (source Direct, no referrer), as the ingestion pipeline would
//! deliver them. Chrome visitors have width 1500 (desktop), Firefox 1280
//! (laptop), Bob 400 (phone).
//!
//! Comparison day, local Jan 13 (UTC Jan 13):
//!
//! | visit | visitor | src  | cc | browser | hits |
//! |-------|---------|------|----|---------|------|
//! | P20 | [20] | Direct | EE | Chrome | 10:00 pv `/`, 10:05 pv `/docs` (dur 300) |
//! | P21 | [21] | Google | FI | Firefox | 11:00 pv `/docs` (bounce) |
//! | P22 | [22] | Google | EE | Chrome | 12:00 pv `/pricing` (bounce) |
//! | P23 | [23] | Hacker News | FI | Chrome | 13:00 pv `/blog/launch`, 13:02 pv `/` (dur 120) |
//! | P24 | [24] | Hacker News | EE | Firefox | 14:00 pv `/blog/launch` (bounce) |
//! | P25 | [25] | Hacker News | EE | Chrome | 15:00 pv `/blog/launch` (bounce) |
//!
//! Local Jan 14 (UTC Jan 13 22:00 – Jan 14 22:00):
//!
//! | visit | visitor | src | cc | browser | hits |
//! |-------|---------|-----|----|---------|------|
//! | A1 | Alice [1] | Direct | EE | Chrome | 08:00:00 pv `/`; 08:00:05 pv `/` (reload, dropped); 08:00:15 pv `/docs`; 08:00:25 pv `/docs` (exactly 10 s: kept); 08:10:00 pv `/docs/install`; 08:12:00 ev download on `/docs/install`; 08:42:00 pv `/pricing` (gap exactly 30 min: same visit). 5 pv, 1 ev, dur 2520, entry `/`, exit `/pricing` |
//! | A2 | Alice [1] | Google | EE | Chrome | 09:12:01 pv `/docs` (gap 30 min 1 s: new visit, own source). Bounce |
//! | B1 | Bob [2] | Google | FI | Firefox | 10:00 pv `/docs/api`. Bounce |
//! | C1 | Carol [3] | Hacker News | EE | Chrome | 11:00:00 pv `/blog/launch`, 11:00:40 ev signup. Not a bounce, dur 40 |
//! | D1 | Dave [4] | newsletter (utm) | FI | Chrome | 12:00 pv `/pricing`, 12:01 pv `/docs`, 12:03 pv `/docs/install`. dur 180 |
//! | E1 | Eve [5] | Direct | EE | Firefox | 13:00 ev download on `/` only. Event-only: no bounce, no duration, no entry/exit page |
//! | F1 | Frank [6] | blog.example.org | EE | Chrome | 21:50 pv `/` (local Jan 14 23:50), 22:05 pv `/blog/launch` (local Jan 15 00:05). Same UTC day, one visit starting Jan 14; dur 900 |
//!
//! Local Jan 15 (UTC Jan 14 22:00 – Jan 15 22:00):
//!
//! | visit | visitor | src | cc | browser | hits |
//! |-------|---------|-----|----|---------|------|
//! | G1 | Grace [7] (salt day Jan 14) | Direct | FI | Firefox | Jan 14 23:50 pv `/docs`. Bounce |
//! | G2 | Grace [7] (salt day Jan 15) | Direct | FI | Firefox | Jan 15 00:10 pv `/docs/api`. Salt rotated: new visitor, new visit. Bounce |
//! | H1 | Heidi [8] | Google | EE | Chrome | 09:00 pv `/`, 09:20 pv `/pricing`, 09:21 ev signup on `/pricing`. dur 1260 |
//! | I1 | Ivan [9] | Google | FI | Chrome | 10:00 pv `/docs/install`. Bounce |
//! | J1 | Judy [10] | newsletter | EE | Firefox | 11:00:00 pv `/docs`; 11:00:09 pv `/docs` (reload, dropped); 11:05:00 pv `/docs/api`; 11:05:30 ev download on `/docs/api`. dur 330 |
//! | M1 | Mia [13] | newsletter | FI | Chrome | 12:00 pv `/pricing`. Bounce |
//! | L1 | Liam [12] | Direct | EE | Chrome | 13:57:00 pv `/`. Bounce |
//! | K1 | Ken [11] | Direct | FI | Firefox | 13:59:30 pv `/pricing`. Bounce |
//! | A3 | Alice [14] (new salt day, new ID) | Direct | EE | Chrome | 14:00 pv `/docs`, 14:01 pv `/docs/install`. dur 60 |
//!
//! Grace's two visits deliberately use the same visitor bytes in two salt
//! epochs: a visit never spans the rotation, whatever the bytes.
//!
//! A second site, `dst`, holds five single page views around the
//! 2026-03-29 DST change (03:00 EET → 04:00 EEST at 01:00Z).

/// Read everything from raw rows.
const COMPACT: bool = false;

include!("golden/body.rs");
