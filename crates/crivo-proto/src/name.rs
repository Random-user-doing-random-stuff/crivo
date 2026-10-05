//! Domain names: labels, length limits and compression (RFC 1035 sections
//! 2.3.4, 3.1 and 4.1.4).

use std::fmt;

use crate::Error;
use crate::wire::{Reader, Writer};

const MAX_LABEL: usize = 63;
/// Limit on the wire form: every label plus its length byte, plus the root byte.
const MAX_NAME: usize = 255;
/// Offsets at or above this cannot be expressed in a 14-bit pointer.
const MAX_POINTER: usize = 0x3FFF;

/// A domain name, stored as its labels without the trailing root label.
///
/// Labels are raw bytes because DNS allows any byte in a label. The fields are
/// private so every `Name` respects the label and length limits.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Name {
    labels: Vec<Vec<u8>>,
}

impl Name {
    /// The root name, `.`.
    pub fn root() -> Self {
        Self::default()
    }

    /// Parses dotted text such as `example.com` or `example.com.`.
    /// Escapes (`\.`, `\DDD`) are not supported.
    pub fn from_ascii(text: &str) -> Result<Self, Error> {
        let text = text.strip_suffix('.').unwrap_or(text);
        if text.is_empty() {
            return Ok(Self::root());
        }
        Self::from_labels(text.split('.').map(|l| l.as_bytes().to_vec()).collect())
    }

    fn from_labels(labels: Vec<Vec<u8>>) -> Result<Self, Error> {
        if labels.iter().any(|l| l.is_empty()) {
            return Err(Error::EmptyLabel);
        }
        if labels.iter().any(|l| l.len() > MAX_LABEL) {
            return Err(Error::LabelTooLong);
        }
        let name = Self { labels };
        if name.wire_len() > MAX_NAME {
            return Err(Error::NameTooLong);
        }
        Ok(name)
    }

    /// The labels, most specific first, without the root.
    pub fn labels(&self) -> &[Vec<u8>] {
        &self.labels
    }

    fn wire_len(&self) -> usize {
        self.labels.iter().map(|l| l.len() + 1).sum::<usize>() + 1
    }

    /// Reads a possibly compressed name starting at the reader's position.
    ///
    /// Every pointer must point strictly before the start of the segment it
    /// was found in. Positions therefore only go down, which makes pointer
    /// loops impossible.
    pub(crate) fn read(r: &mut Reader) -> Result<Self, Error> {
        let mut labels = Vec::new();
        let mut len = 1; // the root byte
        let mut cursor = Reader::new(r.msg);
        cursor.pos = r.pos;
        let mut segment_start = r.pos;
        // Where the caller's reader resumes: after the first pointer, or
        // after the root byte if there is no pointer.
        let mut resume = None;

        loop {
            let first = cursor.u8()?;
            match first >> 6 {
                0b00 if first == 0 => break,
                0b00 => {
                    let label = cursor.bytes(usize::from(first))?;
                    len += label.len() + 1;
                    if len > MAX_NAME {
                        return Err(Error::NameTooLong);
                    }
                    labels.push(label.to_vec());
                }
                0b11 => {
                    let target = usize::from(u16::from_be_bytes([first & 0x3F, cursor.u8()?]));
                    if target >= segment_start {
                        return Err(Error::BadPointer);
                    }
                    resume.get_or_insert(cursor.pos);
                    cursor.pos = target;
                    segment_start = target;
                }
                // 0b01 and 0b10 are extended and reserved label types.
                _ => return Err(Error::BadLabelType(first)),
            }
        }

        r.pos = resume.unwrap_or(cursor.pos);
        Ok(Self { labels })
    }

    /// Writes the name, pointing back at an earlier copy of the longest
    /// already-written suffix when there is one.
    pub(crate) fn write(&self, w: &mut Writer) {
        let mut rest = self.labels.as_slice();
        while let [label, tail @ ..] = rest {
            if let Some(&offset) = w.names.get(rest) {
                w.u16(0xC000 | offset);
                return;
            }
            if let Ok(offset) = u16::try_from(w.buf.len())
                && usize::from(offset) <= MAX_POINTER
            {
                w.names.insert(rest.to_vec(), offset);
            }
            // Labels are at most 63 bytes (checked on construction), so this
            // cast is lossless.
            w.buf.push(label.len() as u8);
            w.buf.extend_from_slice(label);
            rest = tail;
        }
        w.buf.push(0);
    }
}

/// Dotted text with a trailing dot. Dots, backslashes and bytes that are not
/// printable ASCII are escaped, so names from the network can be logged and
/// displayed without injecting control characters.
impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.labels.is_empty() {
            return f.write_str(".");
        }
        for label in &self.labels {
            for &b in label {
                match b {
                    b'.' | b'\\' => write!(f, "\\{}", char::from(b))?,
                    0x21..=0x7E => write!(f, "{}", char::from(b))?,
                    _ => write!(f, "\\{b:03}")?,
                }
            }
            f.write_str(".")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_at(msg: &[u8], pos: usize) -> (Result<Name, Error>, usize) {
        let mut r = Reader::new(msg);
        r.pos = pos;
        let name = Name::read(&mut r);
        (name, r.pos)
    }

    fn name(s: &str) -> Name {
        Name::from_ascii(s).unwrap()
    }

    #[test]
    fn from_ascii_accepts_relative_absolute_and_root() {
        assert_eq!(name("example.com"), name("example.com."));
        assert_eq!(
            name("example.com").labels(),
            [b"example".to_vec(), b"com".to_vec()]
        );
        assert_eq!(name("."), Name::root());
        assert_eq!(name(""), Name::root());
    }

    #[test]
    fn from_ascii_rejects_bad_names() {
        assert_eq!(Name::from_ascii("a..b"), Err(Error::EmptyLabel));
        assert_eq!(Name::from_ascii(".a"), Err(Error::EmptyLabel));
        assert_eq!(Name::from_ascii(&"a".repeat(64)), Err(Error::LabelTooLong));
        assert!(Name::from_ascii(&"a".repeat(63)).is_ok());
        // 127 labels of "a" = 127 * 2 + 1 = 255 bytes: the limit.
        let max = vec!["a"; 127].join(".");
        assert!(Name::from_ascii(&max).is_ok());
        assert_eq!(
            Name::from_ascii(&format!("a.{max}")),
            Err(Error::NameTooLong)
        );
    }

    #[test]
    fn display_escapes_unsafe_bytes() {
        assert_eq!(name("Example.COM").to_string(), "Example.COM.");
        assert_eq!(Name::root().to_string(), ".");
        let weird = Name::from_labels(vec![b"a.b\\c".to_vec(), b"\n\x7f ".to_vec()]).unwrap();
        assert_eq!(weird.to_string(), "a\\.b\\\\c.\\010\\127\\032.");
    }

    #[test]
    fn reads_an_uncompressed_name() {
        let msg = b"\x07example\x03com\x00rest";
        assert_eq!(read_at(msg, 0), (Ok(name("example.com")), 13));
        assert_eq!(read_at(b"\x00", 0), (Ok(Name::root()), 1));
    }

    #[test]
    fn reads_a_compressed_name() {
        // "example.com" at 0, then "www" + pointer to 0 at 13.
        let msg = b"\x07example\x03com\x00\x03www\xc0\x00tail";
        assert_eq!(read_at(msg, 13), (Ok(name("www.example.com")), 19));
        // A name that is only a pointer.
        let msg = b"\x03com\x00\xc0\x00";
        assert_eq!(read_at(msg, 5), (Ok(name("com")), 7));
    }

    #[test]
    fn follows_pointer_chains() {
        // "com" at 0, "example" + ptr(0) at 5, "www" + ptr(5) at 15.
        let msg = b"\x03com\x00\x07example\xc0\x00\x03www\xc0\x05";
        assert_eq!(read_at(msg, 15), (Ok(name("www.example.com")), 21));
    }

    #[test]
    fn rejects_pointer_loops_and_forward_pointers() {
        // Points at itself.
        assert_eq!(read_at(b"\xc0\x00", 0).0, Err(Error::BadPointer));
        // Points forward.
        assert_eq!(read_at(b"\xc0\x02\x00", 0).0, Err(Error::BadPointer));
        // Backward jump into a label that leads back to the same pointer:
        // label "a" at 0, pointer at 2 -> 0. Reading from 2 jumps to 0, reads
        // "a", then meets the pointer at 2 again, which is not before 0.
        assert_eq!(read_at(b"\x01a\xc0\x00", 2).0, Err(Error::BadPointer));
        // Pointer past the end of the message.
        assert_eq!(read_at(b"\x00\xc0\x05", 1).0, Err(Error::BadPointer));
    }

    #[test]
    fn rejects_truncation() {
        assert_eq!(read_at(b"", 0).0, Err(Error::Truncated));
        assert_eq!(read_at(b"\x03co", 0).0, Err(Error::Truncated));
        assert_eq!(read_at(b"\x03com", 0).0, Err(Error::Truncated));
        assert_eq!(read_at(b"\xc0", 0).0, Err(Error::Truncated));
    }

    #[test]
    fn rejects_reserved_label_types() {
        assert_eq!(read_at(b"\x40", 0).0, Err(Error::BadLabelType(0x40)));
        assert_eq!(read_at(b"\x80", 0).0, Err(Error::BadLabelType(0x80)));
    }

    #[test]
    fn rejects_names_over_255_bytes() {
        let mut msg = Vec::new();
        for _ in 0..128 {
            msg.extend_from_slice(b"\x01a");
        }
        msg.push(0);
        assert_eq!(read_at(&msg, 0).0, Err(Error::NameTooLong));
        assert!(read_at(msg.get(2..).unwrap(), 0).0.is_ok());
    }

    #[test]
    fn rejects_names_over_255_bytes_built_through_pointers() {
        // 100 bytes of labels, then a second 200-byte run that points to it.
        let mut msg = Vec::new();
        for _ in 0..25 {
            msg.extend_from_slice(b"\x03abc");
        }
        msg.push(0);
        let start = msg.len();
        for _ in 0..50 {
            msg.extend_from_slice(b"\x03abc");
        }
        msg.extend_from_slice(b"\xc0\x00");
        assert_eq!(read_at(&msg, start).0, Err(Error::NameTooLong));
    }

    #[test]
    fn write_compresses_repeated_suffixes() {
        let mut w = Writer::default();
        name("example.com").write(&mut w);
        name("www.example.com").write(&mut w);
        name("mail.com").write(&mut w);
        name("example.com").write(&mut w);
        assert_eq!(
            w.buf,
            b"\x07example\x03com\x00\x03www\xc0\x00\x04mail\xc0\x08\xc0\x00"
        );
        let mut r = Reader::new(&w.buf);
        for expected in ["example.com", "www.example.com", "mail.com", "example.com"] {
            assert_eq!(Name::read(&mut r), Ok(name(expected)));
        }
    }

    #[test]
    fn write_compression_is_case_exact() {
        let mut w = Writer::default();
        name("example.com").write(&mut w);
        name("EXAMPLE.com").write(&mut w);
        assert_eq!(w.buf, b"\x07example\x03com\x00\x07EXAMPLE\xc0\x08");
    }

    #[test]
    fn write_root() {
        let mut w = Writer::default();
        Name::root().write(&mut w);
        assert_eq!(w.buf, b"\x00");
    }

    #[test]
    fn write_does_not_point_past_14_bits() {
        let mut w = Writer::default();
        w.buf.resize(0x4000, 0);
        name("far.away").write(&mut w);
        name("far.away").write(&mut w);
        assert_eq!(
            w.buf.get(0x4000..),
            Some(&b"\x03far\x04away\x00\x03far\x04away\x00"[..])
        );
    }
}
