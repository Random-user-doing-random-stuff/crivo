//! The fixed 12-byte message header (RFC 1035 section 4.1.1).
//!
//! The four section counts are not stored here: [`crate::Message`] derives
//! them from its section lengths, so they can never disagree with the data.

use crate::Error;
use crate::wire::{Reader, Writer};

/// Header ID and flags.
///
/// ```text
///   0  1  2  3  4  5  6  7  8  9 10 11 12 13 14 15
/// | QR|   Opcode  | AA| TC| RD| RA|   Z    |   RCODE   |
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Header {
    pub id: u16,
    /// `true` for a response, `false` for a query.
    pub qr: bool,
    /// 4 bits. 0 is a standard query.
    pub opcode: u8,
    /// Authoritative answer.
    pub aa: bool,
    /// Truncated: the answer did not fit and the client should retry over TCP.
    pub tc: bool,
    /// Recursion desired.
    pub rd: bool,
    /// Recursion available.
    pub ra: bool,
    /// 3 bits. Reserved in RFC 1035; later RFCs use two of them (AD and CD),
    /// so they are kept as-is.
    pub z: u8,
    /// 4 bits. 0 is NOERROR, 3 is NXDOMAIN.
    pub rcode: u8,
}

/// Response codes (RFC 1035 section 4.1.1).
pub mod rcode {
    pub const NOERROR: u8 = 0;
    /// The server could not interpret the query.
    pub const FORMERR: u8 = 1;
    /// The server could not process the query, e.g. its upstream failed.
    pub const SERVFAIL: u8 = 2;
    /// The name does not exist.
    pub const NXDOMAIN: u8 = 3;
    /// The server does not support this kind of query.
    pub const NOTIMP: u8 = 4;
    pub const REFUSED: u8 = 5;
}

impl Header {
    /// Reads the ID and flags. The caller reads the four counts that follow.
    pub(crate) fn read(r: &mut Reader) -> Result<Self, Error> {
        let id = r.u16()?;
        let flags = r.u16()?;
        let bit = |n: u16| flags & (1 << n) != 0;
        // The masks keep every value inside a u8, so the casts are lossless.
        Ok(Self {
            id,
            qr: bit(15),
            opcode: ((flags >> 11) & 0xF) as u8,
            aa: bit(10),
            tc: bit(9),
            rd: bit(8),
            ra: bit(7),
            z: ((flags >> 4) & 0x7) as u8,
            rcode: (flags & 0xF) as u8,
        })
    }

    /// Writes the ID and flags. Out-of-range opcode, z and rcode values are
    /// masked to their field width.
    pub(crate) fn write(&self, w: &mut Writer) {
        let flag = |b: bool, n: u16| u16::from(b) << n;
        let flags = flag(self.qr, 15)
            | (u16::from(self.opcode & 0xF) << 11)
            | flag(self.aa, 10)
            | flag(self.tc, 9)
            | flag(self.rd, 8)
            | flag(self.ra, 7)
            | (u16::from(self.z & 0x7) << 4)
            | u16::from(self.rcode & 0xF);
        w.u16(self.id);
        w.u16(flags);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(bytes: &[u8]) -> Result<Header, Error> {
        Header::read(&mut Reader::new(bytes))
    }

    fn write(h: &Header) -> Vec<u8> {
        let mut w = Writer::default();
        h.write(&mut w);
        w.buf
    }

    #[test]
    fn reads_a_typical_response() {
        // id 0xabcd, QR=1 RD=1 RA=1 rcode=3 (NXDOMAIN)
        let h = read(&[0xab, 0xcd, 0x81, 0x83]).unwrap();
        assert_eq!(
            h,
            Header {
                id: 0xabcd,
                qr: true,
                rd: true,
                ra: true,
                rcode: 3,
                ..Header::default()
            }
        );
    }

    #[test]
    fn every_flag_bit_round_trips() {
        for flags in 0..=u16::MAX {
            let [hi, lo] = flags.to_be_bytes();
            let h = read(&[0, 1, hi, lo]).unwrap();
            assert_eq!(write(&h), [0, 1, hi, lo]);
        }
    }

    #[test]
    fn write_masks_out_of_range_fields() {
        let h = Header {
            opcode: 0xFF,
            z: 0xFF,
            rcode: 0xFF,
            ..Header::default()
        };
        assert_eq!(write(&h), [0, 0, 0x78, 0x7F]);
    }

    #[test]
    fn truncated_header_is_an_error() {
        assert_eq!(read(&[]), Err(Error::Truncated));
        assert_eq!(read(&[0, 1, 2]), Err(Error::Truncated));
    }
}
