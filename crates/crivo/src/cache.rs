//! A response cache that respects TTLs and a size limit.
//!
//! Time is passed in as `now` instead of read from the clock, so the tests
//! can move it forward.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crivo_proto::{Message, Question, RData, Record, rcode};

/// Type of the EDNS OPT pseudo-record.
const OPT: u16 = 41;

/// No answer is cached for longer than a day, whatever its TTL says.
const MAX_TTL: Duration = Duration::from_secs(86_400);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    /// Lowercase, because DNS names are case-insensitive.
    name: String,
    qtype: u16,
    qclass: u16,
}

impl Key {
    fn new(q: &Question) -> Self {
        Self {
            name: q.name.to_string().to_ascii_lowercase(),
            qtype: q.qtype,
            qclass: q.qclass,
        }
    }
}

struct Entry {
    response: Message,
    inserted: Instant,
    expires: Instant,
}

pub struct Cache {
    entries: HashMap<Key, Entry>,
    capacity: usize,
}

impl Cache {
    /// A cache holding at most `capacity` answers. 0 disables caching.
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            capacity,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The cached answer to `query`, rewritten for it: the query's ID, its
    /// question (with the client's exact case), TTLs counted down by the
    /// time spent in the cache, and no OPT record unless the query had one.
    pub fn get(&mut self, query: &Message, now: Instant) -> Option<Message> {
        let [question] = query.questions.as_slice() else {
            return None;
        };
        let key = Key::new(question);
        let entry = self.entries.get(&key)?;
        if entry.expires <= now {
            self.entries.remove(&key);
            return None;
        }
        let elapsed =
            u32::try_from(now.duration_since(entry.inserted).as_secs()).unwrap_or(u32::MAX);
        let mut response = entry.response.clone();
        response.header.id = query.header.id;
        response.header.rd = query.header.rd;
        response.questions = query.questions.clone();
        for record in records_mut(&mut response) {
            record.ttl = record.ttl.saturating_sub(elapsed);
        }
        // An OPT record may only be sent to clients that used EDNS
        // (RFC 6891 section 7), and the cached one came from another query.
        if !query.additionals.iter().any(|r| r.data.rtype() == OPT) {
            response.additionals.retain(|r| r.data.rtype() != OPT);
        }
        Some(response)
    }

    /// Stores `response` if it is cacheable. When the cache is full, expired
    /// entries are dropped first, then the entry closest to expiring.
    pub fn insert(&mut self, response: Message, now: Instant) {
        let Some(ttl) = cache_ttl(&response) else {
            return;
        };
        let [question] = response.questions.as_slice() else {
            return;
        };
        if self.capacity == 0 {
            return;
        }
        let key = Key::new(question);
        if self.entries.len() >= self.capacity && !self.entries.contains_key(&key) {
            // ponytail: O(n) scan per insert when full; fine at home-network
            // sizes, use an expiry-ordered index if the cache grows large.
            self.entries.retain(|_, e| e.expires > now);
            if self.entries.len() >= self.capacity
                && let Some(oldest) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, e)| e.expires)
                    .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(
            key,
            Entry {
                response,
                inserted: now,
                expires: now + ttl,
            },
        );
    }
}

/// Every record whose TTL means time-to-live. The OPT pseudo-record uses its
/// TTL field for EDNS flags, so it is left out.
fn records_mut(m: &mut Message) -> impl Iterator<Item = &mut Record> {
    m.answers
        .iter_mut()
        .chain(&mut m.authorities)
        .chain(&mut m.additionals)
        .filter(|r| r.data.rtype() != OPT)
}

/// How long `response` may be cached, or `None` if it must not be.
///
/// Positive answers live as long as their shortest TTL. Negative answers
/// (NXDOMAIN, or NOERROR with no answer) live as long as the SOA in the
/// authority section allows (RFC 2308 section 5). Errors, truncated answers,
/// answers to CD queries and negative answers without an SOA are not cached.
fn cache_ttl(response: &Message) -> Option<Duration> {
    // CD ("checking disabled") answers skipped DNSSEC validation upstream;
    // serving one from the cache would hand unvalidated data to clients
    // that asked for validation.
    let checking_disabled = response.header.z & 1 != 0;
    if response.header.tc || checking_disabled || response.questions.len() != 1 {
        return None;
    }
    let ttl = match response.header.rcode {
        rcode::NOERROR if !response.answers.is_empty() => response
            .answers
            .iter()
            .chain(&response.authorities)
            .chain(&response.additionals)
            .filter(|r| r.data.rtype() != OPT)
            .map(|r| r.ttl)
            .min()?,
        rcode::NOERROR | rcode::NXDOMAIN => {
            response.authorities.iter().find_map(|r| match r.data {
                RData::Soa { minimum, .. } => Some(r.ttl.min(minimum)),
                _ => None,
            })?
        }
        _ => return None,
    };
    (ttl > 0).then(|| Duration::from_secs(u64::from(ttl)).min(MAX_TTL))
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crivo_proto::{Header, Name, Record, class, rtype};

    fn question(name: &str, qtype: u16) -> Question {
        Question {
            name: Name::from_ascii(name).unwrap(),
            qtype,
            qclass: class::IN,
        }
    }

    fn query(id: u16, name: &str) -> Message {
        Message {
            header: Header {
                id,
                rd: true,
                ..Header::default()
            },
            questions: vec![question(name, rtype::A)],
            ..Message::default()
        }
    }

    fn record(name: &str, ttl: u32, data: RData) -> Record {
        Record {
            name: Name::from_ascii(name).unwrap(),
            class: class::IN,
            ttl,
            data,
        }
    }

    fn answer(name: &str, ttls: &[u32]) -> Message {
        Message {
            header: Header {
                id: 1,
                qr: true,
                ..Header::default()
            },
            questions: vec![question(name, rtype::A)],
            answers: ttls
                .iter()
                .map(|&ttl| record(name, ttl, RData::A(Ipv4Addr::new(192, 0, 2, 1))))
                .collect(),
            ..Message::default()
        }
    }

    fn soa(ttl: u32, minimum: u32) -> Record {
        record(
            "example.com",
            ttl,
            RData::Soa {
                mname: Name::from_ascii("ns.example.com").unwrap(),
                rname: Name::from_ascii("admin.example.com").unwrap(),
                serial: 1,
                refresh: 1,
                retry: 1,
                expire: 1,
                minimum,
            },
        )
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn hit_rewrites_id_question_and_counts_ttls_down() {
        let mut cache = Cache::new(10);
        let t0 = Instant::now();
        cache.insert(answer("example.com", &[300]), t0);

        let q = query(0xBEEF, "ExAmPlE.com");
        let hit = cache.get(&q, t0 + secs(100)).unwrap();
        assert_eq!(hit.header.id, 0xBEEF);
        assert!(hit.header.qr);
        assert_eq!(hit.questions, q.questions);
        assert_eq!(hit.answers[0].ttl, 200);
    }

    #[test]
    fn entries_expire_at_their_shortest_ttl() {
        let mut cache = Cache::new(10);
        let t0 = Instant::now();
        cache.insert(answer("example.com", &[300, 60]), t0);
        assert!(cache.get(&query(1, "example.com"), t0 + secs(59)).is_some());
        assert!(cache.get(&query(1, "example.com"), t0 + secs(60)).is_none());
        assert!(cache.is_empty(), "expired entry is removed on lookup");
    }

    #[test]
    fn misses_on_other_names_types_and_multi_question_queries() {
        let mut cache = Cache::new(10);
        let t0 = Instant::now();
        cache.insert(answer("example.com", &[300]), t0);
        assert!(cache.get(&query(1, "example.org"), t0).is_none());
        let mut aaaa = query(1, "example.com");
        aaaa.questions[0].qtype = rtype::AAAA;
        assert!(cache.get(&aaaa, t0).is_none());
        let mut two = query(1, "example.com");
        two.questions.push(two.questions[0].clone());
        assert!(cache.get(&two, t0).is_none());
    }

    #[test]
    fn opt_record_is_not_a_ttl_and_only_goes_to_edns_clients() {
        let mut response = answer("example.com", &[300]);
        let opt_flags = 0x8000; // DO bit, not a TTL
        let opt = Record {
            name: Name::root(),
            class: 1232,
            ttl: opt_flags,
            data: RData::Unknown {
                rtype: OPT,
                data: vec![],
            },
        };
        response.additionals.push(opt.clone());
        assert_eq!(cache_ttl(&response), Some(secs(300)));
        let mut cache = Cache::new(10);
        let t0 = Instant::now();
        cache.insert(response, t0);
        let mut edns_query = query(1, "example.com");
        edns_query.additionals = vec![opt.clone()];
        let hit = cache.get(&edns_query, t0 + secs(10)).unwrap();
        assert_eq!(hit.additionals, [opt]);
        assert_eq!(hit.answers[0].ttl, 290);

        let hit = cache.get(&query(1, "example.com"), t0 + secs(10)).unwrap();
        assert!(
            hit.additionals.is_empty(),
            "no OPT for a query without EDNS"
        );
    }

    #[test]
    fn negative_answers_use_the_soa() {
        let mut nx = answer("nope.example.com", &[]);
        nx.header.rcode = rcode::NXDOMAIN;
        assert_eq!(cache_ttl(&nx), None, "no SOA, not cached");
        nx.authorities.push(soa(3600, 300));
        assert_eq!(cache_ttl(&nx), Some(secs(300)));
        nx.authorities[0] = soa(60, 300);
        assert_eq!(cache_ttl(&nx), Some(secs(60)));

        let mut nodata = answer("example.com", &[]);
        nodata.authorities.push(soa(900, 900));
        assert_eq!(cache_ttl(&nodata), Some(secs(900)));
    }

    #[test]
    fn errors_truncated_and_zero_ttl_are_not_cached() {
        let mut servfail = answer("example.com", &[300]);
        servfail.header.rcode = rcode::SERVFAIL;
        assert_eq!(cache_ttl(&servfail), None);

        let mut truncated = answer("example.com", &[300]);
        truncated.header.tc = true;
        assert_eq!(cache_ttl(&truncated), None);

        let mut checking_disabled = answer("example.com", &[300]);
        checking_disabled.header.z = 0b001; // CD
        assert_eq!(cache_ttl(&checking_disabled), None);
        let mut authentic = answer("example.com", &[300]);
        authentic.header.z = 0b010; // AD is fine to cache
        assert_eq!(cache_ttl(&authentic), Some(secs(300)));

        assert_eq!(cache_ttl(&answer("example.com", &[0])), None);
        assert_eq!(
            cache_ttl(&answer("example.com", &[u32::MAX])),
            Some(MAX_TTL)
        );

        let mut cache = Cache::new(10);
        cache.insert(servfail, Instant::now());
        assert!(cache.is_empty());
    }

    #[test]
    fn full_cache_evicts_expired_then_soonest_to_expire() {
        let mut cache = Cache::new(2);
        let t0 = Instant::now();
        cache.insert(answer("a.com", &[10]), t0);
        cache.insert(answer("b.com", &[100]), t0);
        cache.insert(answer("c.com", &[50]), t0);
        assert_eq!(cache.len(), 2);
        assert!(
            cache.get(&query(1, "a.com"), t0).is_none(),
            "a expires first"
        );
        assert!(cache.get(&query(1, "b.com"), t0).is_some());
        assert!(cache.get(&query(1, "c.com"), t0).is_some());

        // Replacing an existing key never evicts anything.
        cache.insert(answer("b.com", &[100]), t0);
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn zero_capacity_disables_the_cache() {
        let mut cache = Cache::new(0);
        cache.insert(answer("example.com", &[300]), Instant::now());
        assert!(cache.is_empty());
    }
}
