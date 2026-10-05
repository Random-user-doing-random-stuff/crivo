//! Which company is behind a domain, for the privacy report.
//!
//! Sources, later ones taking precedence:
//! 1. A small built-in list (our own) of app and smart-TV trackers that
//!    DuckDuckGo's lists don't cover.
//! 2. DuckDuckGo's web tracker list.
//! 3. DuckDuckGo's app tracker list, whose entities also record what each
//!    company's trackers collect ("signals").
//!
//! Only trackers DuckDuckGo blocks by default count. Its lists also describe
//! domains it deliberately lets through, such as `youtube.com` or CDNs
//! (`"default": "ignore"`); counting those would call ordinary browsing
//! "tracking".
//!
//! DuckDuckGo's lists are licensed CC BY-NC-SA 4.0. They are downloaded at
//! runtime, never stored in this repository, and credited in the dashboard.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, bail};
use serde::Deserialize;
use tracing::{info, warn};

use crate::live::Live;

pub const WEB_URL: &str =
    "https://staticcdn.duckduckgo.com/trackerblocking/v6/current/extension-tds.json";
pub const APP_URL: &str =
    "https://raw.githubusercontent.com/duckduckgo/tracker-blocklists/main/app/android-tds.json";
const WEB_FILE: &str = "duckduckgo-web-tds.json";
const APP_FILE: &str = "duckduckgo-app-tds.json";
/// The lists change slowly; refresh weekly.
const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);
const MAX_DOWNLOAD: usize = 32 * 1024 * 1024;

/// Trackers DuckDuckGo's lists miss, mostly in apps and smart TVs. Names
/// follow DuckDuckGo's display names so the two sources group together.
const BUILTIN: &[(&str, &str)] = &[
    ("adjust.com", "Adjust"),
    ("adjust.io", "Adjust"),
    ("alphonso.tv", "Alphonso"),
    ("amplitude.com", "Amplitude"),
    ("app-measurement.com", "Google"),
    ("app.link", "Branch"),
    ("appsflyer.com", "AppsFlyer"),
    ("appsflyersdk.com", "AppsFlyer"),
    ("branch.io", "Branch"),
    ("crashlytics.com", "Google"),
    ("hotjar.com", "Hotjar"),
    ("lgsmartad.com", "LG"),
    ("lgtvsdp.com", "LG"),
    ("mixpanel.com", "Mixpanel"),
    ("samsungacr.com", "Samsung"),
    ("samsungads.com", "Samsung"),
    ("samsungcloudsolution.com", "Samsung"),
    ("segment.com", "Twilio Segment"),
    ("segment.io", "Twilio Segment"),
];

#[derive(Debug, Default)]
pub struct Companies {
    by_domain: HashMap<String, String>,
    collects: HashMap<String, Vec<String>>,
    from_duckduckgo: bool,
}

impl Companies {
    /// Only the built-in list.
    pub fn builtin() -> Self {
        Self {
            by_domain: BUILTIN
                .iter()
                .map(|&(d, c)| (d.to_string(), c.to_string()))
                .collect(),
            ..Self::default()
        }
    }

    /// The built-in list plus DuckDuckGo's web list and, if given, its app list.
    pub fn with_duckduckgo(web: &[u8], app: Option<&[u8]>) -> anyhow::Result<Self> {
        let mut companies = Self::builtin();
        let web: TrackerList =
            serde_json::from_slice(web).context("reading DuckDuckGo's web tracker list")?;
        for (domain, tracker) in web.trackers.iter().filter(|(_, t)| t.blocks()) {
            companies.by_domain.insert(
                domain.to_ascii_lowercase(),
                tracker.owner.company().to_string(),
            );
        }
        if let Some(app) = app {
            let app: TrackerList =
                serde_json::from_slice(app).context("reading DuckDuckGo's app tracker list")?;
            let mut collects: HashMap<String, BTreeSet<String>> = HashMap::new();
            for (domain, tracker) in app.trackers.iter().filter(|(_, t)| t.blocks()) {
                let company = tracker.owner.company().to_string();
                if let Some(entity) = app.entities.get(&tracker.owner.name) {
                    collects
                        .entry(company.clone())
                        .or_default()
                        .extend(entity.signals.iter().cloned());
                }
                companies
                    .by_domain
                    .insert(domain.to_ascii_lowercase(), company);
            }
            companies.collects = collects
                .into_iter()
                .map(|(c, s)| (c, s.into_iter().collect()))
                .collect();
        }
        if companies.by_domain.len() <= BUILTIN.len() {
            bail!("DuckDuckGo's tracker list contained no trackers");
        }
        companies.from_duckduckgo = true;
        Ok(companies)
    }

    /// The company behind `domain` (lowercase, no trailing dot), checking
    /// the domain and then each parent domain, like the blocklist.
    pub fn company(&self, domain: &str) -> Option<&str> {
        let mut rest = domain;
        loop {
            if let Some(company) = self.by_domain.get(rest) {
                return Some(company);
            }
            rest = &rest[rest.find('.')? + 1..];
        }
    }

    /// What this company's app trackers collect, per DuckDuckGo, such as
    /// `device_model` or `unique_identifier`. Empty when unknown.
    pub fn collects(&self, company: &str) -> &[String] {
        self.collects.get(company).map_or(&[], Vec::as_slice)
    }

    /// Whether DuckDuckGo's data is loaded (the dashboard then credits it).
    pub fn from_duckduckgo(&self) -> bool {
        self.from_duckduckgo
    }

    pub fn len(&self) -> usize {
        self.by_domain.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_domain.is_empty()
    }
}

/// DuckDuckGo names products like "Google Ads (Google)": the company is the
/// part in parentheses.
fn parent(display: &str) -> &str {
    display
        .strip_suffix(')')
        .and_then(|s| s.rfind(" (").map(|i| &s[i + 2..]))
        .filter(|p| !p.is_empty())
        .unwrap_or(display)
}

/// The shape shared by DuckDuckGo's web and app lists.
#[derive(Deserialize)]
struct TrackerList {
    #[serde(default)]
    trackers: HashMap<String, Tracker>,
    #[serde(default)]
    entities: HashMap<String, Entity>,
}

#[derive(Deserialize)]
struct Tracker {
    owner: Owner,
    default: Option<String>,
}

impl Tracker {
    fn blocks(&self) -> bool {
        self.default.as_deref() == Some("block")
    }
}

#[derive(Deserialize)]
struct Owner {
    name: String,
    #[serde(rename = "displayName")]
    display_name: Option<String>,
}

impl Owner {
    fn company(&self) -> &str {
        parent(self.display_name.as_deref().unwrap_or(&self.name))
    }
}

#[derive(Deserialize)]
struct Entity {
    #[serde(default)]
    signals: Vec<String>,
}

/// Builds from the lists saved in `dir`, or the built-in list alone if they
/// are missing or unreadable.
pub fn load_saved(dir: &Path) -> Companies {
    let Ok(web) = std::fs::read(dir.join(WEB_FILE)) else {
        return Companies::builtin();
    };
    let app = std::fs::read(dir.join(APP_FILE)).ok();
    Companies::with_duckduckgo(&web, app.as_deref()).unwrap_or_else(|e| {
        warn!("saved tracker company data is unusable, using the built-in list: {e:#}");
        Companies::builtin()
    })
}

/// Downloads DuckDuckGo's lists when they are missing or a week old,
/// checking every few hours, and swaps the result into `live`.
pub async fn refresh_forever(live: Live<Companies>, dir: PathBuf) {
    crate::install_crypto_provider();
    let http = match reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .user_agent(concat!("crivo/", env!("CARGO_PKG_VERSION")))
        .build()
    {
        Ok(http) => http,
        Err(e) => {
            warn!("tracker company data won't be downloaded: {e}");
            return;
        }
    };
    loop {
        if is_stale(&dir.join(WEB_FILE)) {
            match refresh(&http, &dir).await {
                Ok(companies) => {
                    info!(
                        domains = companies.len(),
                        "tracker company data updated from DuckDuckGo"
                    );
                    live.replace(companies);
                }
                Err(e) => warn!("updating tracker company data failed: {e:#}"),
            }
        }
        tokio::time::sleep(CHECK_EVERY).await;
    }
}

fn is_stale(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map_or(true, |t| {
            SystemTime::now().duration_since(t).unwrap_or_default() >= MAX_AGE
        })
}

/// Downloads both lists, checks they parse, then saves them atomically.
async fn refresh(http: &reqwest::Client, dir: &Path) -> anyhow::Result<Companies> {
    let web = fetch(http, WEB_URL).await?;
    // The app list only adds detail; carry on without it.
    let app = match fetch(http, APP_URL).await {
        Ok(app) => Some(app),
        Err(e) => {
            warn!("DuckDuckGo's app tracker list could not be downloaded: {e:#}");
            None
        }
    };
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let companies = Companies::with_duckduckgo(&web, app.as_deref())?;
        std::fs::create_dir_all(&dir)?;
        save(&dir.join(WEB_FILE), &web)?;
        if let Some(app) = &app {
            save(&dir.join(APP_FILE), app)?;
        }
        Ok(companies)
    })
    .await?
}

async fn fetch(http: &reqwest::Client, url: &str) -> anyhow::Result<Vec<u8>> {
    let mut response = http.get(url).send().await?.error_for_status()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > MAX_DOWNLOAD {
            bail!("{url} is larger than {} MB", MAX_DOWNLOAD / 1024 / 1024);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn save(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEB: &str = r#"{
        "readme": "ignored",
        "trackers": {
            "doubleclick.net": { "owner": { "name": "Google LLC", "displayName": "Google Ads (Google)" }, "default": "block", "prevalence": 0.1 },
            "google-analytics.com": { "owner": { "name": "Google LLC", "displayName": "Google Analytics (Google)" }, "default": "block" },
            "scorecardresearch.com": { "owner": { "name": "comScore, Inc", "displayName": "comScore" }, "default": "block" },
            "mixpanel.com": { "owner": { "name": "Mixpanel, Inc." }, "default": "block" },
            "youtube.com": { "owner": { "name": "Google LLC", "displayName": "Youtube (Google)" }, "default": "ignore" }
        },
        "domains": { "youtube.com": "Google LLC" },
        "entities": {}
    }"#;

    const APP: &str = r#"{
        "trackers": {
            "graph.facebook.com": { "owner": { "name": "Facebook, Inc.", "displayName": "Facebook" }, "default": "block" },
            "taboola.com": { "owner": { "name": "Taboola, Inc.", "displayName": "Taboola" }, "default": "block" },
            "gstatic.com": { "owner": { "name": "Google LLC", "displayName": "Google" }, "default": "ignore" }
        },
        "entities": {
            "Facebook, Inc.": { "score": 1, "signals": ["unique_identifier", "device_model", "unique_identifier"] }
        }
    }"#;

    fn ddg() -> Companies {
        Companies::with_duckduckgo(WEB.as_bytes(), Some(APP.as_bytes())).unwrap()
    }

    #[test]
    fn companies_group_products_under_their_parent() {
        assert_eq!(parent("Google Ads (Google)"), "Google");
        assert_eq!(parent("Google"), "Google");
        assert_eq!(parent("Odd (Name) Inc"), "Odd (Name) Inc");
        let c = ddg();
        assert_eq!(c.company("doubleclick.net"), Some("Google"));
        assert_eq!(c.company("www.google-analytics.com"), Some("Google"));
        assert_eq!(c.company("sb.scorecardresearch.com"), Some("comScore"));
        // No display name: the entity name is used.
        assert_eq!(c.company("api.mixpanel.com"), Some("Mixpanel, Inc."));
    }

    #[test]
    fn company_lookup_walks_parent_domains_only() {
        let c = ddg();
        assert_eq!(c.company("googleads.g.doubleclick.net"), Some("Google"));
        assert_eq!(c.company("notdoubleclick.net"), None);
        assert_eq!(c.company("net"), None);
        assert_eq!(c.company("example.com"), None);
        assert_eq!(c.company(""), None);
    }

    #[test]
    fn domains_duckduckgo_lets_through_are_not_trackers() {
        let c = ddg();
        assert_eq!(c.company("www.youtube.com"), None);
        assert_eq!(c.company("fonts.gstatic.com"), None);
    }

    #[test]
    fn companies_from_the_app_list_and_what_they_collect() {
        let c = ddg();
        assert_eq!(c.company("cdn.taboola.com"), Some("Taboola"));
        assert_eq!(
            c.collects("Facebook"),
            ["device_model", "unique_identifier"]
        );
        assert!(c.collects("Taboola").is_empty());
        assert!(c.from_duckduckgo());
    }

    #[test]
    fn builtin_companies_fill_the_gaps() {
        let builtin = Companies::builtin();
        assert!(!builtin.from_duckduckgo());
        assert_eq!(builtin.company("log.samsungacr.com"), Some("Samsung"));
        assert_eq!(builtin.company("inapps.appsflyer.com"), Some("AppsFlyer"));
        // With DuckDuckGo loaded, the built-in entries are still there, and
        // DuckDuckGo wins where both have a domain.
        let c = ddg();
        assert_eq!(c.company("api2.branch.io"), Some("Branch"));
        assert_eq!(c.company("mixpanel.com"), Some("Mixpanel, Inc."));
    }

    #[test]
    fn bad_duckduckgo_data_is_rejected() {
        assert!(Companies::with_duckduckgo(b"not json", None).is_err());
        assert!(Companies::with_duckduckgo(br#"{"trackers": {}}"#, None).is_err());
        assert!(Companies::with_duckduckgo(WEB.as_bytes(), Some(b"{not json")).is_err());
    }

    #[test]
    fn saved_lists_load_and_fall_back_to_builtin() {
        let dir = std::env::temp_dir().join(format!("crivo-companies-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!load_saved(&dir).from_duckduckgo(), "nothing saved yet");
        assert!(is_stale(&dir.join(WEB_FILE)));
        save(&dir.join(WEB_FILE), WEB.as_bytes()).unwrap();
        assert!(!is_stale(&dir.join(WEB_FILE)));
        let loaded = load_saved(&dir);
        assert!(loaded.from_duckduckgo());
        assert_eq!(loaded.company("doubleclick.net"), Some("Google"));
        save(&dir.join(WEB_FILE), b"garbage").unwrap();
        assert!(
            !load_saved(&dir).from_duckduckgo(),
            "unusable data falls back"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
