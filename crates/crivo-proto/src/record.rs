//! Resource records (RFC 1035 sections 3.2 and 4.1.3).

use std::net::{Ipv4Addr, Ipv6Addr};

use crate::wire::{Reader, Writer};
use crate::{Error, Name};

/// Record type numbers used by this crate.
pub mod rtype {
    pub const A: u16 = 1;
    pub const NS: u16 = 2;
    pub const CNAME: u16 = 5;
    pub const SOA: u16 = 6;
    pub const PTR: u16 = 12;
    pub const MX: u16 = 15;
    pub const TXT: u16 = 16;
    pub const AAAA: u16 = 28;
}

/// Class numbers.
pub mod class {
    /// The Internet class, used by virtually every query.
    pub const IN: u16 = 1;
}

/// A resource record. Its type is carried by [`RData`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub name: Name,
    /// Usually [`class::IN`]. OPT records (EDNS) reuse this field for the
    /// UDP payload size, so any value is allowed.
    pub class: u16,
    pub ttl: u32,
    pub data: RData,
}

/// Record data. Types this crate does not model are kept as raw bytes, so
/// they pass through unchanged.
///
/// Only the RFC 1035 types (NS, CNAME, SOA, PTR, MX) may contain compressed
/// names. Newer types must not (RFC 3597 section 4), which is why keeping
/// them raw is safe even when the surrounding message is re-compressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RData {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    Cname(Name),
    Ns(Name),
    Ptr(Name),
    Mx {
        preference: u16,
        exchange: Name,
    },
    /// One or more character strings of up to 255 bytes each.
    Txt(Vec<Vec<u8>>),
    Soa {
        mname: Name,
        rname: Name,
        serial: u32,
        refresh: u32,
        retry: u32,
        expire: u32,
        minimum: u32,
    },
    Unknown {
        rtype: u16,
        data: Vec<u8>,
    },
}

impl RData {
    /// The record type number of this data.
    pub fn rtype(&self) -> u16 {
        match self {
            Self::A(_) => rtype::A,
            Self::Aaaa(_) => rtype::AAAA,
            Self::Cname(_) => rtype::CNAME,
            Self::Ns(_) => rtype::NS,
            Self::Ptr(_) => rtype::PTR,
            Self::Mx { .. } => rtype::MX,
            Self::Txt(_) => rtype::TXT,
            Self::Soa { .. } => rtype::SOA,
            Self::Unknown { rtype, .. } => *rtype,
        }
    }

    /// Reads `len` bytes of data of type `rtype`. Fails unless the data uses
    /// exactly `len` bytes.
    fn read(r: &mut Reader, rtype: u16, len: usize) -> Result<Self, Error> {
        let end = r.pos.checked_add(len).ok_or(Error::Truncated)?;
        if end > r.msg.len() {
            return Err(Error::Truncated);
        }
        let data = match rtype {
            rtype::A => Self::A(Ipv4Addr::from(r.array::<4>()?)),
            rtype::AAAA => Self::Aaaa(Ipv6Addr::from(r.array::<16>()?)),
            rtype::CNAME => Self::Cname(Name::read(r)?),
            rtype::NS => Self::Ns(Name::read(r)?),
            rtype::PTR => Self::Ptr(Name::read(r)?),
            rtype::MX => Self::Mx {
                preference: r.u16()?,
                exchange: Name::read(r)?,
            },
            rtype::TXT => {
                let mut strings = Vec::new();
                while r.pos < end {
                    let n = r.u8()?;
                    strings.push(r.bytes(usize::from(n))?.to_vec());
                }
                Self::Txt(strings)
            }
            rtype::SOA => Self::Soa {
                mname: Name::read(r)?,
                rname: Name::read(r)?,
                serial: r.u32()?,
                refresh: r.u32()?,
                retry: r.u32()?,
                expire: r.u32()?,
                minimum: r.u32()?,
            },
            _ => Self::Unknown {
                rtype,
                data: r.bytes(len)?.to_vec(),
            },
        };
        // A typed parse can stop short of, or run past, the declared length.
        if r.pos != end {
            return Err(Error::RdataLength);
        }
        Ok(data)
    }

    fn write(&self, w: &mut Writer) -> Result<(), Error> {
        match self {
            Self::A(ip) => w.buf.extend_from_slice(&ip.octets()),
            Self::Aaaa(ip) => w.buf.extend_from_slice(&ip.octets()),
            Self::Cname(n) | Self::Ns(n) | Self::Ptr(n) => n.write(w),
            Self::Mx {
                preference,
                exchange,
            } => {
                w.u16(*preference);
                exchange.write(w);
            }
            Self::Txt(strings) => {
                for s in strings {
                    w.buf
                        .push(u8::try_from(s.len()).map_err(|_| Error::TxtTooLong)?);
                    w.buf.extend_from_slice(s);
                }
            }
            Self::Soa {
                mname,
                rname,
                serial,
                refresh,
                retry,
                expire,
                minimum,
            } => {
                mname.write(w);
                rname.write(w);
                for v in [serial, refresh, retry, expire, minimum] {
                    w.u32(*v);
                }
            }
            Self::Unknown { data, .. } => w.buf.extend_from_slice(data),
        }
        Ok(())
    }
}

impl Record {
    pub(crate) fn read(r: &mut Reader) -> Result<Self, Error> {
        let name = Name::read(r)?;
        let rtype = r.u16()?;
        let class = r.u16()?;
        let ttl = r.u32()?;
        let len = usize::from(r.u16()?);
        let data = RData::read(r, rtype, len)?;
        Ok(Self {
            name,
            class,
            ttl,
            data,
        })
    }

    pub(crate) fn write(&self, w: &mut Writer) -> Result<(), Error> {
        self.name.write(w);
        w.u16(self.data.rtype());
        w.u16(self.class);
        w.u32(self.ttl);
        // Reserve the length field, write the data, then fill the length in.
        let len_at = w.buf.len();
        w.u16(0);
        self.data.write(w)?;
        let len = u16::try_from(w.buf.len() - len_at - 2).map_err(|_| Error::RdataTooLong)?;
        if let Some(slot) = w.buf.get_mut(len_at..len_at + 2) {
            slot.copy_from_slice(&len.to_be_bytes());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(s: &str) -> Name {
        Name::from_ascii(s).unwrap()
    }

    fn rec(data: RData) -> Record {
        Record {
            name: name("example.com"),
            class: class::IN,
            ttl: 300,
            data,
        }
    }

    fn to_bytes(r: &Record) -> Vec<u8> {
        let mut w = Writer::default();
        r.write(&mut w).unwrap();
        w.buf
    }

    fn parse(bytes: &[u8]) -> Result<Record, Error> {
        let mut r = Reader::new(bytes);
        let rec = Record::read(&mut r)?;
        assert_eq!(r.pos, bytes.len(), "record must consume all its bytes");
        Ok(rec)
    }

    /// Owner name + type + class IN + TTL 300 + rdlength, followed by `rdata`.
    fn wire(rtype: u16, rdata: &[u8]) -> Vec<u8> {
        let mut v = b"\x07example\x03com\x00".to_vec();
        v.extend_from_slice(&rtype.to_be_bytes());
        v.extend_from_slice(&[0, 1, 0, 0, 1, 44]);
        v.extend_from_slice(&u16::try_from(rdata.len()).unwrap().to_be_bytes());
        v.extend_from_slice(rdata);
        v
    }

    #[test]
    fn reads_an_a_record() {
        let bytes = wire(rtype::A, &[93, 184, 216, 34]);
        assert_eq!(
            parse(&bytes),
            Ok(rec(RData::A(Ipv4Addr::new(93, 184, 216, 34))))
        );
        assert_eq!(
            to_bytes(&rec(RData::A(Ipv4Addr::new(93, 184, 216, 34)))),
            bytes
        );
    }

    #[test]
    fn every_typed_variant_round_trips() {
        let cases = [
            RData::A(Ipv4Addr::LOCALHOST),
            RData::Aaaa(Ipv6Addr::LOCALHOST),
            RData::Cname(name("www.example.com")),
            RData::Ns(name("ns1.example.com")),
            RData::Ptr(name("host.example.com")),
            RData::Mx {
                preference: 10,
                exchange: name("mail.example.com"),
            },
            RData::Txt(vec![b"v=spf1 -all".to_vec(), vec![], vec![b'x'; 255]]),
            RData::Txt(vec![]),
            RData::Soa {
                mname: name("ns1.example.com"),
                rname: name("hostmaster.example.com"),
                serial: 2026100501,
                refresh: 7200,
                retry: 3600,
                expire: 1209600,
                minimum: 300,
            },
            RData::Unknown {
                rtype: 41,
                data: vec![0, 10, 0, 4, 1, 2, 3, 4],
            },
            RData::Unknown {
                rtype: 65535,
                data: vec![],
            },
        ];
        for data in cases {
            let r = rec(data);
            assert_eq!(parse(&to_bytes(&r)), Ok(r));
        }
    }

    #[test]
    fn rdata_names_are_compressed_against_the_owner() {
        let bytes = to_bytes(&rec(RData::Cname(name("www.example.com"))));
        // owner(13) + fixed(10) + "www"(4) + pointer(2)
        assert_eq!(bytes.len(), 29);
        assert!(bytes.ends_with(b"\x03www\xc0\x00"));
    }

    #[test]
    fn rtype_matches_variant() {
        assert_eq!(RData::Txt(vec![]).rtype(), rtype::TXT);
        assert_eq!(
            RData::Unknown {
                rtype: 99,
                data: vec![]
            }
            .rtype(),
            99
        );
    }

    #[test]
    fn rejects_wrong_rdata_length() {
        // A record with 3 or 5 bytes of data.
        assert_eq!(parse(&wire(rtype::A, &[1, 2, 3])), Err(Error::Truncated));
        assert_eq!(
            parse(&wire(rtype::A, &[1, 2, 3, 4, 5])),
            Err(Error::RdataLength)
        );
        // CNAME whose name is shorter than rdlength says.
        assert_eq!(
            parse(&wire(rtype::CNAME, b"\x01a\x00\x00")),
            Err(Error::RdataLength)
        );
        // TXT string that runs past rdlength (but not past the buffer).
        let mut bytes = wire(rtype::TXT, b"\x05ab");
        bytes.extend_from_slice(b"cde");
        assert_eq!(parse(&bytes), Err(Error::RdataLength));
    }

    #[test]
    fn rejects_rdlength_past_end_of_message() {
        let mut bytes = wire(99, &[1, 2, 3]);
        bytes.truncate(bytes.len() - 1);
        assert_eq!(parse(&bytes), Err(Error::Truncated));
    }

    #[test]
    fn rejects_truncated_fixed_fields() {
        let bytes = wire(rtype::A, &[1, 2, 3, 4]);
        for cut in 0..bytes.len() {
            assert!(parse(bytes.get(..cut).unwrap()).is_err(), "cut at {cut}");
        }
    }

    #[test]
    fn rejects_oversized_data_on_write() {
        let mut w = Writer::default();
        let txt = rec(RData::Txt(vec![vec![0; 256]]));
        assert_eq!(txt.write(&mut w), Err(Error::TxtTooLong));
        let big = rec(RData::Unknown {
            rtype: 99,
            data: vec![0; 65536],
        });
        assert_eq!(big.write(&mut Writer::default()), Err(Error::RdataTooLong));
    }
}
