//! Just enough protobuf to read and write the few danmaku frames we need,
//! without generated code.

pub enum Field<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed64(u64),
    Fixed32(u32),
}

impl<'a> Field<'a> {
    pub fn bytes(&self) -> &'a [u8] {
        match self {
            Field::Bytes(b) => b,
            _ => &[],
        }
    }

    pub fn str(&self) -> String {
        String::from_utf8_lossy(self.bytes()).into_owned()
    }

    pub fn u64(&self) -> u64 {
        match self {
            Field::Varint(v) | Field::Fixed64(v) => *v,
            Field::Fixed32(v) => *v as u64,
            Field::Bytes(_) => 0,
        }
    }
}

/// Iterates `(field number, value)` pairs; stops at the first malformed byte.
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0 }
    }

    fn varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = *self.buf.get(self.pos)?;
            self.pos += 1;
            v |= ((b & 0x7F) as u64) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let s = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(s)
    }
}

impl<'a> Iterator for Reader<'a> {
    type Item = (u32, Field<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.buf.len() {
            return None;
        }
        let key = self.varint()?;
        let field = (key >> 3) as u32;
        let value = match key & 7 {
            0 => Field::Varint(self.varint()?),
            1 => Field::Fixed64(u64::from_le_bytes(self.take(8)?.try_into().ok()?)),
            2 => {
                let n = self.varint()? as usize;
                Field::Bytes(self.take(n)?)
            }
            5 => Field::Fixed32(u32::from_le_bytes(self.take(4)?.try_into().ok()?)),
            _ => return None,
        };
        Some((field, value))
    }
}

/// First value of `field` in `buf`, if any.
pub fn find(buf: &[u8], field: u32) -> Option<Field<'_>> {
    Reader::new(buf).find(|(f, _)| *f == field).map(|(_, v)| v)
}

#[derive(Default)]
pub struct Writer(pub Vec<u8>);

impl Writer {
    fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.0.push((v as u8) | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }

    pub fn u64(&mut self, field: u32, v: u64) -> &mut Self {
        self.varint((field as u64) << 3);
        self.varint(v);
        self
    }

    pub fn bytes(&mut self, field: u32, b: &[u8]) -> &mut Self {
        self.varint(((field as u64) << 3) | 2);
        self.varint(b.len() as u64);
        self.0.extend_from_slice(b);
        self
    }

    pub fn str(&mut self, field: u32, s: &str) -> &mut Self {
        self.bytes(field, s.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut w = Writer::default();
        w.u64(2, 300).str(7, "ack").bytes(8, b"\x01\x02");
        let fields: Vec<_> = Reader::new(&w.0).collect();
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[0].0, 2);
        assert_eq!(fields[0].1.u64(), 300);
        assert_eq!(fields[1].1.str(), "ack");
        assert_eq!(fields[2].1.bytes(), b"\x01\x02");
    }

    #[test]
    fn truncated_input_stops() {
        assert_eq!(Reader::new(&[0x0A, 0x05, 0x01]).count(), 0);
    }
}
