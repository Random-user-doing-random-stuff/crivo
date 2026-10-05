# Crivo

Crivo is a home network DNS filter written in Rust. It blocks trackers and ads
and shows, per device, which trackers each device talks to and which
companies are behind them.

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
| 5 | Dashboard | |
| 6 | Extras: live feed, company reports, DNS-over-TLS | |
| 7 | Deploy on a Raspberry Pi | |

## Layout

```
crates/
  crivo-proto/   DNS message parser and serializer. Pure: no I/O.
  crivo/         The server: UDP and TCP listeners, forwarding.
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
upstream = "1.1.1.1:53"
upstream_timeout_ms = 2000
blocklists = ["lists/starter.txt"]  # hosts-format files, relative to crivo.toml
allowlist = []                      # e.g. ["cdn.tracker.com"]
block_response = "null_ip"          # or "nxdomain"
cache_size = 10000                  # answers; 0 disables the cache
database = "crivo.db"               # query log, relative to crivo.toml; omit to disable
retention_days = 7                  # then rolled up into daily counts
```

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

`cargo run --release -p crivo --example loadtest` starts a fake upstream and
Crivo in one process and sends 51,200 UDP queries from 64 concurrent clients.
Nothing leaves localhost. On a Ryzen 7 5800X:

| Mode | Queries/s | p50 | p99 | Cache hit rate | Logged |
|---|---:|---:|---:|---:|---:|
| cache off, logging off | 114,570 | 548 µs | 1,003 µs | 0% | - |
| cache off, logging on | 111,311 | 556 µs | 1,101 µs | 0% | 51,200 |
| cache on, logging off | 338,865 | 133 µs | 682 µs | 87.4% | - |
| cache on, logging on | 303,235 | 147 µs | 836 µs | 87.5% | 51,200 |

Logging every query to SQLite costs about 8 µs at the median and loses
nothing. The load test fails if logging pushes p50 or p99 past a set
tolerance, or if any answered query is missing from the database.

Crivo refuses to listen on a public address or on `0.0.0.0`, so it can never
become an open resolver. On the LAN, use the machine's private address, such
as `192.168.1.10:53`. It also refuses to run as root: port 53 is meant to be
bound with `CAP_NET_BIND_SERVICE`.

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

Requires Rust stable.

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Fuzzing needs a nightly toolchain, `cargo-fuzz` and a C++ compiler (on
Fedora, `gcc-c++`):

```sh
rustup toolchain install nightly
cargo install cargo-fuzz
cargo +nightly fuzz run parse fuzz/corpus/parse fuzz/seeds -- -max_total_time=60
```
