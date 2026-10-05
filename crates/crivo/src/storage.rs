//! Query logging to SQLite, kept off the DNS hot path.
//!
//! The server hands each log entry to a [`Logger`], which puts it on a
//! bounded channel without ever waiting. A dedicated writer thread drains the
//! channel and writes whatever has queued up in one transaction, so batches
//! grow with load. If the channel is ever full, entries are dropped and
//! counted rather than slowing down a DNS answer.
//!
//! Individual queries are kept for `retention_days`. Older rows are rolled up
//! into per-day counts and then deleted.
//!
//! The same entries also go to a live feed for the dashboard: a broadcast
//! channel that is only fed while someone is watching, and that drops old
//! entries for a viewer who falls behind instead of waiting for them.

use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use rusqlite::{Connection, params};
use serde::Serialize;
use tokio::sync::broadcast;
use tracing::{error, warn};

/// Entries that can wait in the channel before new ones are dropped.
const CHANNEL_CAPACITY: usize = 10_000;
/// Largest number of rows written in one transaction.
const MAX_BATCH: usize = 1_000;
/// How often the writer wakes up when idle, to run maintenance.
const IDLE_WAKEUP: Duration = Duration::from_secs(1);
/// How often old rows are aggregated and deleted.
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(3600);
const DAY_MS: i64 = 86_400_000;
const SCHEMA_VERSION: i32 = 2;
/// Entries a live-feed viewer can fall behind by before missing some.
const FEED_CAPACITY: usize = 1_024;

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS queries (
        id         INTEGER PRIMARY KEY,
        time       INTEGER NOT NULL,          -- Unix time in milliseconds
        client     TEXT    NOT NULL,          -- client IP address
        domain     TEXT    NOT NULL,          -- lowercase, no trailing dot
        qtype      INTEGER NOT NULL,          -- record type number
        outcome    INTEGER NOT NULL CHECK (outcome BETWEEN 0 AND 3),
        latency_us INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS queries_time ON queries (time);

    CREATE TABLE IF NOT EXISTS daily_stats (
        day     TEXT    NOT NULL,             -- YYYY-MM-DD, UTC
        client  TEXT    NOT NULL,
        domain  TEXT    NOT NULL,
        blocked INTEGER NOT NULL CHECK (blocked IN (0, 1)),
        count   INTEGER NOT NULL,
        PRIMARY KEY (day, client, domain, blocked)
    ) WITHOUT ROWID;

    -- Version 2: state managed from the dashboard.
    CREATE TABLE IF NOT EXISTS devices (
        client TEXT PRIMARY KEY,              -- IP address
        name   TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 64)
    ) WITHOUT ROWID;

    CREATE TABLE IF NOT EXISTS allowlist (
        domain TEXT PRIMARY KEY               -- lowercase, no trailing dot
    ) WITHOUT ROWID;

    CREATE TABLE IF NOT EXISTS blocklists (
        id         INTEGER PRIMARY KEY,
        url        TEXT    NOT NULL UNIQUE,
        enabled    INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
        domains    INTEGER NOT NULL DEFAULT 0, -- domains read from the last download
        updated_at INTEGER,                    -- Unix ms of the last successful download
        error      TEXT                        -- last download error, if any
    );
";

/// What happened to a query. Stored as its number; sent to the live feed
/// by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Forwarded = 0,
    Cached = 1,
    Blocked = 2,
    /// The upstream failed and the client got SERVFAIL.
    Failed = 3,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueryLog {
    /// Unix time in milliseconds.
    pub time: i64,
    pub client: IpAddr,
    pub domain: String,
    pub qtype: u16,
    pub outcome: Outcome,
    pub latency_us: u32,
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The sending side. Cheap to clone; `record` never blocks.
#[derive(Clone)]
pub struct Logger {
    tx: Option<SyncSender<QueryLog>>,
    dropped: Arc<AtomicU64>,
    feed: broadcast::Sender<QueryLog>,
}

impl Default for Logger {
    fn default() -> Self {
        Self {
            tx: None,
            dropped: Arc::default(),
            feed: broadcast::channel(FEED_CAPACITY).0,
        }
    }
}

impl Logger {
    /// A logger that discards everything, for when no database is configured.
    pub fn disabled() -> Self {
        Self::default()
    }

    /// Opens (or creates) the database and starts the writer thread.
    pub fn start(path: &Path, retention_days: u32) -> anyhow::Result<Self> {
        let conn = open(path)?;
        let (tx, rx) = sync_channel(CHANNEL_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));
        let writer_dropped = dropped.clone();
        thread::Builder::new()
            .name("crivo-storage".into())
            .spawn(move || write_loop(conn, rx, retention_days, &writer_dropped))
            .context("starting the storage thread")?;
        Ok(Self {
            tx: Some(tx),
            dropped,
            ..Self::default()
        })
    }

    /// Live entries from now on, for the dashboard's feed.
    pub fn subscribe(&self) -> broadcast::Receiver<QueryLog> {
        self.feed.subscribe()
    }

    pub fn record(&self, entry: QueryLog) {
        // Nobody watching: skip the clone. `send` never waits; a viewer that
        // is behind just misses entries.
        if self.feed.receiver_count() > 0 {
            let _ = self.feed.send(entry.clone());
        }
        let Some(tx) = &self.tx else {
            return;
        };
        match tx.try_send(entry) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            // The writer thread died; its error has already been logged.
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// Entries dropped so far because the writer could not keep up.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// Opens the database in WAL mode, so the dashboard can read while the
/// writer writes, and creates or upgrades the schema. Every statement in the
/// schema is `IF NOT EXISTS`, so a version 1 database upgrades in place.
pub fn open(path: &Path) -> anyhow::Result<Connection> {
    let conn =
        Connection::open(path).with_context(|| format!("opening database {}", path.display()))?;
    // WAL with synchronous=NORMAL: commits don't wait for fsync. A power cut
    // can lose the last moments of logs, never corrupt the database.
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    // The writer thread and the dashboard both write; wait for each other's
    // locks instead of failing.
    conn.busy_timeout(Duration::from_secs(5))?;
    let version: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        bail!(
            "database {} has schema version {version}, newer than this Crivo ({SCHEMA_VERSION})",
            path.display()
        );
    }
    conn.execute_batch(SCHEMA)?;
    conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(conn)
}

/// Runs until every `Logger` is dropped, then writes what is left.
// ponytail: entries still queued when the process is killed (not just when
// the loggers are dropped) are lost, at most about a second of logs; add a
// shutdown signal if that ever matters.
fn write_loop(
    mut conn: Connection,
    rx: Receiver<QueryLog>,
    retention_days: u32,
    dropped: &AtomicU64,
) {
    let mut batch = Vec::with_capacity(MAX_BATCH);
    let mut last_maintenance: Option<Instant> = None;
    loop {
        let disconnected = match rx.recv_timeout(IDLE_WAKEUP) {
            Ok(entry) => {
                batch.push(entry);
                batch.extend(rx.try_iter().take(MAX_BATCH - 1));
                false
            }
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => true,
        };
        if !batch.is_empty() {
            if let Err(e) = insert_batch(&mut conn, &batch) {
                error!("writing {} query logs failed: {e}", batch.len());
            }
            batch.clear();
        }
        let n = dropped.swap(0, Ordering::Relaxed);
        if n > 0 {
            warn!("dropped {n} query logs because the database could not keep up");
        }
        if last_maintenance.is_none_or(|t| t.elapsed() >= MAINTENANCE_INTERVAL) {
            if let Err(e) = aggregate_and_prune(&mut conn, now_ms(), retention_days) {
                error!("aggregating old query logs failed: {e}");
            }
            last_maintenance = Some(Instant::now());
        }
        if disconnected {
            return;
        }
    }
}

fn insert_batch(conn: &mut Connection, batch: &[QueryLog]) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    {
        let mut insert = tx.prepare_cached(
            "INSERT INTO queries (time, client, domain, qtype, outcome, latency_us)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for q in batch {
            insert.execute(params![
                q.time,
                q.client.to_string(),
                q.domain,
                q.qtype,
                q.outcome as u8,
                q.latency_us
            ])?;
        }
    }
    tx.commit()
}

/// Rolls rows older than `retention_days` into `daily_stats`, then deletes
/// them, in one transaction. Returns the number of rows removed.
fn aggregate_and_prune(
    conn: &mut Connection,
    now_ms: i64,
    retention_days: u32,
) -> rusqlite::Result<usize> {
    let cutoff = now_ms - i64::from(retention_days) * DAY_MS;
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO daily_stats (day, client, domain, blocked, count)
         SELECT date(time / 1000, 'unixepoch'), client, domain, outcome = ?2, count(*)
         FROM queries WHERE time < ?1
         GROUP BY 1, 2, 3, 4
         ON CONFLICT DO UPDATE SET count = count + excluded.count",
        params![cutoff, Outcome::Blocked as u8],
    )?;
    let removed = tx.execute("DELETE FROM queries WHERE time < ?1", params![cutoff])?;
    tx.commit()?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    fn entry(time: i64, domain: &str, outcome: Outcome) -> QueryLog {
        QueryLog {
            time,
            client: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)),
            domain: domain.into(),
            qtype: 1,
            outcome,
            latency_us: 150,
        }
    }

    fn memory_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn
    }

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    fn temp_db(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("crivo-storage-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("crivo.db")
    }

    #[test]
    fn insert_batch_stores_every_field() {
        let mut conn = memory_db();
        insert_batch(&mut conn, &[entry(1_000, "ads.example", Outcome::Blocked)]).unwrap();
        let row: (i64, String, String, i64, i64, i64) = conn
            .query_row(
                "SELECT time, client, domain, qtype, outcome, latency_us FROM queries",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            row,
            (
                1_000,
                "192.168.1.20".into(),
                "ads.example".into(),
                1,
                2,
                150
            )
        );
    }

    #[test]
    fn schema_rejects_invalid_outcomes() {
        let conn = memory_db();
        let bad = conn.execute(
            "INSERT INTO queries (time, client, domain, qtype, outcome, latency_us)
             VALUES (0, 'c', 'd', 1, 9, 0)",
            [],
        );
        assert!(bad.is_err());
    }

    #[test]
    fn old_rows_are_aggregated_per_day_then_deleted() {
        let mut conn = memory_db();
        let now = 30 * DAY_MS;
        let old = now - 8 * DAY_MS; // older than a 7-day retention
        insert_batch(
            &mut conn,
            &[
                entry(old, "ads.example", Outcome::Blocked),
                entry(old + 1, "ads.example", Outcome::Blocked),
                entry(old + 2, "example.com", Outcome::Forwarded),
                entry(old + 3, "example.com", Outcome::Cached),
                entry(now - DAY_MS, "recent.example", Outcome::Forwarded),
            ],
        )
        .unwrap();

        assert_eq!(aggregate_and_prune(&mut conn, now, 7).unwrap(), 4);
        assert_eq!(count(&conn, "SELECT count(*) FROM queries"), 1);
        let day = count(&conn, "SELECT count(DISTINCT day) FROM daily_stats");
        assert_eq!(day, 1);
        assert_eq!(
            count(
                &conn,
                "SELECT count FROM daily_stats WHERE domain = 'ads.example' AND blocked = 1"
            ),
            2
        );
        assert_eq!(
            count(
                &conn,
                "SELECT count FROM daily_stats WHERE domain = 'example.com' AND blocked = 0"
            ),
            2
        );
    }

    #[test]
    fn repeated_aggregation_adds_to_existing_days() {
        let mut conn = memory_db();
        let now = 30 * DAY_MS;
        let old = now - 10 * DAY_MS;
        insert_batch(&mut conn, &[entry(old, "a.example", Outcome::Forwarded)]).unwrap();
        aggregate_and_prune(&mut conn, now, 7).unwrap();
        insert_batch(
            &mut conn,
            &[entry(old + 1, "a.example", Outcome::Forwarded)],
        )
        .unwrap();
        aggregate_and_prune(&mut conn, now, 7).unwrap();
        assert_eq!(count(&conn, "SELECT count FROM daily_stats"), 2);
        assert_eq!(count(&conn, "SELECT count(*) FROM queries"), 0);
    }

    #[test]
    fn logger_writes_through_the_thread_and_flushes_on_drop() {
        let path = temp_db("logger");
        let logger = Logger::start(&path, 7).unwrap();
        let now = now_ms();
        for i in 0..2_500 {
            logger.record(entry(now + i, "example.com", Outcome::Forwarded));
        }
        let clone = logger.clone();
        drop(logger);
        drop(clone);
        // The thread writes what is left once every sender is gone.
        let conn = Connection::open(&path).unwrap();
        let mut rows = 0;
        for _ in 0..50 {
            rows = count(&conn, "SELECT count(*) FROM queries");
            if rows == 2_500 {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(rows, 2_500);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn full_channel_drops_and_counts_instead_of_blocking() {
        let (tx, _rx) = sync_channel(1);
        let logger = Logger {
            tx: Some(tx),
            ..Logger::default()
        };
        let start = Instant::now();
        for i in 0..100 {
            logger.record(entry(i, "example.com", Outcome::Forwarded));
        }
        assert_eq!(logger.dropped(), 99);
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "record must never wait"
        );
    }

    #[test]
    fn feed_reaches_subscribers_and_never_blocks_on_slow_ones() {
        let logger = Logger::disabled();
        logger.record(entry(0, "before.example", Outcome::Forwarded));
        let mut fast = logger.subscribe();
        let mut stalled = logger.subscribe();
        let start = Instant::now();
        for i in 0..5_000 {
            logger.record(entry(i, "ads.example", Outcome::Blocked));
            if i == 0 {
                let first = fast.try_recv().unwrap();
                assert_eq!(
                    first.domain, "ads.example",
                    "only entries after subscribing"
                );
            }
        }
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "record must never wait"
        );
        // The viewer that never read has missed the oldest entries.
        assert!(matches!(
            stalled.try_recv(),
            Err(broadcast::error::TryRecvError::Lagged(_))
        ));
        let json = serde_json::to_string(&entry(5, "x.example", Outcome::Cached)).unwrap();
        assert!(
            json.contains(r#""outcome":"cached""#) && json.contains(r#""client":"192.168.1.20""#),
            "{json}"
        );
    }

    #[test]
    fn disabled_logger_accepts_and_discards() {
        let logger = Logger::disabled();
        logger.record(entry(0, "example.com", Outcome::Forwarded));
        assert_eq!(logger.dropped(), 0);
    }

    #[test]
    fn open_sets_wal_and_refuses_newer_schemas() {
        let path = temp_db("open");
        let conn = open(&path).unwrap();
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        drop(conn);
        let err = open(&path).unwrap_err();
        assert!(err.to_string().contains("newer than this Crivo"), "{err}");
        // Opening an up-to-date database again is fine, and so is upgrading
        // from version 1 (only `queries` and `daily_stats`).
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        let path = temp_db("reopen");
        drop(open(&path).unwrap());
        assert!(open(&path).is_ok());
        let v1 = Connection::open(&path).unwrap();
        v1.execute_batch("DROP TABLE devices; DROP TABLE allowlist; DROP TABLE blocklists; PRAGMA user_version = 1;")
            .unwrap();
        drop(v1);
        let upgraded = open(&path).unwrap();
        let tables: i64 = upgraded
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name IN ('devices', 'allowlist', 'blocklists')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tables, 3);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
