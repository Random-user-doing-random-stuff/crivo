//! Helpers shared by the integration tests: a tiny deterministic RNG and a
//! generator of random but valid messages.

// Each test binary uses a different subset of these helpers.
#![allow(dead_code)]

use std::net::{Ipv4Addr, Ipv6Addr};

use crivo_proto::{Header, Message, Name, Question, RData, Record, class, rtype};

/// xorshift64*: deterministic, so failures are reproducible from the seed.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform-ish value in `0..n`.
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    pub fn u16(&mut self) -> u16 {
        self.next() as u16
    }

    pub fn u32(&mut self) -> u32 {
        self.next() as u32
    }

    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

/// A name built from a small vocabulary, so suffixes repeat and compression
/// gets exercised.
pub fn name(rng: &mut Rng) -> Name {
    const LABELS: [&str; 8] = ["www", "example", "com", "net", "Tracker", "ads", "cdn", "a"];
    let n = rng.below(5);
    let text: Vec<&str> = (0..n).map(|_| LABELS[rng.below(LABELS.len())]).collect();
    Name::from_ascii(&text.join(".")).unwrap()
}

/// Record data of every variant this crate models, plus raw unknown types.
pub fn rdata(rng: &mut Rng) -> RData {
    match rng.below(9) {
        0 => RData::A(Ipv4Addr::from(rng.u32())),
        1 => RData::Aaaa(Ipv6Addr::from(
            u128::from(rng.next()) << 64 | u128::from(rng.next()),
        )),
        2 => RData::Cname(name(rng)),
        3 => RData::Ns(name(rng)),
        4 => RData::Ptr(name(rng)),
        5 => RData::Mx {
            preference: rng.u16(),
            exchange: name(rng),
        },
        6 => {
            let n = 1 + rng.below(3);
            RData::Txt(
                (0..n)
                    .map(|_| {
                        let len = rng.below(40);
                        rng.bytes(len)
                    })
                    .collect(),
            )
        }
        7 => RData::Soa {
            mname: name(rng),
            rname: name(rng),
            serial: rng.u32(),
            refresh: rng.u32(),
            retry: rng.u32(),
            expire: rng.u32(),
            minimum: rng.u32(),
        },
        _ => {
            // SRV (33) and CAA (257) carry no compressible names.
            let rtype = [33, 257, 99][rng.below(3)];
            let len = rng.below(20);
            RData::Unknown {
                rtype,
                data: rng.bytes(len),
            }
        }
    }
}

pub fn record(rng: &mut Rng) -> Record {
    Record {
        name: name(rng),
        class: class::IN,
        ttl: rng.u32(),
        data: rdata(rng),
    }
}

pub fn message(rng: &mut Rng) -> Message {
    let flags = rng.u16();
    let bit = |n: u16| flags & (1 << n) != 0;
    let records = |rng: &mut Rng| (0..rng.below(4)).map(|_| record(rng)).collect();
    Message {
        header: Header {
            id: rng.u16(),
            qr: bit(0),
            opcode: 0,
            aa: bit(1),
            tc: bit(2),
            rd: bit(3),
            ra: bit(4),
            z: 0,
            rcode: (flags >> 8) as u8 & 0xF,
        },
        questions: (0..rng.below(3))
            .map(|_| Question {
                name: name(rng),
                qtype: [rtype::A, rtype::AAAA, rtype::MX, rtype::TXT][rng.below(4)],
                qclass: class::IN,
            })
            .collect(),
        answers: records(rng),
        authorities: records(rng),
        additionals: records(rng),
    }
}

/// Mutates `bytes` in place: flips, overwrites, truncates or duplicates.
pub fn mutate(rng: &mut Rng, bytes: &mut Vec<u8>) {
    if bytes.is_empty() {
        bytes.push(rng.next() as u8);
        return;
    }
    for _ in 0..1 + rng.below(4) {
        let i = rng.below(bytes.len());
        match rng.below(4) {
            0 => bytes[i] ^= 1 << rng.below(8),
            1 => bytes[i] = rng.next() as u8,
            2 => bytes.truncate(i),
            _ => {
                let tail = bytes[i..].to_vec();
                bytes.extend_from_slice(&tail);
            }
        }
        if bytes.is_empty() {
            return;
        }
    }
}
