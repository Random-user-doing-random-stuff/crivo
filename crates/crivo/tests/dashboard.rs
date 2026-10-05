//! Dashboard API tests over real HTTP: authentication, statistics, and list
//! management applied live to the blocklist the DNS server uses.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::routing::get;
use crivo::auth;
use crivo::blocklist::LiveBlocklist;
use crivo::companies::Companies;
use crivo::dashboard::{self, Dashboard};
use crivo::lists::Lists;
use crivo::live::Live;
use crivo::storage::{self, Logger, Outcome, QueryLog, now_ms};
use crivo_proto::Name;
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const PASSWORD: &str = "correct horse battery";

struct TestDashboard {
    url: String,
    live: LiveBlocklist,
    logger: Logger,
    db: PathBuf,
    http: reqwest::Client,
    dir: PathBuf,
}

impl Drop for TestDashboard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Starts a dashboard on a free port, with `tracker.example` blocked by a
/// config-file list.
async fn start(name: &str) -> TestDashboard {
    crivo::install_crypto_provider();
    let dir = std::env::temp_dir().join(format!("crivo-dashboard-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config-list.txt");
    std::fs::write(&file, "0.0.0.0 tracker.example\n").unwrap();
    let db = dir.join("crivo.db");
    drop(storage::open(&db).unwrap());

    let live = LiveBlocklist::default();
    let lists = Arc::new(Lists::new(vec![file], vec![], db.clone(), live.clone()).unwrap());
    lists.rebuild().await.unwrap();
    let hash = auth::hash_password(PASSWORD).unwrap();
    let logger = Logger::disabled();
    let state = Dashboard::new(
        db.clone(),
        hash,
        7,
        lists,
        logger.clone(),
        Live::new(Companies::builtin()),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(dashboard::serve(listener, state));

    TestDashboard {
        url,
        live,
        logger,
        db,
        http: reqwest::Client::new(),
        dir,
    }
}

impl TestDashboard {
    async fn request(
        &self,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, reqwest::header::HeaderMap, Value) {
        let mut req = self.http.request(method, format!("{}{path}", self.url));
        if let Some(cookie) = cookie {
            req = req.header(header::COOKIE, cookie);
        }
        if let Some(body) = body {
            req = req
                .header(header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        let res = req.send().await.unwrap();
        let (status, headers) = (res.status(), res.headers().clone());
        let text = res.text().await.unwrap();
        (
            status,
            headers,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    async fn login(&self, password: &str) -> (StatusCode, Option<String>) {
        let (status, headers, _) = self
            .request(
                Method::POST,
                "/api/login",
                None,
                Some(json!({ "password": password })),
            )
            .await;
        let cookie = headers
            .get(header::SET_COOKIE)
            .map(|v| v.to_str().unwrap().to_string());
        (status, cookie)
    }

    /// Logs in and returns the `name=value` part of the session cookie.
    async fn session(&self) -> String {
        let (status, cookie) = self.login(PASSWORD).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        cookie.unwrap().split(';').next().unwrap().to_string()
    }

    fn blocks(&self, name: &str) -> bool {
        self.live.get().is_blocked(&Name::from_ascii(name).unwrap())
    }
}

#[tokio::test]
async fn api_requires_a_session() {
    let d = start("auth").await;
    for path in [
        "/api/summary",
        "/api/devices",
        "/api/lists",
        "/api/top-blocked",
        "/api/session",
    ] {
        let (status, _, body) = d.request(Method::GET, path, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(body["error"], "not logged in");
    }
    let forged = Some("crivo_session=0000");
    let (status, ..) = d.request(Method::GET, "/api/summary", forged, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn login_sets_a_strict_http_only_cookie_and_logout_ends_it() {
    let d = start("login").await;
    let (status, cookie) = d.login(PASSWORD).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let cookie = cookie.unwrap();
    assert!(
        cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"),
        "{cookie}"
    );

    let session = cookie.split(';').next().unwrap();
    let (status, ..) = d
        .request(Method::GET, "/api/session", Some(session), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, ..) = d
        .request(Method::POST, "/api/logout", Some(session), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, ..) = d
        .request(Method::GET, "/api/session", Some(session), None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn wrong_passwords_are_rejected_then_rate_limited() {
    let d = start("ratelimit").await;
    for _ in 0..5 {
        let (status, cookie) = d.login("wrong password").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(cookie.is_none());
    }
    let (status, headers, body) = d
        .request(
            Method::POST,
            "/api/login",
            None,
            Some(json!({ "password": PASSWORD })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "even the right password waits"
    );
    assert!(headers.contains_key(header::RETRY_AFTER));
    assert!(body["error"].as_str().unwrap().contains("too many"));
}

#[tokio::test]
async fn stats_report_logged_queries_and_device_names() {
    let d = start("stats").await;
    let conn = storage::open(&d.db).unwrap();
    let now = now_ms();
    for (client, domain, outcome) in [
        ("192.168.1.10", "example.com", 0),
        ("192.168.1.10", "ads.tracker.example", 2),
        ("192.168.1.11", "ads.tracker.example", 2),
        ("192.168.1.11", "example.org", 1),
    ] {
        conn.execute(
            "INSERT INTO queries (time, client, domain, qtype, outcome, latency_us) VALUES (?1, ?2, ?3, 1, ?4, 50)",
            rusqlite::params![now - 60_000, client, domain, outcome],
        )
        .unwrap();
    }
    let s = d.session().await;
    let s = Some(s.as_str());

    let (status, _, summary) = d
        .request(Method::GET, "/api/summary?hours=24", s, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (summary["queries"].as_i64(), summary["blocked"].as_i64()),
        (Some(4), Some(2))
    );
    assert_eq!(summary["devices"], 2);

    let (_, _, top) = d.request(Method::GET, "/api/top-blocked", s, None).await;
    assert_eq!(top[0]["domain"], "ads.tracker.example");
    assert_eq!(top[0]["devices"], 2);

    let (status, ..) = d
        .request(
            Method::PUT,
            "/api/devices/192.168.1.11",
            s,
            Some(json!({ "name": "  Living room TV " })),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, _, devices) = d.request(Method::GET, "/api/devices", s, None).await;
    let tv = devices
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["client"] == "192.168.1.11")
        .unwrap();
    assert_eq!(tv["name"], "Living room TV");

    let (status, _, detail) = d
        .request(Method::GET, "/api/devices/192.168.1.10", s, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["device"]["queries"], 2);
    assert_eq!(detail["top_blocked"][0]["domain"], "ads.tracker.example");

    let (status, ..) = d
        .request(Method::GET, "/api/devices/not-an-ip", s, None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, ..) = d
        .request(Method::GET, "/api/devices/10.0.0.99", s, None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, ..) = d
        .request(
            Method::PUT,
            "/api/devices/192.168.1.11",
            s,
            Some(json!({ "name": "   " })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, ..) = d
        .request(Method::DELETE, "/api/devices/192.168.1.11", s, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn allowlist_changes_apply_to_dns_immediately() {
    let d = start("allow").await;
    let s = d.session().await;
    let s = Some(s.as_str());
    assert!(d.blocks("cdn.tracker.example"));

    let (status, _, body) = d
        .request(
            Method::POST,
            "/api/allowlist",
            s,
            Some(json!({ "domain": "CDN.tracker.example." })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["domain"], "cdn.tracker.example");
    assert!(!d.blocks("img.cdn.tracker.example"));
    assert!(d.blocks("ads.tracker.example"));

    let (_, _, lists) = d.request(Method::GET, "/api/lists", s, None).await;
    assert_eq!(lists["allowlist"][0]["domain"], "cdn.tracker.example");
    assert_eq!(lists["domains"], 1);
    assert_eq!(lists["files"].as_array().unwrap().len(), 1);

    let (status, ..) = d
        .request(
            Method::DELETE,
            "/api/allowlist/cdn.tracker.example",
            s,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(d.blocks("cdn.tracker.example"));

    let (status, _, body) = d
        .request(
            Method::POST,
            "/api/allowlist",
            s,
            Some(json!({ "domain": "not a domain..x" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("not a valid domain")
    );
}

/// Serves a real blocklist and a page that is not one.
async fn list_server() -> SocketAddr {
    let app = Router::new()
        .route(
            "/list.txt",
            get(|| async {
                "# test list\n0.0.0.0 ads.from-url.example\n0.0.0.0 pixel.from-url.example\n"
            }),
        )
        .route(
            "/page.html",
            get(|| async { "<html><body>Not a list</body></html>" }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    addr
}

#[tokio::test]
async fn url_blocklists_are_downloaded_applied_toggled_and_removed() {
    let d = start("urls").await;
    let lists = list_server().await;
    let s = d.session().await;
    let s = Some(s.as_str());
    assert!(!d.blocks("ads.from-url.example"));

    let url = format!("http://{lists}/list.txt");
    let (status, _, list) = d
        .request(Method::POST, "/api/lists", s, Some(json!({ "url": url })))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(list["domains"], 2);
    assert!(list["error"].is_null());
    assert!(d.blocks("x.ads.from-url.example"));
    let id = list["id"].as_i64().unwrap();

    let (status, _, body) = d
        .request(Method::POST, "/api/lists", s, Some(json!({ "url": url })))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("already been added")
    );

    let (status, _, list) = d
        .request(
            Method::PATCH,
            &format!("/api/lists/{id}"),
            s,
            Some(json!({ "enabled": false })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["enabled"], false);
    assert!(!d.blocks("ads.from-url.example"));

    let (status, ..) = d
        .request(
            Method::PATCH,
            &format!("/api/lists/{id}"),
            s,
            Some(json!({ "enabled": true })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, list) = d
        .request(Method::POST, &format!("/api/lists/{id}/refresh"), s, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(list["updated_at"].as_i64().is_some());
    assert!(d.blocks("ads.from-url.example"));

    let (status, ..) = d
        .request(Method::DELETE, &format!("/api/lists/{id}"), s, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!d.blocks("ads.from-url.example"));
    let (status, ..) = d
        .request(Method::DELETE, &format!("/api/lists/{id}"), s, None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn bad_list_urls_are_rejected_or_recorded() {
    let d = start("badurls").await;
    let lists = list_server().await;
    let s = d.session().await;
    let s = Some(s.as_str());

    for url in ["ftp://example.com/list.txt", "not a url"] {
        let (status, ..) = d
            .request(Method::POST, "/api/lists", s, Some(json!({ "url": url })))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{url}");
    }

    // A reachable URL that isn't a list is kept, with the error shown, so
    // the user can see what went wrong and retry or remove it.
    let url = format!("http://{lists}/page.html");
    let (status, _, list) = d
        .request(Method::POST, "/api/lists", s, Some(json!({ "url": url })))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(list["error"].as_str().unwrap().contains("no domains found"));
    assert_eq!(list["domains"], 0);

    let url = format!("http://{lists}/missing.txt");
    let (_, _, list) = d
        .request(Method::POST, "/api/lists", s, Some(json!({ "url": url })))
        .await;
    assert!(list["error"].as_str().unwrap().contains("404"));
}

#[tokio::test]
async fn pages_get_security_headers_and_unknown_api_paths_404() {
    let d = start("static").await;
    let (status, headers, _) = d.request(Method::GET, "/", None, None).await;
    // 200 with the built frontend, 503 with build instructions without it.
    assert!(
        matches!(status, StatusCode::OK | StatusCode::SERVICE_UNAVAILABLE),
        "{status}"
    );
    let csp = headers
        .get(header::CONTENT_SECURITY_POLICY)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(csp.contains("default-src 'self'") && csp.contains("frame-ancestors 'none'"));
    assert_eq!(headers.get(header::X_FRAME_OPTIONS).unwrap(), "DENY");

    let (status, ..) = d.request(Method::GET, "/api/nope", None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

fn query_log(domain: &str, outcome: Outcome) -> QueryLog {
    QueryLog {
        time: now_ms(),
        client: "192.168.1.23".parse().unwrap(),
        domain: domain.into(),
        qtype: 1,
        outcome,
        latency_us: 20,
    }
}

/// Reads the event stream until `needle` shows up, or fails after 5 s.
async fn read_until(res: &mut reqwest::Response, needle: &str) -> String {
    let mut seen = String::new();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !seen.contains(needle) {
            let chunk = res.chunk().await.unwrap().expect("stream ended early");
            seen.push_str(&String::from_utf8_lossy(&chunk));
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{needle:?} not in feed: {seen:?}"));
    seen
}

#[tokio::test]
async fn feed_requires_a_session() {
    let d = start("feed-auth").await;
    let (status, ..) = d.request(Method::GET, "/api/feed", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn feed_streams_queries_live_and_ends_with_the_session() {
    let d = start("feed").await;
    let session = d.session().await;
    let mut res = d
        .http
        .get(format!("{}/api/feed", d.url))
        .header(header::COOKIE, &session)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(
        res.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );

    // The subscription exists once the response headers arrive.
    d.logger
        .record(query_log("ads.tracker.example", Outcome::Blocked));
    let seen = read_until(&mut res, "ads.tracker.example").await;
    assert!(seen.contains("event: query"), "{seen}");
    assert!(seen.contains(r#""outcome":"blocked""#), "{seen}");

    let (status, ..) = d
        .request(Method::POST, "/api/logout", Some(&session), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    d.logger
        .record(query_log("after-logout.example", Outcome::Forwarded));
    let rest = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut rest = String::new();
        while let Some(chunk) = res.chunk().await.unwrap() {
            rest.push_str(&String::from_utf8_lossy(&chunk));
        }
        rest
    })
    .await
    .expect("feed must end after logout");
    assert!(!rest.contains("after-logout.example"), "{rest}");
}

// A burst of wrong passwords gets exactly five tries. (Whether the requests
// overlap here depends on timing; the guarantee that attempts are counted
// before the slow password check is tested on `LoginLimiter` itself.)
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_wrong_logins_get_no_more_guesses() {
    let d = Arc::new(start("concurrent-login").await);
    let attempts = (0..40).map(|_| {
        let d = d.clone();
        tokio::spawn(async move { d.login("wrong password").await.0 })
    });
    let mut unauthorized = 0;
    let mut limited = 0;
    for a in attempts {
        match a.await.unwrap() {
            StatusCode::UNAUTHORIZED => unauthorized += 1,
            StatusCode::TOO_MANY_REQUESTS => limited += 1,
            other => panic!("unexpected {other}"),
        }
    }
    assert_eq!((unauthorized, limited), (5, 35));
}

#[tokio::test]
async fn companies_and_weekly_report_endpoints() {
    let d = start("companies").await;
    let conn = storage::open(&d.db).unwrap();
    let now = now_ms();
    for (client, domain, outcome) in [
        ("192.168.1.23", "log.samsungacr.com", 2),
        ("192.168.1.23", "log.samsungacr.com", 2),
        ("192.168.1.31", "inapps.appsflyer.com", 0),
        ("192.168.1.31", "example.com", 0),
    ] {
        conn.execute(
            "INSERT INTO queries (time, client, domain, qtype, outcome, latency_us) VALUES (?1, ?2, ?3, 1, ?4, 50)",
            rusqlite::params![now - 60_000, client, domain, outcome],
        )
        .unwrap();
    }
    let s = d.session().await;
    let s = Some(s.as_str());

    let (status, _, body) = d.request(Method::GET, "/api/companies", s, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["duckduckgo"], false, "only the built-in list in tests");
    assert_eq!(body["companies"][0]["company"], "Samsung");
    assert_eq!(body["companies"][0]["blocked"], 2);
    assert_eq!(body["companies"][1]["company"], "AppsFlyer");
    assert_eq!(
        body["companies"].as_array().unwrap().len(),
        2,
        "example.com has no company"
    );

    let (_, _, top) = d.request(Method::GET, "/api/top-blocked", s, None).await;
    assert_eq!(top[0]["company"], "Samsung");

    let (status, _, body) = d
        .request(Method::GET, "/api/devices/192.168.1.23/report", s, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let report = &body["report"];
    assert_eq!(report["this_week"]["queries"], 2);
    assert_eq!(report["this_week"]["companies"], 1);
    assert_eq!(report["companies"][0]["company"], "Samsung");
    assert_eq!(report["top_blocked"][0]["domain"], "log.samsungacr.com");

    let (status, _, detail) = d
        .request(Method::GET, "/api/devices/192.168.1.31", s, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["companies"][0]["company"], "AppsFlyer");

    let (_, _, data) = d.request(Method::GET, "/api/tracker-data", s, None).await;
    assert_eq!(data["duckduckgo"], false);

    let (status, ..) = d
        .request(Method::GET, "/api/devices/nope/report", s, None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, ..) = d.request(Method::GET, "/api/companies", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
