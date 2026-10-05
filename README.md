# Crivo

**A home network DNS filter, written in Rust, that tells you who is tracking each of your devices.**

Crivo answers DNS for your whole network. It blocks ads and trackers, then shows per device
which tracking companies it talks to, what those companies collect, and how much Crivo blocked.
*Crivo* is Portuguese for "sieve".

![Crivo dashboard overview](docs/screenshots/overview-light.png)

- **Blocks ads and trackers** for every device on the network, phones and smart TVs included,
  using standard hosts-format blocklists with an allowlist.
- **A privacy report per device**: which companies track it, what they collect (location,
  device model, identifiers…), and a weekly report you can print.
- **Live feed** of every lookup as it happens.
- **Encrypted upstream** with DNS-over-TLS, so your ISP can't read or alter your lookups.
- **One static binary** with the dashboard built in. It runs on a Raspberry Pi under systemd,
  never as root.

## How it differs from Pi-hole and AdGuard Home

- **The DNS protocol is implemented from scratch** following RFC 1035, with no DNS library in
  production code. It is tested against [hickory-proto](https://crates.io/crates/hickory-proto)
  and fuzzed.
- **The focus is the per-device privacy report**: who tracks each device, not just a block counter.

## Contents

- [Architecture](#architecture)
- [Install on a Raspberry Pi](#install-on-a-raspberry-pi)
- [Configuration](#configuration)
- [Dashboard](#dashboard)
- [Benchmarks](#benchmarks)
- [Security and privacy](#security-and-privacy)
- [Development](#development)
- [Project status](#project-status)

## Architecture

```mermaid
flowchart LR
    devices["Devices on the LAN"] -->|"DNS, UDP/TCP :53"| server

    subgraph crivo["crivo: one process"]
        server["server<br/>UDP + TCP listeners,<br/>per-client limits"] --> proto["crivo-proto<br/>parse / serialize"]
        server --> blocked{"blocklist"}
        blocked -->|"listed"| answer["0.0.0.0 or NXDOMAIN"]
        blocked -->|"not listed"| cache{"cache"}
        cache -->|"miss"| upstream["upstream<br/>plain or DNS-over-TLS pool"]
        server -. "try_send, never waits" .-> writer["storage thread<br/>batched SQLite writes"]
        writer --> db[("SQLite<br/>query log, daily totals,<br/>devices, lists")]
        dashboard["dashboard<br/>axum API + embedded Svelte UI"] --> db
        dashboard -->|"swap in a new list"| blocked
        server -. "broadcast" .-> dashboard
    end

    upstream -->|"TLS :853"| resolver["Upstream resolver<br/>(e.g. Cloudflare)"]
    browser["Browser"] -->|"HTTP :8080, login"| dashboard
    internet["DuckDuckGo tracker data,<br/>blocklist URLs"] -->|"HTTPS"| dashboard
```

- **`crates/crivo-proto`**: the DNS message parser and serializer. It is pure (no I/O), never
  panics on any input, and is fuzzed.
- **`crates/crivo`**: the server, which is everything else in one binary. A DNS answer never
  waits for the database: query logs go through a bounded channel to a writer thread.
- **`web/`**: the dashboard, written in Svelte and TypeScript. It's compiled at build time and
  embedded in the binary, so the Pi never needs Node.js.

The main decisions are explained in [docs/design.md](docs/design.md): why the protocol is
hand-written, how matching and caching work, how logging stays off the hot path, the security
model, and DNS-over-TLS.

## Install on a Raspberry Pi

Any 64-bit Raspberry Pi OS works. Crivo is built on your computer as a static binary, so
nothing else needs installing on the Pi.

**1. Build** (on your computer, with [cross](https://github.com/cross-rs/cross) and Docker or Podman):

```sh
cd web && npm ci && npm run build && cd ..
CROSS_CONTAINER_ENGINE=podman cross build --release --target aarch64-unknown-linux-musl -p crivo
scp target/aarch64-unknown-linux-musl/release/crivo deploy/crivo.service deploy/crivo.toml \
    lists/starter.txt <user>@<pi-hostname>.local:    # the user and hostname you set in Imager
```

**2. Install** (on the Pi):

```sh
sudo ss -lunp 'sport = :53'          # nothing else may use port 53
sudo install -m 755 crivo /usr/local/bin/crivo
sudo install -d /etc/crivo/lists
sudo install -m 600 crivo.toml /etc/crivo/crivo.toml   # root only: holds the password hash
sudo install -m 644 starter.txt /etc/crivo/lists/starter.txt
sudo install -m 644 crivo.service /etc/systemd/system/crivo.service
```

**3. Configure.** Find the Pi's address with `hostname -I`, then `sudo nano /etc/crivo/crivo.toml`:
put that address in both `listen` lines, and paste the output of `crivo hash-password` as
`password_hash` under `[dashboard]`.

**4. Start:**

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now crivo
journalctl -u crivo -f               # "crivo is running" and "dashboard on http://…"
```

**5. Check** from another computer (with your Pi's address):

```sh
dig @192.168.1.2 example.com          # an address
dig @192.168.1.2 www.doubleclick.net  # 0.0.0.0, blocked
```

Then open `http://192.168.1.2:8080`.

**6. Use it for the whole network.** Give the Pi a fixed address (a DHCP reservation on your
router), then set the router's DHCP **DNS server** to the Pi's address, with no second DNS
server; otherwise devices quietly bypass Crivo. Devices pick it up as they renew their lease,
or straight away after reconnecting to the Wi-Fi. To undo it, set the router's DNS back.

**Updating:** rebuild, copy the binary over, then `sudo install -m 755 crivo /usr/local/bin/crivo
&& sudo systemctl restart crivo`. The database and downloaded lists live in `/var/lib/crivo` and
are kept.

## Configuration

Every field is optional. The values shown are the defaults, except `blocklists`, `database` and
the dashboard password. [`crivo.toml`](crivo.toml) is the development config and
[`deploy/crivo.toml`](deploy/crivo.toml) the production one.

```toml
listen = "127.0.0.1:5300"           # UDP and TCP; loopback or private LAN addresses only
upstream = "1.1.1.1:53"             # or "tls://1.1.1.1:853#cloudflare-dns.com"
upstream_timeout_ms = 2000
blocklists = ["lists/starter.txt"]  # hosts-format files, relative to the config file
allowlist = []                      # e.g. ["cdn.tracker.com"]
block_response = "null_ip"          # or "nxdomain"
cache_size = 10000                  # answers; 0 disables the cache
database = "crivo.db"               # query log; omit to turn logging (and the dashboard) off
retention_days = 7                  # then rolled up into daily totals
tracker_companies = true            # download DuckDuckGo's tracker data

[dashboard]
listen = "127.0.0.1:8080"
password_hash = "$argon2id$…"       # from `crivo hash-password`; the dashboard is off without it
```

- **Blocking.**
  - Blocklists are hosts-format (`0.0.0.0 ads.example.com`) or one domain per line, so most
    public lists work as they are.
  - Blocking a domain also blocks all its subdomains.
  - The allowlist always wins, for the allowed domain and its subdomains.
  - Blocked `A`/`AAAA` queries get `0.0.0.0`/`::` (`null_ip`), which apps give up on
    immediately, or `NXDOMAIN` if you prefer.
- **Encrypted upstream.** With a `tls://` upstream, every forwarded query goes over
  DNS-over-TLS (RFC 7858).
  - The part after `#` is the name the server's certificate must match, checked against the
    system's trusted certificates.
  - Connections are kept open and reused, so after the first handshake an encrypted lookup
    costs about the same as a plain one.
- **Cache.**
  - Answers are cached for their shortest TTL, at most a day, and the TTLs a client sees count
    down while an answer is cached.
  - "No such domain" answers are cached for as long as the zone's SOA record allows.
  - Errors, truncated answers and answers to DNSSEC "checking disabled" queries are never cached.
- **Query log.**
  - Every answered query is stored in SQLite: time, device, domain, record type, outcome and
    latency.
  - After `retention_days`, individual rows are rolled up into per-day totals and deleted, so
    detailed browsing history doesn't pile up.

## Dashboard

The dashboard shows what each device looks up and what was blocked. It also manages
blocklists, the allowlist and device names; list changes apply immediately, without a restart.

**Live feed.** Every query appears the moment it is answered: which device asked, for what,
whether it was blocked, and how long it took. You can pause the feed, or filter it by device
or to blocked queries only.

![Live query feed](docs/screenshots/live-light.png)

**Who tracks you.** Crivo knows which company is behind each tracker domain. The Trackers page
shows which companies your devices talk to, how much of it was blocked, and what each
company's trackers collect. Every device also has a weekly privacy report comparing with the
week before, ready to print or save as a PDF.

| | |
|---|---|
| ![Trackers by company](docs/screenshots/trackers-light.png) | ![Weekly privacy report](docs/screenshots/report-light.png) |
| ![Device detail](docs/screenshots/device-light.png) | ![Blocklists and allowlist](docs/screenshots/lists-light.png) |
| ![Overview in dark mode](docs/screenshots/overview-dark.png) | ![Phone layout](docs/screenshots/phone-dark.png) |

*Screenshots show generated demo data.*

- **Login.** There is one admin password, stored only as an Argon2id hash. Sessions use a
  random 256-bit token in an `HttpOnly`, `SameSite=Strict` cookie and last 7 days. Each address
  gets 5 login attempts per 15 minutes.
- **Lists by URL.** Paste the URL of any hosts-format list, for example
  [StevenBlack's](https://github.com/StevenBlack/hosts). Crivo downloads it and refreshes it
  daily.
- **Tracker company data** comes from DuckDuckGo's
  [Tracker Blocklists](https://github.com/duckduckgo/tracker-blocklists) (CC BY-NC-SA 4.0).
  - It is downloaded at runtime, refreshed weekly, and credited in the dashboard.
  - Crivo adds a short list of its own for app and smart-TV trackers those lists miss.

## Benchmarks

`cargo run --release -p crivo --example loadtest` starts Crivo and a fake upstream in one process
and sends 51,200 UDP queries from 64 concurrent clients. The upstream is plain UDP, or
DNS-over-TLS with a self-signed certificate. Nothing leaves the machine. On a Ryzen 7 5800X:

| Mode | Queries/s | p50 | p99 | Cache hit rate |
|---|---:|---:|---:|---:|
| Plain upstream, cache off, logging off | 112,829 | 551 µs | 1,081 µs | 0% |
| Plain upstream, cache off, logging on | 108,159 | 565 µs | 1,128 µs | 0% |
| Plain upstream, cache on, logging off | 316,683 | 138 µs | 889 µs | 87.5% |
| Plain upstream, cache on, logging on | 282,842 | 157 µs | 836 µs | 87.6% |
| DNS-over-TLS, cache off | 157,056 | 335 µs | 1,407 µs | 0% |
| DNS-over-TLS, cache on | 369,863 | 137 µs | 700 µs | 91.1% |

- **Logging** every query to SQLite costs about 14 µs at the median and loses nothing. All
  51,200 queries are in the database. The load test fails if logging pushes p50 or p99 past a
  set tolerance, or if any query goes missing.
- **The cache** roughly triples throughput.
- **Uncached DNS-over-TLS beats plain UDP** here, because it reuses open connections instead of
  opening a new socket per query.
- **Against Cloudflare over DNS-over-TLS**, through a release build, the first query took 53 ms
  (including the TLS handshake) and later ones 2–3 ms.

## Security and privacy

- **Never an open resolver.** Crivo refuses public and wildcard (`0.0.0.0`) listen addresses,
  for DNS and the dashboard alike.
- **Never root.**
  - The binary refuses to run as root.
  - The systemd unit uses a throwaway `DynamicUser` that is only allowed to bind port 53
    (`CAP_NET_BIND_SERVICE`).
  - The unit is sandboxed with a system-call filter, a read-only system and no device access.
- **Untrusted input.**
  - The DNS parser never panics: Clippy forbids `unwrap`, `expect` and indexing in it, and it
    is fuzzed.
  - Forward and connection limits, per device and in total, keep one device from exhausting
    the server.
- **Dashboard.**
  - Passwords are hashed with Argon2id, and login attempts are rate-limited.
  - Session cookies are `HttpOnly` and `SameSite=Strict`, and pages send a strict Content
    Security Policy.
  - No secrets are committed: the password hash lives only in your local config, which on
    the Pi is root-only and reaches the service as a systemd credential.
  - The dashboard speaks plain HTTP. On a home network you trust, that's fine. If you don't
    trust every device on it, set the dashboard's `listen` to `127.0.0.1:8080` and reach it
    through an SSH tunnel: `ssh -L 8080:127.0.0.1:8080 <user>@<pi-hostname>.local`, then
    open `http://localhost:8080`.
- **Privacy.**
  - Detailed query logs are kept for `retention_days`, then rolled up into daily totals.
  - With DNS-over-TLS, your ISP sees none of your lookups.

## Development

Requires Rust stable and Node.js (for the dashboard frontend).

```sh
cargo run -p crivo -- crivo.toml               # DNS on 127.0.0.1:5300
dig -p 5300 @127.0.0.1 example.com
RUST_LOG=crivo=debug cargo run -p crivo -- crivo.toml   # log every query
```

Development uses port 5300 because `systemd-resolved` already owns port 53. To try the
dashboard, copy `crivo.toml` to `crivo.local.toml` (git-ignored) and set a `password_hash` there.
For frontend work, run `npm run dev` in `web/` alongside Crivo: Vite serves the UI with hot
reload and forwards `/api` to port 8080.

Every commit passes these checks, which also run in CI:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
(cd web && npm run check && npm run build)
```

Fuzzing the parser needs a nightly toolchain, `cargo-fuzz` and a C++ compiler:

```sh
cargo +nightly fuzz run parse fuzz/corpus/parse fuzz/seeds -- -max_total_time=60
```

### Repository layout

```
crates/crivo-proto/   DNS parser and serializer: pure, no I/O, fuzzed
crates/crivo/         the server, storage, dashboard API, upstreams
web/                  dashboard frontend (Svelte 5 + TypeScript)
deploy/               systemd unit and production config
lists/                starter blocklist
fuzz/                 cargo-fuzz target and seeds
docs/                 design notes and screenshots
```

### crivo-proto

`crivo-proto` turns bytes into a `Message` and back:

```rust
use crivo_proto::Message;

let query = Message::parse(&bytes)?;          // never panics, on any input
for q in &query.questions {
    println!("{} type {}", q.name, q.qtype);
}
let wire: Vec<u8> = query.to_bytes()?;        // names are compressed
```

It covers the header, questions, resource records and name compression. A, AAAA, CNAME, NS,
PTR, MX, TXT and SOA records are decoded; every other type, including the EDNS OPT record,
passes through untouched. How it is tested:

- **Unit tests** for every public function, including malformed input: truncation at every
  byte, pointer loops, forward pointers, oversized labels and names, and counts that claim
  more records than the message holds.
- **Round-trip tests:** 20,000 generated messages survive serialize → parse unchanged, and
  mutated or random bytes never cause a panic.
- **Differential tests:** crivo-proto and hickory-proto must agree on the same bytes, and
  hickory must read Crivo's output back as the same message.
- **Fuzzing** with cargo-fuzz, checking the round trip whenever parsing succeeds.

## Project status

| # | Milestone | State |
|---|---|---|
| 1 | Protocol (`crivo-proto`) | Done |
| 2 | Forwarding server | Done |
| 3 | Blocking and cache | Done |
| 4 | Storage | Done |
| 5 | Dashboard (core complete) | Done |
| 6 | Extras: live feed, company reports, DNS-over-TLS | Done |
| 7 | Deploy and polish | Static Pi build, systemd unit and install guide ready; first install on the Pi next |
