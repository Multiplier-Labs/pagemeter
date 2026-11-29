// SPDX-License-Identifier: MIT OR Apache-2.0

//! Goals: one exact event name or one exact page path a site owner wants to
//! measure. A goal is only a definition; its results come from the recorded
//! hits at query time ([`crate::stats::conversions`]), so it covers retained
//! history as soon as it's saved.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::normalize;
use crate::sites::Site;

/// Goals per site.
pub const MAX_GOALS: usize = 20;
/// Characters in a label.
pub const LABEL_MAX: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum GoalKind {
    /// A visit sends an event with this exact name.
    Event,
    /// A visit has a page view on this exact path.
    Page,
}

impl GoalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            GoalKind::Event => "event",
            GoalKind::Page => "page",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Goal {
    pub id: i64,
    pub label: String,
    pub kind: GoalKind,
    /// The event name or the page path (as recorded: normalised, with the
    /// query string if the site keeps it).
    pub value: String,
}

#[derive(Debug)]
pub enum GoalError {
    Invalid(String),
    Exists,
    TooMany,
    NotFound,
    Db(rusqlite::Error),
}

impl std::fmt::Display for GoalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GoalError::Invalid(m) => f.write_str(m),
            GoalError::Exists => f.write_str("the site already has a goal for this"),
            GoalError::TooMany => write!(f, "a site can have at most {MAX_GOALS} goals"),
            GoalError::NotFound => f.write_str("goal not found"),
            GoalError::Db(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for GoalError {}

impl From<rusqlite::Error> for GoalError {
    fn from(e: rusqlite::Error) -> Self {
        GoalError::Db(e)
    }
}

/// A site's goals, oldest first.
pub fn list(conn: &Connection, site_id: i64) -> rusqlite::Result<Vec<Goal>> {
    let mut stmt = conn
        .prepare_cached("SELECT id, label, kind, value FROM goals WHERE site_id = ? ORDER BY id")?;
    let rows = stmt.query_map([site_id], |r| {
        let kind: String = r.get(2)?;
        Ok(Goal {
            id: r.get(0)?,
            label: r.get(1)?,
            kind: if kind == "page" {
                GoalKind::Page
            } else {
                GoalKind::Event
            },
            value: r.get(3)?,
        })
    })?;
    rows.collect()
}

/// The stored form of a goal's value: an event name as the tracker records
/// it, or a path normalised the way page views are (§5.1).
pub fn normalize_value(site: &Site, kind: GoalKind, value: &str) -> Result<String, GoalError> {
    match kind {
        GoalKind::Event => normalize::normalize_event_name(value)
            .ok_or_else(|| GoalError::Invalid("enter an event name".into())),
        GoalKind::Page => {
            let v = value.trim();
            if !v.starts_with('/') || v.starts_with("//") {
                return Err(GoalError::Invalid(
                    "a page path starts with /, e.g. /thanks".into(),
                ));
            }
            if v.contains('*') {
                return Err(GoalError::Invalid(
                    "a goal is one exact page; * isn't supported".into(),
                ));
            }
            normalize::normalize_page_url(v, &site.query)
                .map(|p| p.path)
                .ok_or_else(|| GoalError::Invalid("that isn't a valid page path".into()))
        }
    }
}

/// Add a goal. An empty label defaults to the value.
pub fn create(
    conn: &Connection,
    site: &Site,
    label: &str,
    kind: GoalKind,
    value: &str,
) -> Result<Goal, GoalError> {
    let value = normalize_value(site, kind, value)?;
    let label = label.trim();
    let label = if label.is_empty() {
        value.chars().take(LABEL_MAX).collect()
    } else if label.chars().count() > LABEL_MAX {
        return Err(GoalError::Invalid(format!(
            "a label has at most {LABEL_MAX} characters"
        )));
    } else {
        label.to_string()
    };
    let tx = crate::db::begin(conn)?;
    let n: i64 = tx.query_row(
        "SELECT count(*) FROM goals WHERE site_id = ?",
        [site.id],
        |r| r.get(0),
    )?;
    if n as usize >= MAX_GOALS {
        return Err(GoalError::TooMany);
    }
    let exists = tx
        .query_row(
            "SELECT 1 FROM goals WHERE site_id = ? AND kind = ? AND value = ?",
            params![site.id, kind.as_str(), value],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if exists {
        return Err(GoalError::Exists);
    }
    tx.execute(
        "INSERT INTO goals (site_id, label, kind, value, created_at) VALUES (?, ?, ?, ?, ?)",
        params![
            site.id,
            label,
            kind.as_str(),
            value,
            jiff::Timestamp::now().as_second()
        ],
    )?;
    let id = tx.last_insert_rowid();
    tx.commit()?;
    Ok(Goal {
        id,
        label,
        kind,
        value,
    })
}

/// Remove a goal's definition (no recorded data changes).
pub fn delete(conn: &Connection, site_id: i64, id: i64) -> Result<(), GoalError> {
    let n = conn.execute(
        "DELETE FROM goals WHERE site_id = ? AND id = ?",
        [site_id, id],
    )?;
    if n == 0 {
        return Err(GoalError::NotFound);
    }
    Ok(())
}
