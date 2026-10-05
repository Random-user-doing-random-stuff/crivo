# Design notes

## Why the DNS protocol is hand-written

DNS messages are simple enough to implement completely, and doing so is the
point of the project: every byte Crivo reads from the network goes through
code that is understood, tested and fuzzed here. A hand-written parser also
keeps `crivo-proto` free of I/O and of dependencies other than `thiserror`.

hickory-proto is used only in tests, as a reference implementation to compare
against.

## Parsing untrusted input safely

- **No panics.** Clippy denies `unwrap`, `expect`, `panic!` and slice indexing
  in the library. Every read goes through a bounds-checked `Reader` that
  returns `Error::Truncated` instead of reading past the end.
- **Counts are not trusted.** The header says how many records follow, but
  the parser never preallocates from those counts. A message that claims
  65,535 answers and contains none fails with `Truncated`, without allocating
  memory for 65,535 records.
- **Record data is checked against its declared length.** A record whose
  decoded data is shorter or longer than its `RDLENGTH` is rejected, so a
  record cannot read into its neighbour.

## Name compression

A compressed name ends with a 2-byte pointer to an earlier offset in the
message where the rest of the name is written.

**Reading.** A pointer loop (a pointer that leads back to itself) would make
a naive parser spin forever. Crivo requires every pointer to point *strictly
before the start of the segment it was found in*. Positions can therefore only
decrease, so a chain of pointers always ends. The 255-byte name limit is
enforced across pointers too.

**Writing.** The writer keeps a map from every name suffix it has written to
its offset. Each new name is written label by label until the remaining
suffix is already in the map, and then a pointer replaces the rest. The map is
case-exact, so a parse/serialize round trip never changes the case of a name.
Offsets that do not fit in 14 bits are not recorded.

Only the RFC 1035 record types (NS, CNAME, SOA, PTR, MX) are compressed.
Other types are kept as raw bytes, which is safe because newer types are not
allowed to contain compressed names (RFC 3597 section 4).

## Section counts

`Header` holds only the ID and flags. The four section counts are derived
from the section lengths when serializing, so they can never disagree with
the data.

## Forwarding

Each query is handled in its own task, so a slow upstream never holds up
other queries.

- **Same transport both ways.** A UDP query is forwarded over UDP and a TCP
  query over TCP. If an answer is too big for UDP, the upstream sets the
  truncation (TC) bit, the client retries over TCP, and that retry is
  forwarded over TCP. Crivo never has to truncate anything itself.
- **The original bytes are forwarded.** The client's query, including its
  EDNS options, goes upstream untouched, and the upstream's reply comes back
  untouched. Crivo parses both to validate them, not to rebuild them.
- **Replies must match.** A reply is accepted only if it has the query's ID
  and the same question. Each UDP query is sent from a fresh socket, so it
  gets a new random source port. A spoofed reply would have to guess both the
  port and the ID, and one that doesn't match is ignored while Crivo keeps
  waiting for the real reply.
- **Failures are answered, not dropped.** A malformed query gets FORMERR, an
  opcode other than QUERY gets NOTIMP, and an upstream timeout or error gets
  SERVFAIL. Bytes too short to hold a header, and messages that are
  themselves responses, get no reply at all, so Crivo can't be used to
  bounce traffic.
- **TCP connections** can carry several queries in a row and are closed after
  10 seconds of silence, so idle clients can't hold connections open.

## Blocking

Lists are loaded into a `HashSet` of lowercase domains. To check a name such as
`a.b.tracker.com`, Crivo looks up each of its suffixes in turn:
`a.b.tracker.com`, `b.tracker.com`, `tracker.com`, `com`. A hit on any of them
blocks the name. This is how one list entry covers every subdomain, and it
costs at most one lookup per label (a name has at most 127 labels), no matter
how many domains the lists hold.

The allowlist is a second set checked against the same suffixes, and it always
wins: allowing `cdn.tracker.com` while `tracker.com` is blocked lets
`cdn.tracker.com` and `img.cdn.tracker.com` through, while `ads.tracker.com`
stays blocked.

Blocked queries are answered without contacting the upstream. The default
answer is `0.0.0.0` (or `::` for AAAA) with a 60-second TTL. Apps fail fast on
an unroutable address, while some retry aggressively on NXDOMAIN, and the short
TTL means unblocking a domain takes effect within a minute.

## Caching

The cache maps (lowercase name, type, class) to the parsed upstream response.

- **Lifetime.** An entry lives for the shortest TTL among its records, capped
  at one day. Negative answers (NXDOMAIN, or NOERROR with no answer) live for
  the smaller of the SOA record's TTL and its `minimum` field, as RFC 2308
  describes. Errors, truncated answers and zero TTLs are not cached.
- **Serving a hit.** The cached response is rewritten for the new query: its
  ID, its question (keeping the client's exact capitalisation) and TTLs reduced
  by the time already spent in the cache. The EDNS OPT record is left out when
  the new query did not use EDNS, and it never counts as a TTL, because OPT
  reuses that field for flags.
- **UDP size.** A cached answer that is bigger than the client's UDP limit (its
  EDNS payload size, or 512 bytes without EDNS) is not served from the cache.
  The query goes to the upstream instead, which truncates the answer correctly
  for that client.
- **Size limit.** When the cache is full, expired entries are dropped first,
  then the entry closest to expiring. This is a linear scan, which is fine at
  home-network sizes (10,000 entries by default).
- **Concurrency.** The cache sits behind a `Mutex`. The lock is only held for a
  map lookup or insert, never while waiting on the network.

## Keeping logging off the hot path

The task answering a query never touches the database. It builds a small
`QueryLog` value and hands it to `Logger::record`, which calls `try_send` on a
bounded channel (10,000 entries). `try_send` never waits: if the channel is
full, the entry is dropped and counted, and the writer reports the count in a
warning. A DNS answer is never held up by storage.

A dedicated OS thread owns the only write connection. It blocks on the
channel, and when an entry arrives it also takes everything else already
queued (up to 1,000) and writes them all in one transaction. Under light load
that is one row per transaction; under heavy load batches grow on their own,
with no timer and no added delay.

SQLite runs in WAL mode with `synchronous = NORMAL`. Commits don't wait for
fsync, and the dashboard can read through its own connection while the
writer writes. A power cut can lose the last moments of logs but cannot
corrupt the database.

Once an hour (and at startup) the writer rolls rows older than
`retention_days` into `daily_stats` (day, client, domain, blocked, count) and
deletes them, both in one transaction. The privacy report keeps its per-device
totals without keeping a full history of every lookup.

`rusqlite` with its `bundled` feature was chosen over `sqlx`: the writer is a
single blocking thread anyway, so an async driver adds nothing, and the
bundled SQLite keeps Crivo a single binary that cross-compiles to the
Raspberry Pi without depending on the system's SQLite.

## Dashboard

The dashboard is an `axum` server inside the same process, on its own port.
The Svelte frontend is compiled by Vite and embedded in the binary with
`rust-embed`, so the Pi runs a single file and never needs Node.js. The UI is
a small single-page app with hash routes (`#/devices/192.168.1.23`), so
every view can be bookmarked and there's no server-side routing to keep in
sync.

**Authentication.** There is one admin password, and only its Argon2id hash
(with a random salt) is stored, in the config file. `crivo hash-password`
produces it without echoing the password. A successful login creates a random
256-bit token, held in memory and sent as a cookie:

- `HttpOnly`: page scripts can't read it, so an XSS bug couldn't steal it.
- `SameSite=Strict`: the browser never sends it with requests started by
  other sites. Together with the API only accepting JSON bodies, that blocks
  cross-site request forgery.

Failed logins are counted per client address. After five, that address is
locked out for 15 minutes, which makes guessing impractical on top of
Argon2's deliberate slowness. Password checks run on a blocking thread, so a
login never stalls the server. Pages also send a strict Content Security
Policy (`default-src 'self'`), so the browser only runs scripts served by
Crivo itself.

**Live list changes.** The server reads the blocklist through a
`LiveBlocklist`: an `Arc<Blocklist>` behind a lock that is held only long
enough to clone the `Arc`. When anything changes (a list is added, toggled or
refreshed, or the allowlist is edited), Crivo builds a complete new
`Blocklist` on a blocking thread and swaps it in. Queries in flight keep the
snapshot they started with, and no query ever waits for a list to be parsed.

**Lists by URL.** Downloads are capped at 64 MB and must contain at least one
domain. The file is written to a temporary name and renamed into place, so a
failed download never leaves a half-written list. A list whose download fails
is kept, with the error shown, so it can be retried. Domains in lists must
use hostname characters and have at least two labels: a stray word like
`com` would otherwise block a whole top-level domain. That rule was added
after a test caught an HTML page being parsed as a list.

**Statistics** are plain SQL over the `queries` table, in `stats.rs`, tested
against a seeded database. Hourly (or six-hourly) buckets are filled in with
zeros on the Rust side, so charts never skip empty hours.

## Live feed

The Live page is fed by `GET /api/feed`, a Server-Sent Events stream: one
`query` event per answered query, as JSON. SSE fits a one-way feed. It is
plain HTTP, the browser's `EventSource` reconnects by itself, and axum
supports it with no extra crates.

The feed hangs off the same `Logger` that writes to SQLite. `Logger::record`
also sends each entry to a `tokio::sync::broadcast` channel holding the last
1,024 entries:

- **Nobody watching costs nothing.** The entry is only cloned and sent when
  at least one viewer is subscribed.
- **A slow viewer can't slow DNS down.** `broadcast::send` never waits. A
  viewer that falls more than 1,024 entries behind skips ahead and receives a
  `missed` event with the count. The load test runs with a viewer that never
  reads at all, and latency stays the same.
- **The stream follows the login.** It is behind the session check like
  every other API route, and it ends at the next event after the session
  ends, so logging out stops the feed.

## Tracker companies and weekly reports

**Which company is behind a domain.** `companies.rs` builds a domain ->
company map from three sources:

- DuckDuckGo's web tracker list and its app tracker list. They are
  downloaded at runtime, saved next to the database, and refreshed weekly.
  They are CC BY-NC-SA 4.0, so they are never stored in this repository, and
  the dashboard credits them.
- A short list of our own for app and smart-TV trackers those lists miss
  (AppsFlyer, Adjust, Branch, Samsung ACR, LG).

Lookup walks parent domains, like the blocklist, so `googleads.g.doubleclick.net`
finds `doubleclick.net`. DuckDuckGo names products like "Google Ads
(Google)"; the company is the part in parentheses, so all of a company's
products group together. The app list also records what each company's
trackers collect, such as device model or location, and the dashboard shows
that next to the company.

Only trackers that DuckDuckGo blocks by default count. Its lists also
describe domains it deliberately lets through, such as `youtube.com`,
`gstatic.com` or CDNs (`"default": "ignore"`). An early version counted
those, and reported that a TV "contacted 10 tracking companies" when most
of them were just video and app traffic. Counting only blocked trackers
brought it to the honest 4.

**Reports across retention.** Individual queries are kept for
`retention_days` (7 by default) and then rolled up into per-day totals. A
weekly report that compares with the week before therefore needs both. The
statistics read per-device, per-domain counts from a `UNION ALL` of the
detailed log and the per-day totals. Each query is in exactly one of the two,
so nothing is counted twice; the only cost is that rolled-up days count by
whole UTC days.

## DNS-over-TLS

With a `tls://` upstream, every forwarded query (from UDP and TCP clients
alike) goes to the upstream over TLS on port 853, using the same 2-byte
length framing as DNS over TCP (RFC 7858). Certificates are checked against
the system's trusted roots via `rustls-platform-verifier`, and the server
must present a certificate for the configured name. TLS uses rustls with the
`ring` backend, the same one as blocklist downloads, so cross-compiling to
the Raspberry Pi only needs a C compiler.

**Connection reuse.** A TLS handshake costs far more than a query, so open
connections are kept in a small pool and reused. Each connection carries one
query at a time, so an answer always belongs to the query just sent; no
query-ID matching across connections is needed. If the server has closed an
idle connection in the meantime, the query is retried once on a new one.

The pool size was measured, not guessed. With 64 load-test clients, keeping
8 idle connections left p99 near 5 ms, because most forwards paid a fresh
handshake; 32 brings it to about 1.4 ms. Connections are only opened when a
burst needs them, and servers close idle ones, so a bigger pool costs nothing
when the network is quiet.

**Big answers.** A plain UDP upstream truncates answers that don't fit the
client's UDP limit itself. Over TLS the full answer always arrives, so Crivo
does the truncation: it sends the UDP client an empty answer with the TC bit,
and the client retries over TCP, where it gets the whole answer.

## Deployment

**A static binary.** The Raspberry Pi build targets `aarch64-unknown-linux-musl`, so the
binary is statically linked and runs on any 64-bit Pi OS regardless of its C library. The
first build used the glibc target, and the build image linked against glibc 2.39, newer than
the 2.36 in Raspberry Pi OS Bookworm: the binary would not have started on the Pi. A static
musl binary removes that whole class of problem. SQLite, `ring` and the embedded dashboard are
all compiled in.

**systemd, never root.** `deploy/crivo.service` runs Crivo as a `DynamicUser`, a throwaway
account systemd creates for the service. Its only privilege is `CAP_NET_BIND_SERVICE`, to bind
port 53. The config holds the dashboard's password hash, so `/etc/crivo/crivo.toml` is
root-only (0600) and systemd passes the service a private copy with `LoadCredential=`. The
database and downloaded lists live in
`/var/lib/crivo`, systemd's `StateDirectory`. The rest of the file system is read-only, and a
system-call filter (`@system-service`, minus `@privileged`) plus `MemoryDenyWriteExecute`
limit what a compromised process could do.

Those last two can kill a program outright if they forbid a call it needs, so they were
tested before the first deployment: the release binary ran as a user-level systemd service
under the same filter, answered DNS over DNS-over-TLS, served the dashboard and downloaded the
tracker data without being stopped.

**File descriptors.** Crivo's own limits bound its worst case to about 610 open descriptors:
512 forwards, 64 client TCP connections and 32 pooled TLS connections, plus a few fixed ones.
That fits the usual default limit of 1,024, and the unit raises the limit to 4,096 for headroom.
