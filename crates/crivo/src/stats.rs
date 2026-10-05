//! Read-side SQL for the dashboard: totals, per-device statistics and top
//! domains over a recent window of the query log.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::storage::Outcome;

const HOUR_MS: i64 = 3_600_000;

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Summary {
    pub queries: i64,
    pub blocked: i64,
    pub cached: i64,
    pub failed: i64,
    pub devices: i64,
    /// Queries over time, oldest first, with empty buckets filled in.
    pub series: Vec<Bucket>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Bucket {
    /// Start of the bucket, Unix ms.
    pub start: i64,
    pub queries: i64,
    pub blocked: i64,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Device {
    pub client: String,
    pub name: Option<String>,
    pub queries: i64,
    pub blocked: i64,
    /// Unix ms.
    pub last_seen: i64,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct DomainCount {
    pub domain: String,
    pub queries: i64,
    pub blocked: i64,
    /// Distinct devices that asked for it.
    pub devices: i64,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct DeviceDetail {
    pub device: Device,
    pub top_domains: Vec<DomainCount>,
    pub top_blocked: Vec<DomainCount>,
    pub series: Vec<Bucket>,
}

/// Bucket size for a window: hourly up to two days, then every six hours,
/// so charts stay readable.
pub fn bucket_ms(since: i64, now: i64) -> i64 {
    if now - since <= 48 * HOUR_MS {
        HOUR_MS
    } else {
        6 * HOUR_MS
    }
}

pub fn summary(conn: &Connection, since: i64, now: i64) -> rusqlite::Result<Summary> {
    let (queries, blocked, cached, failed, devices) = conn.query_row(
        "SELECT count(*),
                coalesce(sum(outcome = ?2), 0),
                coalesce(sum(outcome = ?3), 0),
                coalesce(sum(outcome = ?4), 0),
                count(DISTINCT client)
         FROM queries WHERE time >= ?1",
        params![
            since,
            Outcome::Blocked as u8,
            Outcome::Cached as u8,
            Outcome::Failed as u8
        ],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    Ok(Summary {
        queries,
        blocked,
        cached,
        failed,
        devices,
        series: series(conn, None, since, now)?,
    })
}

/// Query and block counts per bucket, for every device or one.
fn series(
    conn: &Connection,
    client: Option<&str>,
    since: i64,
    now: i64,
) -> rusqlite::Result<Vec<Bucket>> {
    let size = bucket_ms(since, now);
    let first = since - since.rem_euclid(size);
    let mut stmt = conn.prepare_cached(
        "SELECT (time - ?2) / ?3, count(*), coalesce(sum(outcome = ?4), 0)
         FROM queries
         WHERE time >= ?1 AND (?5 IS NULL OR client = ?5)
         GROUP BY 1",
    )?;
    let counts: Vec<(i64, i64, i64)> = stmt
        .query_map(
            params![since, first, size, Outcome::Blocked as u8, client],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
        .collect::<Result<_, _>>()?;
    let buckets = (now - first) / size + 1;
    Ok((0..buckets)
        .map(|i| {
            let (queries, blocked) = counts
                .iter()
                .find(|(b, ..)| *b == i)
                .map_or((0, 0), |&(_, q, b)| (q, b));
            Bucket {
                start: first + i * size,
                queries,
                blocked,
            }
        })
        .collect())
}

/// Every device seen in the window, busiest first, with its name if set.
pub fn devices(conn: &Connection, since: i64) -> rusqlite::Result<Vec<Device>> {
    let mut stmt = conn.prepare_cached(
        "SELECT q.client, d.name, count(*), coalesce(sum(q.outcome = ?2), 0), max(q.time)
         FROM queries q LEFT JOIN devices d ON d.client = q.client
         WHERE q.time >= ?1
         GROUP BY q.client
         ORDER BY count(*) DESC",
    )?;
    let rows = stmt.query_map(params![since, Outcome::Blocked as u8], device_row)?;
    rows.collect()
}

fn device_row(r: &rusqlite::Row) -> rusqlite::Result<Device> {
    Ok(Device {
        client: r.get(0)?,
        name: r.get(1)?,
        queries: r.get(2)?,
        blocked: r.get(3)?,
        last_seen: r.get(4)?,
    })
}

/// One device's numbers, top domains and top blocked domains, or `None` if
/// it made no queries in the window.
pub fn device(
    conn: &Connection,
    client: &str,
    since: i64,
    now: i64,
    limit: u32,
) -> rusqlite::Result<Option<DeviceDetail>> {
    let device = conn
        .query_row(
            "SELECT q.client, d.name, count(*), coalesce(sum(q.outcome = ?3), 0), max(q.time)
             FROM queries q LEFT JOIN devices d ON d.client = q.client
             WHERE q.time >= ?1 AND q.client = ?2
             GROUP BY q.client",
            params![since, client, Outcome::Blocked as u8],
            device_row,
        )
        .optional()?;
    let Some(device) = device else {
        return Ok(None);
    };
    Ok(Some(DeviceDetail {
        top_domains: top_domains(conn, since, Some(client), false, limit)?,
        top_blocked: top_domains(conn, since, Some(client), true, limit)?,
        series: series(conn, Some(client), since, now)?,
        device,
    }))
}

/// Most-queried domains in the window, for every device or one, optionally
/// only blocked queries.
pub fn top_domains(
    conn: &Connection,
    since: i64,
    client: Option<&str>,
    blocked_only: bool,
    limit: u32,
) -> rusqlite::Result<Vec<DomainCount>> {
    let mut stmt = conn.prepare_cached(
        "SELECT domain, count(*), coalesce(sum(outcome = ?4), 0), count(DISTINCT client)
         FROM queries
         WHERE time >= ?1 AND (?2 IS NULL OR client = ?2) AND (NOT ?3 OR outcome = ?4)
         GROUP BY domain
         ORDER BY count(*) DESC, domain
         LIMIT ?5",
    )?;
    let rows = stmt.query_map(
        params![since, client, blocked_only, Outcome::Blocked as u8, limit],
        |r| {
            Ok(DomainCount {
                domain: r.get(0)?,
                queries: r.get(1)?,
                blocked: r.get(2)?,
                devices: r.get(3)?,
            })
        },
    )?;
    rows.collect()
}

/// Names a device, or clears its name with `None`.
pub fn set_device_name(
    conn: &Connection,
    client: &str,
    name: Option<&str>,
) -> rusqlite::Result<()> {
    match name {
        Some(name) => conn.execute(
            "INSERT INTO devices (client, name) VALUES (?1, ?2)
             ON CONFLICT (client) DO UPDATE SET name = excluded.name",
            params![client, name],
        )?,
        None => conn.execute("DELETE FROM devices WHERE client = ?1", [client])?,
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000 * HOUR_MS;

    fn db() -> Connection {
        let path = std::env::temp_dir().join(format!(
            "crivo-stats-{}-{:?}.db",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);
        let conn = crate::storage::open(&path).unwrap();
        let rows: &[(i64, &str, &str, Outcome)] = &[
            (
                NOW - 30 * 60_000,
                "192.168.1.10",
                "example.com",
                Outcome::Forwarded,
            ),
            (
                NOW - 20 * 60_000,
                "192.168.1.10",
                "example.com",
                Outcome::Cached,
            ),
            (
                NOW - 10 * 60_000,
                "192.168.1.10",
                "ads.tracker.com",
                Outcome::Blocked,
            ),
            (
                NOW - 2 * HOUR_MS,
                "192.168.1.11",
                "ads.tracker.com",
                Outcome::Blocked,
            ),
            (
                NOW - 2 * HOUR_MS,
                "192.168.1.11",
                "news.example",
                Outcome::Failed,
            ),
            (
                NOW - 100 * HOUR_MS,
                "192.168.1.12",
                "old.example",
                Outcome::Forwarded,
            ),
        ];
        for (time, client, domain, outcome) in rows {
            conn.execute(
                "INSERT INTO queries (time, client, domain, qtype, outcome, latency_us)
                 VALUES (?1, ?2, ?3, 1, ?4, 100)",
                params![time, client, domain, *outcome as u8],
            )
            .unwrap();
        }
        conn
    }

    #[test]
    fn summary_counts_the_window_and_fills_hourly_buckets() {
        let conn = db();
        let s = summary(&conn, NOW - 24 * HOUR_MS, NOW).unwrap();
        assert_eq!(
            (s.queries, s.blocked, s.cached, s.failed, s.devices),
            (5, 2, 1, 1, 2)
        );
        assert_eq!(s.series.len(), 25);
        assert_eq!(s.series.iter().map(|b| b.queries).sum::<i64>(), 5);
        assert_eq!(s.series.iter().map(|b| b.blocked).sum::<i64>(), 2);
        assert!(
            s.series
                .windows(2)
                .all(|w| w[1].start - w[0].start == HOUR_MS)
        );
        // The hour before `NOW` holds three queries; the last bucket is the
        // current, still empty, hour.
        assert_eq!(s.series[23].queries, 3);
        assert_eq!(s.series[24].queries, 0);
    }

    #[test]
    fn longer_windows_use_six_hour_buckets() {
        assert_eq!(bucket_ms(NOW - 7 * 24 * HOUR_MS, NOW), 6 * HOUR_MS);
        let s = summary(&db(), NOW - 7 * 24 * HOUR_MS, NOW).unwrap();
        assert_eq!(s.queries, 6);
        assert_eq!(s.series.len(), 29);
    }

    #[test]
    fn devices_are_listed_busiest_first_with_names() {
        let conn = db();
        set_device_name(&conn, "192.168.1.11", Some("Living room TV")).unwrap();
        let list = devices(&conn, NOW - 24 * HOUR_MS).unwrap();
        assert_eq!(
            list,
            [
                Device {
                    client: "192.168.1.10".into(),
                    name: None,
                    queries: 3,
                    blocked: 1,
                    last_seen: NOW - 10 * 60_000
                },
                Device {
                    client: "192.168.1.11".into(),
                    name: Some("Living room TV".into()),
                    queries: 2,
                    blocked: 1,
                    last_seen: NOW - 2 * HOUR_MS
                },
            ]
        );
        set_device_name(&conn, "192.168.1.11", Some("TV")).unwrap();
        set_device_name(&conn, "192.168.1.10", None).unwrap();
        let list = devices(&conn, NOW - 24 * HOUR_MS).unwrap();
        assert_eq!(list[1].name.as_deref(), Some("TV"));
        set_device_name(&conn, "192.168.1.11", None).unwrap();
        assert_eq!(devices(&conn, NOW - 24 * HOUR_MS).unwrap()[1].name, None);
    }

    #[test]
    fn top_blocked_counts_devices() {
        let conn = db();
        let top = top_domains(&conn, NOW - 24 * HOUR_MS, None, true, 10).unwrap();
        assert_eq!(
            top,
            [DomainCount {
                domain: "ads.tracker.com".into(),
                queries: 2,
                blocked: 2,
                devices: 2
            }]
        );
        let all = top_domains(&conn, NOW - 24 * HOUR_MS, None, false, 1).unwrap();
        assert_eq!(all.len(), 1, "limit applies");
    }

    #[test]
    fn device_detail_is_scoped_to_one_device() {
        let conn = db();
        let d = device(&conn, "192.168.1.10", NOW - 24 * HOUR_MS, NOW, 10)
            .unwrap()
            .unwrap();
        assert_eq!(d.device.queries, 3);
        assert_eq!(d.top_domains[0].domain, "example.com");
        assert_eq!(d.top_domains[0].queries, 2);
        assert_eq!(d.top_blocked.len(), 1);
        assert_eq!(d.series.iter().map(|b| b.queries).sum::<i64>(), 3);
        assert!(
            device(&conn, "10.9.9.9", NOW - 24 * HOUR_MS, NOW, 10)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn device_names_are_length_checked_by_the_schema() {
        let conn = db();
        assert!(set_device_name(&conn, "192.168.1.10", Some("")).is_err());
        assert!(set_device_name(&conn, "192.168.1.10", Some(&"x".repeat(65))).is_err());
    }
}
