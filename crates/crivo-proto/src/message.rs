//! A whole DNS message (RFC 1035 section 4.1).

use crate::wire::{Reader, Writer};
use crate::{Error, Header, Name, Record};

/// An entry in the question section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub name: Name,
    pub qtype: u16,
    pub qclass: u16,
}

/// A DNS message: a header and four sections.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Message {
    pub header: Header,
    pub questions: Vec<Question>,
    pub answers: Vec<Record>,
    pub authorities: Vec<Record>,
    pub additionals: Vec<Record>,
}

impl Message {
    /// Parses a message from untrusted bytes. Never panics.
    ///
    /// Bytes after the last record are ignored, as many resolvers do.
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        let mut r = Reader::new(bytes);
        let header = Header::read(&mut r)?;
        let [qd, an, ns, ar] = [r.u16()?, r.u16()?, r.u16()?, r.u16()?];

        // No `with_capacity(count)`: the counts are untrusted, and each entry
        // needs real bytes, so a lying count fails with `Truncated` instead.
        let questions = (0..qd)
            .map(|_| {
                Ok(Question {
                    name: Name::read(&mut r)?,
                    qtype: r.u16()?,
                    qclass: r.u16()?,
                })
            })
            .collect::<Result<_, Error>>()?;
        let mut records = |n: u16| {
            (0..n)
                .map(|_| Record::read(&mut r))
                .collect::<Result<_, _>>()
        };
        Ok(Self {
            header,
            questions,
            answers: records(an)?,
            authorities: records(ns)?,
            additionals: records(ar)?,
        })
    }

    /// Serializes the message, compressing names. The section counts in
    /// the header come from the section lengths.
    pub fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        let count = |n: usize| u16::try_from(n).map_err(|_| Error::TooManyEntries);
        let mut w = Writer::default();
        self.header.write(&mut w);
        w.u16(count(self.questions.len())?);
        w.u16(count(self.answers.len())?);
        w.u16(count(self.authorities.len())?);
        w.u16(count(self.additionals.len())?);
        for q in &self.questions {
            q.name.write(&mut w);
            w.u16(q.qtype);
            w.u16(q.qclass);
        }
        for rec in self
            .answers
            .iter()
            .chain(&self.authorities)
            .chain(&self.additionals)
        {
            rec.write(&mut w)?;
        }
        Ok(w.buf)
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crate::{RData, class, rtype};

    /// `dig example.com A` as sent by dig 9.18, minus the EDNS cookie.
    const QUERY: &[u8] = b"\x12\x34\x01\x20\x00\x01\x00\x00\x00\x00\x00\x01\
        \x07example\x03com\x00\x00\x01\x00\x01\
        \x00\x00\x29\x04\xd0\x00\x00\x00\x00\x00\x00";

    /// A response with two answers that use compression pointers.
    const RESPONSE: &[u8] = b"\xab\xcd\x81\x80\x00\x01\x00\x02\x00\x00\x00\x00\
        \x03www\x07example\x03com\x00\x00\x01\x00\x01\
        \xc0\x0c\x00\x05\x00\x01\x00\x00\x0e\x10\x00\x02\xc0\x10\
        \xc0\x10\x00\x01\x00\x01\x00\x00\x01\x2c\x00\x04\x5d\xb8\xd8\x22";

    fn name(s: &str) -> Name {
        Name::from_ascii(s).unwrap()
    }

    #[test]
    fn parses_a_dig_query() {
        let m = Message::parse(QUERY).unwrap();
        assert_eq!(m.header.id, 0x1234);
        assert!(!m.header.qr && m.header.rd);
        assert_eq!(
            m.questions,
            [Question {
                name: name("example.com"),
                qtype: rtype::A,
                qclass: class::IN
            }]
        );
        assert!(m.answers.is_empty() && m.authorities.is_empty());
        // The EDNS OPT pseudo-record passes through as raw data.
        let opt = m.additionals.first().unwrap();
        assert_eq!(opt.name, Name::root());
        assert_eq!(opt.class, 1232);
        assert_eq!(
            opt.data,
            RData::Unknown {
                rtype: 41,
                data: vec![]
            }
        );
        assert_eq!(m.to_bytes().unwrap(), QUERY);
    }

    #[test]
    fn parses_a_compressed_response() {
        let m = Message::parse(RESPONSE).unwrap();
        assert_eq!(m.questions.first().unwrap().name, name("www.example.com"));
        assert_eq!(
            m.answers,
            [
                Record {
                    name: name("www.example.com"),
                    class: class::IN,
                    ttl: 3600,
                    data: RData::Cname(name("example.com")),
                },
                Record {
                    name: name("example.com"),
                    class: class::IN,
                    ttl: 300,
                    data: RData::A(Ipv4Addr::new(93, 184, 216, 34)),
                },
            ]
        );
        // Our compressor makes the same choices as the original.
        assert_eq!(m.to_bytes().unwrap(), RESPONSE);
    }

    #[test]
    fn empty_message_round_trips() {
        let m = Message::default();
        let bytes = m.to_bytes().unwrap();
        assert_eq!(bytes, [0; 12]);
        assert_eq!(Message::parse(&bytes), Ok(m));
    }

    #[test]
    fn trailing_bytes_are_ignored() {
        let mut bytes = QUERY.to_vec();
        bytes.extend_from_slice(b"junk");
        assert_eq!(Message::parse(&bytes), Message::parse(QUERY));
    }

    #[test]
    fn every_truncation_is_an_error() {
        for msg in [QUERY, RESPONSE] {
            for cut in 0..msg.len() {
                assert_eq!(
                    Message::parse(msg.get(..cut).unwrap()),
                    Err(Error::Truncated),
                    "cut at {cut}"
                );
            }
        }
    }

    #[test]
    fn lying_counts_are_an_error_not_a_huge_allocation() {
        let mut bytes = QUERY.to_vec();
        // Claim 65535 answers.
        bytes.splice(6..8, [0xff, 0xff]);
        assert_eq!(Message::parse(&bytes), Err(Error::Truncated));
    }

    #[test]
    fn too_many_entries_fails_to_serialize() {
        let q = Question {
            name: Name::root(),
            qtype: rtype::A,
            qclass: class::IN,
        };
        let m = Message {
            questions: vec![q; 65536],
            ..Message::default()
        };
        assert_eq!(m.to_bytes(), Err(Error::TooManyEntries));
    }

    #[test]
    fn record_errors_propagate_from_to_bytes() {
        let m = Message {
            answers: vec![Record {
                name: Name::root(),
                class: class::IN,
                ttl: 0,
                data: RData::Txt(vec![vec![0; 300]]),
            }],
            ..Message::default()
        };
        assert_eq!(m.to_bytes(), Err(Error::TxtTooLong));
    }
}
