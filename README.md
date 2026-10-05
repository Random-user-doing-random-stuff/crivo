# Crivo

Crivo is a home network DNS filter written in Rust. It blocks trackers and ads
and shows, per device, which trackers each device talks to and which
companies are behind them.

![Crivo dashboard overview](docs/screenshots/overview-light.png)

*Crivo* is Portuguese for "sieve".

## How it differs from Pi-hole and AdGuard Home

- **The DNS protocol is implemented from scratch** following RFC 1035, with no
  DNS library in production code. It is tested against
  [hickory-proto](https://crates.io/crates/hickory-proto) and fuzzed.
- **The focus is a per-device privacy report**, not just a block counter.

## Status

| # | Milestone | State |
|---|---|---|
| 1 | Protocol (`crivo-proto`) | Done |
| 2 | Forwarding server | Done |
| 3 | Blocking and cache | Done |
| 4 | Storage | Done |
| 5 | Dashboard (core complete) | Done |
| 6 | Extras: live feed, company reports, DNS-over-TLS | Done |
| 7 | Deploy on a Raspberry Pi | |

## Layout

```
crates/
  crivo-proto/   DNS message parser and serializer. Pure: no I/O.
  crivo/         The server: DNS over UDP/TCP, blocking, cache, query log,
                 and the dashboard's JSON API.
web/             Dashboard frontend (Svelte + TypeScript), embedded in the binary.
crivo.toml       Working config for development.
lists/           Starter blocklist.
fuzz/            cargo-fuzz target for crivo-proto.
docs/design.md   Design notes.
```

## Quick start

```sh
cargo run --release -p crivo -- crivo.toml
```

In another terminal:

```sh
dig -p 5300 @127.0.0.1 example.com          # over UDP
dig -p 5300 @127.0.0.1 example.com +tcp     # over TCP
dig -p 5300 @127.0.0.1 www.doubleclick.net  # blocked: 0.0.0.0
```

Development uses port 5300 because `systemd-resolved` already owns port 53.
Set `RUST_LOG=crivo=debug` to log every query with its latency.

### Configuration

`crivo.toml` (every field is optional; apart from `blocklists`, these are
the defaults):

```toml
listen = "127.0.0.1:5300"           # UDP and TCP
upstream = "1.1.1.1:53"             # or "tls://1.1.1.1:853#cloudflare-dns.com"
upstream_timeout_ms = 2000
blocklists = ["lists/starter.txt"]  # hosts-format files, relative to crivo.toml
allowlist = []                      # e.g. ["cdn.tracker.com"]
block_response = "null_ip"          # or "nxdomain"
cache_size = 10000                  # answers; 0 disables the cache
database = "crivo.db"               # query log, relative to crivo.toml; omit to disable
retention_days = 7                  # then rolled up into daily counts
```

**Encrypted upstream.** With `upstream = "tls://1.1.1.1:853#cloudflare-dns.com"`,
every forwarded query goes to the upstream over DNS-over-TLS (RFC 7858), so
your ISP can't read or tamper with your lookups. The part after `#` is the
name the server's certificate must match, checked against the system's
trusted certificates. Connections are kept open and reused, so after the
first handshake an encrypted lookup costs about as much as a plain one.

**Blocking.** Blocklists use the hosts format (`0.0.0.0 ads.example.com`) or
one domain per line, so most public lists work as they are. Blocking a domain
blocks all its subdomains. The allowlist wins over every blocklist, for the
allowed domain and its subdomains. Blocked `A`/`AAAA` queries get `0.0.0.0`/`::`
(`null_ip`), which apps give up on immediately, or `NXDOMAIN` if you prefer.

**Cache.** Answers are cached for their shortest TTL (at most a day), and the
TTLs a client sees count down while an answer sits in the cache. "No such
domain" answers are cached for as long as the zone's SOA record allows.
Errors and truncated answers are never cached.

**Query log.** Every answered query is stored in SQLite (`queries` table):
time, client IP, domain, record type, outcome (forwarded, cached, blocked or
failed) and latency. After `retention_days`, individual rows are rolled up
into per-day counts per device and domain (`daily_stats`) and deleted, so
detailed browsing history does not pile up. Writing never delays a DNS
answer; see the load test below.

## Load test

`cargo run --release -p crivo --example loadtest` starts a fake upstream
(plain UDP, or DNS-over-TLS with a self-signed certificate) and Crivo in one
process, and sends 51,200 UDP queries from 64 concurrent clients.
Nothing leaves localhost. On a Ryzen 7 5800X:

| Mode | Queries/s | p50 | p99 | Cache hit rate | Logged |
|---|---:|---:|---:|---:|---:|
| cache off, logging off | 112,829 | 551 µs | 1,081 µs | 0% | - |
| cache off, logging on | 108,159 | 565 µs | 1,128 µs | 0% | 51,200 |
| cache on, logging off | 316,683 | 138 µs | 889 µs | 87.5% | - |
| cache on, logging on | 282,842 | 157 µs | 836 µs | 87.6% | 51,200 |
| DNS-over-TLS, cache off | 157,056 | 335 µs | 1,407 µs | 0% | - |
| DNS-over-TLS, cache on | 369,863 | 137 µs | 700 µs | 91.1% | - |

Logging every query to SQLite costs about 14 µs at the median and loses
nothing. Uncached DNS-over-TLS is even faster than plain UDP here, because it
reuses open connections instead of opening a new socket for each query. The load test fails if logging pushes p50 or p99 past a set
tolerance, or if any answered query is missing from the database.

Crivo refuses to listen on a public address or on `0.0.0.0`, so it can never
become an open resolver. On the LAN, use the machine's private address, such
as `192.168.1.10:53`. It also refuses to run as root: port 53 is meant to be
bound with `CAP_NET_BIND_SERVICE`.

## Dashboard

The dashboard shows what each device on the network looks up, what was
blocked, and lets you manage blocklists, the allowlist and device names.
Changes to lists apply immediately, without restarting.

**Live feed.** The Live page shows every query the moment it is answered:
which device asked, for what, whether it was blocked, and how long it took.
Pause it, or filter by device or to blocked queries only.

![Live query feed](docs/screenshots/live-light.png)

**Who tracks you.** Crivo knows which company is behind each tracker
domain, so the Trackers page shows which companies your devices talk to, how
much of it was blocked, and what each company's trackers collect (device
model, location, identifiers and so on). Every device has a weekly privacy
report that compares with the week before, ready to print or save as a PDF.

| | |
|---|---|
| ![Trackers by company](docs/screenshots/trackers-light.png) | ![Weekly privacy report](docs/screenshots/report-light.png) |

Company data comes from DuckDuckGo's
[Tracker Blocklists](https://github.com/duckduckgo/tracker-blocklists)
(CC BY-NC-SA 4.0), downloaded at runtime and refreshed weekly, plus Crivo's
own short list of app and smart-TV trackers those lists miss. Set
`tracker_companies = false` to use only the built-in list.

| | |
|---|---|
| ![Device detail](docs/screenshots/device-light.png) | ![Blocklists and allowlist](docs/screenshots/lists-light.png) |
| ![Overview in dark mode](docs/screenshots/overview-dark.png) | ![Phone layout](docs/screenshots/phone-dark.png) |

*Screenshots show generated demo data.*

**Turn it on:**

```sh
cp crivo.toml crivo.local.toml          # crivo.local.toml is git-ignored
cargo run --release -p crivo -- hash-password
# paste the printed [dashboard] password_hash into crivo.local.toml
cargo run --release -p crivo -- crivo.local.toml
```

Then open <http://127.0.0.1:8080>. The dashboard needs `database` to be set.

- **Login:** one admin password, stored only as an Argon2id hash. Sessions use
  a random 256-bit token in an `HttpOnly`, `SameSite=Strict` cookie and last 7
  days. After 5 wrong passwords, an address has to wait 15 minutes.
- **Lists by URL:** paste the URL of any hosts-format or one-domain-per-line
  list (for example [StevenBlack's](https://github.com/StevenBlack/hosts)).
  Crivo downloads it, stores it next to the database and refreshes it daily.
  Lists from `crivo.toml` are shown too, read-only.
- Like DNS, the dashboard refuses to listen on public addresses.

**Building the frontend.** The release binary embeds `web/dist`, so build the
frontend first (Node.js is only needed at build time, never on the Pi):

```sh
cd web && npm ci && npm run build && cd ..
cargo build --release -p crivo
```

For frontend development, run `npm run dev` in `web/` with Crivo running: Vite
serves the UI with hot reload and forwards `/api` to the dashboard on port
8080.

## crivo-proto

`crivo-proto` turns bytes into a `Message` and back:

```rust
use crivo_proto::Message;

let query = Message::parse(&bytes)?;          // never panics, on any input
for q in &query.questions {
    println!("{} type {}", q.name, q.qtype);
}
let wire: Vec<u8> = query.to_bytes()?;        // names are compressed
```

It covers the header, questions, resource records and name compression.
A, AAAA, CNAME, NS, PTR, MX, TXT and SOA records are decoded. Every other type
(including the EDNS OPT record) passes through untouched as raw bytes.

How it is tested:

- **Unit tests** for every public function, including malformed input:
  truncation at every byte, pointer loops, forward pointers, oversized labels
  and names, and counts that claim more records than the message holds.
- **Round-trip tests**: 20,000 generated messages survive
  serialize → parse unchanged. Mutated and random bytes never panic.
- **Differential tests**: the same bytes go to both crivo-proto and
  hickory-proto, and the results must agree. hickory must also read our
  serialized output as the same message.
- **Fuzzing** with cargo-fuzz: arbitrary bytes, with the round trip checked
  whenever parsing succeeds.
- **Lints**: `unwrap`, `expect`, `panic!` and slice indexing are denied in the
  library code by Clippy.

## Development

Requires Rust stable, and Node.js for the dashboard frontend.

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
(cd web && npm run check && npm run build)
```

Fuzzing needs a nightly toolchain, `cargo-fuzz` and a C++ compiler (on
Fedora, `gcc-c++`):

```sh
rustup toolchain install nightly
cargo install cargo-fuzz
cargo +nightly fuzz run parse fuzz/corpus/parse fuzz/seeds -- -max_total_time=60
```
