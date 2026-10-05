//! Bounds-checked byte reading and writing shared by every part of the message.

use std::collections::HashMap;

use crate::Error;

/// A cursor over a whole message. Names need the whole message (not just the
/// current record) because compression pointers can point anywhere before them.
pub(crate) struct Reader<'a> {
    pub(crate) msg: &'a [u8],
    pub(crate) pos: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(msg: &'a [u8]) -> Self {
        Self { msg, pos: 0 }
    }

    pub(crate) fn bytes(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let end = self.pos.checked_add(n).ok_or(Error::Truncated)?;
        let out = self.msg.get(self.pos..end).ok_or(Error::Truncated)?;
        self.pos = end;
        Ok(out)
    }

    pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let mut out = [0; N];
        out.copy_from_slice(self.bytes(N)?);
        Ok(out)
    }

    pub(crate) fn u8(&mut self) -> Result<u8, Error> {
        Ok(u8::from_be_bytes(self.array()?))
    }

    pub(crate) fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_be_bytes(self.array()?))
    }

    pub(crate) fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_be_bytes(self.array()?))
    }
}

/// An output buffer that remembers where each name suffix was written, so
/// later names can point back at it instead of repeating it.
#[derive(Default)]
pub(crate) struct Writer {
    pub(crate) buf: Vec<u8>,
    /// Name suffix (as labels) -> offset in `buf`. Keys are byte-exact, not
    /// case-folded, so a parse/serialize round trip preserves case.
    pub(crate) names: HashMap<Vec<Vec<u8>>, u16>,
}

impl Writer {
    pub(crate) fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    pub(crate) fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_big_endian_integers() {
        let mut r = Reader::new(&[1, 0x01, 0x02, 0, 0, 0x01, 0x00]);
        assert_eq!(r.u8(), Ok(1));
        assert_eq!(r.u16(), Ok(0x0102));
        assert_eq!(r.u32(), Ok(0x100));
        assert_eq!(r.pos, 7);
    }

    #[test]
    fn short_reads_fail_without_moving() {
        let mut r = Reader::new(&[1, 2, 3]);
        assert_eq!(r.u32(), Err(Error::Truncated));
        assert_eq!(r.pos, 0);
        assert_eq!(r.bytes(usize::MAX), Err(Error::Truncated));
        assert_eq!(r.bytes(3), Ok(&[1, 2, 3][..]));
        assert_eq!(r.u8(), Err(Error::Truncated));
    }

    #[test]
    fn writes_big_endian_integers() {
        let mut w = Writer::default();
        w.u16(0x0102);
        w.u32(0x03040506);
        assert_eq!(w.buf, [1, 2, 3, 4, 5, 6]);
    }
}
