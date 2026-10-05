//! Domain blocking with suffix matching: blocking `tracker.com` also blocks
//! every subdomain such as `a.b.tracker.com`.

use std::collections::HashSet;
use std::net::IpAddr;
use std::path::Path;

use anyhow::Context;
use crivo_proto::Name;

/// Entries in common hosts files that are not real blocklist domains.
const HOSTS_BOILERPLATE: [&str; 6] = [
    "localhost",
    "localhost.localdomain",
    "local",
    "broadcasthost",
    "ip6-localhost",
    "ip6-loopback",
];

#[derive(Debug, Default)]
pub struct Blocklist {
    blocked: HashSet<String>,
    allowed: HashSet<String>,
}

impl Blocklist {
    /// Reads every hosts file in `paths` and adds the `allowlist`.
    pub fn load(paths: &[impl AsRef<Path>], allowlist: &[String]) -> anyhow::Result<Self> {
        let mut list = Self::default();
        for path in paths {
            let path = path.as_ref();
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading blocklist {}", path.display()))?;
            list.add_hosts(&text);
        }
        for domain in allowlist {
            list.allow(domain);
        }
        Ok(list)
    }

    /// Adds the domains in a hosts-format list and returns how many it read.
    ///
    /// Accepts both `0.0.0.0 ads.example.com` lines and bare `ads.example.com`
    /// lines. `#` starts a comment.
    pub fn add_hosts(&mut self, text: &str) -> usize {
        let before = self.blocked.len();
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or_default();
            // The leading IP of `IP domain...` lines is not a domain.
            let fields = line
                .split_whitespace()
                .filter(|f| f.parse::<IpAddr>().is_err());
            for field in fields {
                if let Some(domain) = normalize(field)
                    && !HOSTS_BOILERPLATE.contains(&domain.as_str())
                {
                    self.blocked.insert(domain);
                }
            }
        }
        self.blocked.len() - before
    }

    /// Never blocks `domain` or its subdomains, whatever the blocklists say.
    pub fn allow(&mut self, domain: &str) {
        if let Some(domain) = normalize(domain) {
            self.allowed.insert(domain);
        }
    }

    pub fn len(&self) -> usize {
        self.blocked.len()
    }

    pub fn is_empty(&self) -> bool {
        self.blocked.is_empty()
    }

    /// Checks `name` and each of its parent domains, so the cost depends on
    /// the number of labels, not on the size of the lists.
    pub fn is_blocked(&self, name: &Name) -> bool {
        let labels: Vec<String> = name
            .labels()
            .iter()
            .map(|l| String::from_utf8_lossy(l).to_ascii_lowercase())
            .collect();
        let suffixes = (0..labels.len()).map(|i| labels[i..].join("."));
        let mut blocked = false;
        for suffix in suffixes {
            if self.allowed.contains(&suffix) {
                return false;
            }
            blocked |= self.blocked.contains(&suffix);
        }
        blocked
    }
}

/// Lowercase without a trailing dot, or `None` if it is not a valid name.
fn normalize(domain: &str) -> Option<String> {
    let domain = domain.trim_end_matches('.').to_ascii_lowercase();
    let valid = !domain.is_empty() && Name::from_ascii(&domain).is_ok();
    valid.then_some(domain)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(s: &str) -> Name {
        Name::from_ascii(s).unwrap()
    }

    fn list(hosts: &str) -> Blocklist {
        let mut list = Blocklist::default();
        list.add_hosts(hosts);
        list
    }

    #[test]
    fn reads_hosts_and_plain_formats() {
        let mut list = Blocklist::default();
        let added = list.add_hosts(
            "# a comment\n\
             0.0.0.0 ads.example.com\n\
             127.0.0.1 tracker.net metrics.tracker.net # trailing comment\n\
             :: ipv6.example\n\
             plain.example.org\n\
             \n   \n",
        );
        assert_eq!(added, 5);
        for domain in [
            "ads.example.com",
            "tracker.net",
            "metrics.tracker.net",
            "ipv6.example",
            "plain.example.org",
        ] {
            assert!(list.is_blocked(&name(domain)), "{domain}");
        }
    }

    #[test]
    fn skips_hosts_boilerplate_and_invalid_names() {
        let list = list(
            "127.0.0.1 localhost localhost.localdomain\n\
             255.255.255.255 broadcasthost\n\
             ::1 ip6-localhost ip6-loopback\n\
             0.0.0.0 0.0.0.0\n\
             0.0.0.0 bad..name\n",
        );
        assert!(list.is_empty(), "{list:?}");
    }

    #[test]
    fn blocks_subdomains_but_not_parents_or_lookalikes() {
        let list = list("0.0.0.0 tracker.com");
        assert!(list.is_blocked(&name("tracker.com")));
        assert!(list.is_blocked(&name("a.b.tracker.com")));
        assert!(!list.is_blocked(&name("com")));
        assert!(!list.is_blocked(&name("nottracker.com")));
        assert!(!list.is_blocked(&name("tracker.com.evil.org")));
        assert!(!list.is_blocked(&Name::root()));
    }

    #[test]
    fn matching_ignores_case_and_trailing_dots() {
        let list = list("0.0.0.0 Tracker.COM.");
        assert!(list.is_blocked(&name("tracker.com")));
        assert!(list.is_blocked(&name("WWW.TRACKER.com")));
    }

    #[test]
    fn allowlist_beats_blocklist_for_the_domain_and_its_subdomains() {
        let mut list = list("0.0.0.0 tracker.com");
        list.allow("cdn.tracker.com");
        assert!(list.is_blocked(&name("tracker.com")));
        assert!(list.is_blocked(&name("ads.tracker.com")));
        assert!(!list.is_blocked(&name("cdn.tracker.com")));
        assert!(!list.is_blocked(&name("img.cdn.tracker.com")));
    }

    #[test]
    fn load_reads_files_and_reports_missing_ones() {
        let path = std::env::temp_dir().join(format!("crivo-blocklist-{}.txt", std::process::id()));
        std::fs::write(&path, "0.0.0.0 ads.example.com\n").unwrap();
        let list = Blocklist::load(&[&path], &["safe.ads.example.com".into()]).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(list.len(), 1);
        assert!(list.is_blocked(&name("x.ads.example.com")));
        assert!(!list.is_blocked(&name("safe.ads.example.com")));

        let err = Blocklist::load(&[&path], &[]).unwrap_err();
        assert!(err.to_string().contains("reading blocklist"), "{err}");
    }
}
