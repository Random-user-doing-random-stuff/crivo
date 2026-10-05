//! Read-side SQL for the dashboard: totals, per-device statistics and top
//! domains over a recent window of the query log.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::companies::Companies;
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
    /// The company behind the domain, when known.
    pub company: Option<String>,
}

/// Fills in the company behind each domain.
pub fn label_companies(rows: &mut [DomainCount], companies: &Companies) {
    for row in rows {
        row.company = companies.company(&row.domain).map(str::to_string);
    }
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct CompanyCount {
    pub company: String,
    pub queries: i64,
    pub blocked: i64,
    /// Distinct devices that contacted it.
    pub devices: i64,
    /// Its most-queried domains, busiest first (at most three).
    pub domains: Vec<String>,
    /// What its trackers collect, per DuckDuckGo (e.g. `device_model`).
    pub collects: Vec<String>,
}

/// Totals for one week of a device's report.
#[derive(Debug, Serialize, PartialEq, Eq, Default)]
pub struct Totals {
    pub queries: i64,
    pub blocked: i64,
    /// Queries to domains of known tracking companies.
    pub tracker_queries: i64,
    /// Distinct tracking companies contacted.
    pub companies: i64,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Report {
    pub client: String,
    pub name: Option<String>,
    /// The week covered, Unix ms: the 7 days up to `end`.
    pub start: i64,
    pub end: i64,
    pub this_week: Totals,
    /// The 7 days before, for comparison.
    pub last_week: Totals,
    pub companies: Vec<CompanyCount>,
    pub top_blocked: Vec<DomainCount>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct DeviceDetail {
    pub device: Device,
    pub top_domains: Vec<DomainCount>,
    pub top_blocked: Vec<DomainCount>,
    pub series: Vec<Bucket>,
    /// The tracking companies this device talked to.
    pub companies: Vec<CompanyCount>,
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
    companies: &Companies,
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
    let mut top = top_domains(conn, since, Some(client), false, limit)?;
    let mut blocked = top_domains(conn, since, Some(client), true, limit)?;
    label_companies(&mut top, companies);
    label_companies(&mut blocked, companies);
    // Detailed log only, like the domain tables and chart next to it.
    let usage = usage(conn, since, now + 1, Some(client), false)?;
    Ok(Some(DeviceDetail {
        top_domains: top,
        top_blocked: blocked,
        series: series(conn, Some(client), since, now)?,
        companies: by_company(&usage, companies, limit as usize),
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
                company: None,
            })
        },
    )?;
    rows.collect()
}

/// Queries per (device, domain) in `[since, until)`, with how many were
/// blocked, from the detailed log and, with `rollups`, also from the per-day
/// totals that older rows are rolled up into.
///
/// Per-day totals only know the UTC day, so with `rollups` the window must
/// start and end at UTC midnight (or at "now"); otherwise rolled-up rows from
/// the hours before `since` would be counted in the window.
fn usage(
    conn: &Connection,
    since: i64,
    until: i64,
    client: Option<&str>,
    rollups: bool,
) -> rusqlite::Result<Vec<(String, String, i64, i64)>> {
    let mut stmt = conn.prepare_cached(
        "WITH rows (client, domain, n, b) AS (
             SELECT client, domain, 1, outcome = ?4 FROM queries
             WHERE time >= ?1 AND time < ?2
             UNION ALL
             SELECT client, domain, count, blocked * count FROM daily_stats
             WHERE ?5 AND day >= date(?1 / 1000, 'unixepoch') AND day < date(?2 / 1000, 'unixepoch')
         )
         SELECT client, domain, sum(n), sum(b) FROM rows
         WHERE ?3 IS NULL OR client = ?3
         GROUP BY client, domain",
    )?;
    let rows = stmt.query_map(
        params![since, until, client, Outcome::Blocked as u8, rollups],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    rows.collect()
}

/// Folds per-(device, domain) usage into tracking companies, busiest first.
/// Domains with no known company are left out.
fn by_company(
    usage: &[(String, String, i64, i64)],
    companies: &Companies,
    limit: usize,
) -> Vec<CompanyCount> {
    #[derive(Default)]
    struct Acc<'a> {
        queries: i64,
        blocked: i64,
        clients: HashSet<&'a str>,
        domains: HashMap<&'a str, i64>,
    }
    let mut acc: HashMap<&str, Acc> = HashMap::new();
    for (client, domain, n, b) in usage {
        let Some(company) = companies.company(domain) else {
            continue;
        };
        let a = acc.entry(company).or_default();
        a.queries += n;
        a.blocked += b;
        a.clients.insert(client);
        *a.domains.entry(domain).or_default() += n;
    }
    let mut out: Vec<CompanyCount> = acc
        .into_iter()
        .map(|(company, a)| {
            let mut domains: Vec<(&str, i64)> = a.domains.into_iter().collect();
            domains.sort_by(|x, y| y.1.cmp(&x.1).then(x.0.cmp(y.0)));
            CompanyCount {
                company: company.to_string(),
                queries: a.queries,
                blocked: a.blocked,
                devices: i64::try_from(a.clients.len()).unwrap_or(i64::MAX),
                domains: domains
                    .into_iter()
                    .take(3)
                    .map(|(d, _)| d.to_string())
                    .collect(),
                collects: companies.collects(company).to_vec(),
            }
        })
        .collect();
    out.sort_by(|x, y| y.queries.cmp(&x.queries).then(x.company.cmp(&y.company)));
    out.truncate(limit);
    out
}

/// Tracking companies across every device (or one) in `[since, until)`.
pub fn companies(
    conn: &Connection,
    since: i64,
    until: i64,
    client: Option<&str>,
    companies: &Companies,
    limit: usize,
) -> rusqlite::Result<Vec<CompanyCount>> {
    Ok(by_company(
        &usage(conn, since, until, client, false)?,
        companies,
        limit,
    ))
}

fn totals(usage: &[(String, String, i64, i64)], companies: &Companies) -> Totals {
    let mut t = Totals::default();
    let mut seen = HashSet::new();
    for (_, domain, n, b) in usage {
        t.queries += n;
        t.blocked += b;
        if let Some(company) = companies.company(domain) {
            t.tracker_queries += n;
            seen.insert(company);
        }
    }
    t.companies = i64::try_from(seen.len()).unwrap_or(i64::MAX);
    t
}

const DAY_MS: i64 = 24 * HOUR_MS;
const WEEK_MS: i64 = 7 * DAY_MS;

/// A device's privacy report for the 7 days up to `now`, compared with the
/// 7 days before. Uses rolled-up history for days past retention.
pub fn report(
    conn: &Connection,
    client: &str,
    now: i64,
    companies: &Companies,
) -> rusqlite::Result<Report> {
    // Weeks start at UTC midnight, the granularity of rolled-up history:
    // this week is today plus the 6 days before it, last week the 7 before.
    let start = now - now.rem_euclid(DAY_MS) - 6 * DAY_MS;
    let this_week = usage(conn, start, now + 1, Some(client), true)?;
    let last_week = usage(conn, start - WEEK_MS, start, Some(client), true)?;
    let name = conn
        .query_row(
            "SELECT name FROM devices WHERE client = ?1",
            [client],
            |r| r.get(0),
        )
        .optional()?;
    let mut top_blocked: Vec<DomainCount> = this_week
        .iter()
        .filter(|(.., b)| *b > 0)
        .map(|(_, domain, n, b)| DomainCount {
            domain: domain.clone(),
            queries: *n,
            blocked: *b,
            devices: 1,
            company: companies.company(domain).map(str::to_string),
        })
        .collect();
    top_blocked.sort_by(|x, y| y.blocked.cmp(&x.blocked).then(x.domain.cmp(&y.domain)));
    top_blocked.truncate(10);
    Ok(Report {
        client: client.to_string(),
        name,
        start,
        end: now,
        this_week: totals(&this_week, companies),
        last_week: totals(&last_week, companies),
        companies: by_company(&this_week, companies, 10),
        top_blocked,
    })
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
                devices: 2,
                company: None,
            }]
        );
        let all = top_domains(&conn, NOW - 24 * HOUR_MS, None, false, 1).unwrap();
        assert_eq!(all.len(), 1, "limit applies");
    }

    #[test]
    fn device_detail_is_scoped_to_one_device() {
        let conn = db();
        let d = device(
            &conn,
            "192.168.1.10",
            NOW - 24 * HOUR_MS,
            NOW,
            10,
            &Companies::builtin(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(d.device.queries, 3);
        assert_eq!(d.top_domains[0].domain, "example.com");
        assert_eq!(d.top_domains[0].queries, 2);
        assert_eq!(d.top_blocked.len(), 1);
        assert_eq!(d.series.iter().map(|b| b.queries).sum::<i64>(), 3);
        assert!(
            device(
                &conn,
                "10.9.9.9",
                NOW - 24 * HOUR_MS,
                NOW,
                10,
                &Companies::builtin()
            )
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

    /// `samsungacr.com` and `appsflyer.com` are in the built-in list.
    fn tracker_db() -> Connection {
        let conn = db();
        let rows: &[(i64, &str, &str, Outcome)] = &[
            (
                NOW - HOUR_MS,
                "192.168.1.23",
                "log.samsungacr.com",
                Outcome::Blocked,
            ),
            (
                NOW - HOUR_MS,
                "192.168.1.23",
                "log.samsungacr.com",
                Outcome::Blocked,
            ),
            (
                NOW - HOUR_MS,
                "192.168.1.23",
                "ads.samsungads.com",
                Outcome::Forwarded,
            ),
            (
                NOW - HOUR_MS,
                "192.168.1.31",
                "inapps.appsflyer.com",
                Outcome::Blocked,
            ),
            (
                NOW - HOUR_MS,
                "192.168.1.31",
                "ads.samsungads.com",
                Outcome::Blocked,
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
    fn companies_are_counted_across_devices() {
        let conn = tracker_db();
        let list = companies(
            &conn,
            NOW - 24 * HOUR_MS,
            NOW,
            None,
            &Companies::builtin(),
            10,
        )
        .unwrap();
        let names: Vec<_> = list
            .iter()
            .map(|c| (c.company.as_str(), c.queries, c.blocked, c.devices))
            .collect();
        assert_eq!(names, [("Samsung", 4, 3, 2), ("AppsFlyer", 1, 1, 1)]);
        assert_eq!(
            list[0].domains,
            ["ads.samsungads.com", "log.samsungacr.com"]
        );
        // Domains without a known company (example.com etc.) are left out.
        let one = companies(
            &conn,
            NOW - 24 * HOUR_MS,
            NOW,
            Some("192.168.1.31"),
            &Companies::builtin(),
            1,
        )
        .unwrap();
        assert_eq!(one.len(), 1, "limit applies");
    }

    #[test]
    fn device_detail_lists_its_companies_and_labels_domains() {
        let conn = tracker_db();
        let d = device(
            &conn,
            "192.168.1.23",
            NOW - 24 * HOUR_MS,
            NOW,
            10,
            &Companies::builtin(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(d.companies.len(), 1);
        assert_eq!(d.companies[0].company, "Samsung");
        assert_eq!(d.top_blocked[0].company.as_deref(), Some("Samsung"));
    }

    #[test]
    fn weekly_report_combines_raw_and_rolled_up_history() {
        let conn = tracker_db();
        // Last week's rows have been rolled up into daily totals.
        let last_week_day = conn
            .query_row(
                "SELECT date((?1 - 9 * 86400000) / 1000, 'unixepoch')",
                [NOW],
                |r| r.get::<_, String>(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO daily_stats (day, client, domain, blocked, count) VALUES
             (?1, '192.168.1.23', 'log.samsungacr.com', 1, 40),
             (?1, '192.168.1.23', 'example.com', 0, 60)",
            [&last_week_day],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO devices (client, name) VALUES ('192.168.1.23', 'Living room TV')",
            [],
        )
        .unwrap();

        let r = report(&conn, "192.168.1.23", NOW, &Companies::builtin()).unwrap();
        assert_eq!(r.name.as_deref(), Some("Living room TV"));
        assert_eq!(r.start % DAY_MS, 0, "weeks start at UTC midnight");
        assert!(r.end - r.start > 6 * DAY_MS && r.end - r.start <= WEEK_MS);
        assert_eq!(
            r.this_week,
            Totals {
                queries: 3,
                blocked: 2,
                tracker_queries: 3,
                companies: 1
            }
        );
        assert_eq!(
            r.last_week,
            Totals {
                queries: 100,
                blocked: 40,
                tracker_queries: 40,
                companies: 1
            }
        );
        assert_eq!(r.companies[0].company, "Samsung");
        assert_eq!(r.top_blocked[0].domain, "log.samsungacr.com");
        assert_eq!(r.top_blocked[0].blocked, 2);

        let empty = report(&conn, "10.0.0.99", NOW, &Companies::builtin()).unwrap();
        assert_eq!(empty.this_week, Totals::default());
        assert!(empty.companies.is_empty() && empty.name.is_none());
    }

    #[test]
    fn rolled_up_rows_land_in_the_right_week() {
        // NOW is 16:00 UTC. Rolled-up rows from 06:00 seven days ago belong to
        // last week, not this one, even though they are less than 7 x 24 h old.
        let conn = tracker_db();
        assert_eq!(NOW % DAY_MS, 16 * HOUR_MS);
        conn.execute(
            "INSERT INTO daily_stats (day, client, domain, blocked, count)
             VALUES (date((?1 - 7 * 86400000) / 1000, 'unixepoch'), '192.168.1.23', 'example.com', 0, 10)",
            [NOW],
        )
        .unwrap();
        let r = report(&conn, "192.168.1.23", NOW, &Companies::builtin()).unwrap();
        assert_eq!(r.this_week.queries, 3, "only this week's raw rows");
        assert_eq!(r.last_week.queries, 10);
    }

    #[test]
    fn device_companies_ignore_rolled_up_history() {
        let conn = tracker_db();
        conn.execute(
            "INSERT INTO daily_stats (day, client, domain, blocked, count)
             VALUES (date(?1 / 1000, 'unixepoch'), '192.168.1.23', 'log.samsungacr.com', 1, 500)",
            [NOW],
        )
        .unwrap();
        let d = device(
            &conn,
            "192.168.1.23",
            NOW - 24 * HOUR_MS,
            NOW,
            10,
            &Companies::builtin(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            d.companies[0].queries, 3,
            "same source as the tables beside it"
        );
    }
}
