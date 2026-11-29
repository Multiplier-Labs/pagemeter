// SPDX-License-Identifier: MIT OR Apache-2.0

//! Opening the database, schema migrations and backups (SPEC §7.1).

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

/// Forward-only migrations, applied in order. The schema version is stored
/// in `PRAGMA user_version` and equals the number of applied migrations.
const MIGRATIONS: &[(&str, &str)] = &[
    ("init", include_str!("../migrations/0001_init.sql")),
    ("goals", include_str!("../migrations/0002_goals.sql")),
];

/// The schema version this binary expects.
pub fn schema_version() -> u32 {
    MIGRATIONS.len() as u32
}

#[derive(Debug)]
pub enum Error {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    /// The database was written by a newer Pagemeter.
    TooNew {
        found: u32,
        supported: u32,
    },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Sqlite(e) => write!(f, "database error: {e}"),
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::TooNew { found, supported } => write!(
                f,
                "database schema version {found} is newer than this binary supports ({supported}); \
                 upgrade Pagemeter"
            ),
        }
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Sqlite(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Create the database file with mode 0600 if it doesn't exist yet. SQLite
/// gives the `-wal` and `-shm` files the same permissions as the main file.
fn create_private_file(path: &Path) -> std::io::Result<()> {
    match create_new_private_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// Create a new, empty file with mode 0600; fails if anything (a dangling
/// symlink included) is already at `path`.
fn create_new_private_file(path: &Path) -> std::io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path).map(|_| ())
}

/// Apply the connection settings every connection uses.
fn configure(conn: &Connection) -> rusqlite::Result<()> {
    conn.busy_timeout(Duration::from_secs(5))?;
    // `rarray(?)` lets queries take a list of ids as one parameter.
    rusqlite::vtab::array::load_module(conn)?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -16000;",
    )
}

/// Open (creating if needed) and migrate the database at `path`.
pub fn open(path: &Path) -> Result<Connection> {
    create_private_file(path)?;
    let size = std::fs::metadata(path)?.len();
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    if size == 0 {
        // Must be set before the first table is created; lets the retention
        // job reclaim space incrementally.
        conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;")?;
    }
    configure(&conn)?;
    migrate(&conn, Some(path), size)?;
    Ok(conn)
}

/// Open another connection to an already-migrated database.
pub fn open_existing(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    configure(&conn)?;
    let version: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version != schema_version() {
        return Err(Error::TooNew {
            found: version,
            supported: schema_version(),
        });
    }
    Ok(conn)
}

/// Open an existing, migrated database read-only (`pagemeter mcp`).
pub fn open_read_only(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    rusqlite::vtab::array::load_module(&conn)?;
    conn.execute_batch("PRAGMA query_only = ON;")?;
    let version: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version != schema_version() {
        return Err(Error::TooNew {
            found: version,
            supported: schema_version(),
        });
    }
    Ok(conn)
}

/// An in-memory database with the current schema, for tests.
pub fn open_in_memory() -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    rusqlite::vtab::array::load_module(&conn)?;
    migrate(&conn, None, 0)?;
    Ok(conn)
}

fn migrate(conn: &Connection, path: Option<&Path>, size: u64) -> Result<()> {
    let current: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let target = schema_version();
    if current > target {
        return Err(Error::TooNew {
            found: current,
            supported: target,
        });
    }
    if current == target {
        return Ok(());
    }
    if let Some(path) = path
        && size > 0
    {
        let dest = backup_path(path, current);
        tracing::info!(from = current, to = target, backup = %dest.display(), "backing up before migration");
        backup(conn, &dest)?;
    }
    for (index, (name, sql)) in MIGRATIONS.iter().enumerate().skip(current as usize) {
        let version = index as u32 + 1;
        tracing::info!(version, name, "applying migration");
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let applied = conn
            .execute_batch(sql)
            .and_then(|()| conn.pragma_update(None, "user_version", version));
        match applied {
            Ok(()) => conn.execute_batch("COMMIT")?,
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e.into());
            }
        }
    }
    Ok(())
}

/// `pagemeter.db` → `pagemeter.db.v3-20261129T101500.bak`.
fn backup_path(path: &Path, version: u32) -> PathBuf {
    let stamp = jiff::Timestamp::now().strftime("%Y%m%dT%H%M%S");
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".v{version}-{stamp}.bak"));
    PathBuf::from(name)
}

/// Copy the live database to `dest` with SQLite's online backup API. The
/// destination is created with mode 0600 and must not exist yet.
pub fn backup(conn: &Connection, dest: &Path) -> Result<()> {
    // SQLite opens its destination by name, so the copy is made in a new
    // directory only we can enter, then published with a hard link, which
    // (like create_new) refuses anything already at `dest`, a dangling
    // symlink included. Nothing at `dest` can redirect the copy.
    let exists = || {
        Error::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("{} already exists", dest.display()),
        ))
    };
    if std::fs::symlink_metadata(dest).is_ok() {
        return Err(exists());
    }
    let parent = match dest.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let staging = tempfile::Builder::new()
        .prefix(".pagemeter-backup-")
        .tempdir_in(parent)?;
    let tmp = staging.path().join("backup.db");
    create_new_private_file(&tmp)?;
    {
        let mut out = Connection::open(&tmp)?;
        let backup = rusqlite::backup::Backup::new(conn, &mut out)?;
        backup.run_to_completion(1024, Duration::from_millis(5), None)?;
    }
    std::fs::hard_link(&tmp, dest).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            exists()
        } else {
            Error::Io(e)
        }
    })?;
    Ok(())
}

/// An atomic block on a SAVEPOINT, which (unlike `BEGIN`) nests inside
/// other savepoints and transactions. Rolled back unless committed.
pub struct Atomic<'c> {
    conn: &'c Connection,
    done: bool,
}

pub fn begin(conn: &Connection) -> rusqlite::Result<Atomic<'_>> {
    conn.execute_batch("SAVEPOINT pm_atomic")?;
    Ok(Atomic { conn, done: false })
}

impl Atomic<'_> {
    pub fn commit(mut self) -> rusqlite::Result<()> {
        self.conn.execute_batch("RELEASE pm_atomic")?;
        self.done = true;
        Ok(())
    }
}

impl std::ops::Deref for Atomic<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.conn
    }
}

impl Drop for Atomic<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _ = self
                .conn
                .execute_batch("ROLLBACK TO pm_atomic; RELEASE pm_atomic");
        }
    }
}

/// The on-disk size of the database, including the WAL.
pub fn size_on_disk(path: &Path) -> u64 {
    let main = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    main + std::fs::metadata(PathBuf::from(wal))
        .map(|m| m.len())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_private_file_and_migrates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.db");
        let conn = open(&path).unwrap();
        let v: u32 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, schema_version());
        let av: i64 = conn
            .pragma_query_value(None, "auto_vacuum", |r| r.get(0))
            .unwrap();
        assert_eq!(av, 2, "incremental auto-vacuum");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        drop(conn);
        // Reopening is a no-op and takes no backup.
        open(&path).unwrap();
        let backups = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| e.as_ref().unwrap().path().extension() == Some("bak".as_ref()))
            .count();
        assert_eq!(backups, 0);
    }

    #[test]
    fn backs_up_before_pending_migration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.db");
        {
            // A non-empty database at schema version 0.
            create_private_file(&path).unwrap();
            let c = Connection::open(&path).unwrap();
            c.execute_batch("CREATE TABLE scratch (x INTEGER); INSERT INTO scratch VALUES (1);")
                .unwrap();
        }
        open(&path).unwrap();
        let backups: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension() == Some("bak".as_ref()))
            .collect();
        assert_eq!(backups.len(), 1);
        let b = Connection::open(&backups[0]).unwrap();
        let n: i64 = b
            .query_row("SELECT count(*) FROM scratch", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
        let v: u32 = b
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, 0);
    }

    #[test]
    fn refuses_newer_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.db");
        {
            let c = open(&path).unwrap();
            c.pragma_update(None, "user_version", schema_version() + 1)
                .unwrap();
        }
        assert!(matches!(open(&path), Err(Error::TooNew { .. })));
    }

    #[test]
    fn failed_migration_rolls_back() {
        let conn = Connection::open_in_memory().unwrap();
        // Pre-create a table the first migration creates, so it fails.
        conn.execute_batch("CREATE TABLE hits (x INTEGER);")
            .unwrap();
        assert!(migrate(&conn, None, 0).is_err());
        let v: u32 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, 0);
        let n: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name = 'sites'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0);
    }
}
