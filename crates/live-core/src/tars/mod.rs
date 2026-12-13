//! Tencent Tars binary codec (the subset Huya uses) and TUP3 request packets.
//!
//! Decoding is schema-less: a struct is parsed into a `tag -> TarsValue` map and
//! callers pick the fields they need. That keeps each Huya message type to a
//! few accessor calls instead of a generated struct per message.

use std::collections::BTreeMap;

use anyhow::{anyhow, bail, Result};

const INT1: u8 = 0;
const INT2: u8 = 1;
const INT4: u8 = 2;
const INT8: u8 = 3;
const FLOAT: u8 = 4;
const DOUBLE: u8 = 5;
const STRING1: u8 = 6;
const STRING4: u8 = 7;
const MAP: u8 = 8;
const LIST: u8 = 9;
const STRUCT_BEGIN: u8 = 10;
const STRUCT_END: u8 = 11;
const ZERO: u8 = 12;
const SIMPLE_LIST: u8 = 13;

// ---------------------------------------------------------------- writer

#[derive(Default)]
pub struct TarsWriter {
    buf: Vec<u8>,
}

impl TarsWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    fn head(&mut self, ty: u8, tag: u8) {
        if tag < 15 {
            self.buf.push((tag << 4) | ty);
        } else {
            self.buf.push(0xF0 | ty);
            self.buf.push(tag);
        }
    }

    pub fn int(&mut self, tag: u8, v: i64) -> &mut Self {
        if v == 0 {
            self.head(ZERO, tag);
        } else if (i8::MIN as i64..=i8::MAX as i64).contains(&v) {
            self.head(INT1, tag);
            self.buf.push(v as i8 as u8);
        } else if (i16::MIN as i64..=i16::MAX as i64).contains(&v) {
            self.head(INT2, tag);
            self.buf.extend_from_slice(&(v as i16).to_be_bytes());
        } else if (i32::MIN as i64..=i32::MAX as i64).contains(&v) {
            self.head(INT4, tag);
            self.buf.extend_from_slice(&(v as i32).to_be_bytes());
        } else {
            self.head(INT8, tag);
            self.buf.extend_from_slice(&v.to_be_bytes());
        }
        self
    }

    pub fn bool(&mut self, tag: u8, v: bool) -> &mut Self {
        self.int(tag, v as i64)
    }

    pub fn string(&mut self, tag: u8, s: &str) -> &mut Self {
        let b = s.as_bytes();
        if b.len() > 255 {
            self.head(STRING4, tag);
            self.buf.extend_from_slice(&(b.len() as i32).to_be_bytes());
        } else {
            self.head(STRING1, tag);
            self.buf.push(b.len() as u8);
        }
        self.buf.extend_from_slice(b);
        self
    }

    pub fn bytes(&mut self, tag: u8, b: &[u8]) -> &mut Self {
        self.head(SIMPLE_LIST, tag);
        self.head(INT1, 0);
        self.int(0, b.len() as i64);
        self.buf.extend_from_slice(b);
        self
    }

    pub fn struct_with(&mut self, tag: u8, f: impl FnOnce(&mut TarsWriter)) -> &mut Self {
        self.head(STRUCT_BEGIN, tag);
        f(self);
        self.head(STRUCT_END, 0);
        self
    }

    pub fn map_str_bytes(&mut self, tag: u8, entries: &[(&str, &[u8])]) -> &mut Self {
        self.head(MAP, tag);
        self.int(0, entries.len() as i64);
        for (k, v) in entries {
            self.string(0, k);
            self.bytes(1, v);
        }
        self
    }

    pub fn map_str_str(&mut self, tag: u8, entries: &[(&str, &str)]) -> &mut Self {
        self.head(MAP, tag);
        self.int(0, entries.len() as i64);
        for (k, v) in entries {
            self.string(0, k);
            self.string(1, v);
        }
        self
    }
}

// ---------------------------------------------------------------- reader

#[derive(Debug, Clone)]
pub enum TarsValue {
    Int(i64),
    Float(f64),
    Str(String),
    Bytes(Vec<u8>),
    List(Vec<TarsValue>),
    Map(Vec<(TarsValue, TarsValue)>),
    Struct(TarsStruct),
}

#[derive(Debug, Clone, Default)]
pub struct TarsStruct(pub BTreeMap<u8, TarsValue>);

impl TarsStruct {
    /// Parse a byte buffer as a sequence of tagged fields (a struct body).
    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut r = Reader { data, pos: 0 };
        r.read_fields(false)
    }

    pub fn get(&self, tag: u8) -> Option<&TarsValue> {
        self.0.get(&tag)
    }

    pub fn int(&self, tag: u8) -> i64 {
        match self.get(tag) {
            Some(TarsValue::Int(v)) => *v,
            Some(TarsValue::Float(v)) => *v as i64,
            _ => 0,
        }
    }

    pub fn string(&self, tag: u8) -> String {
        match self.get(tag) {
            Some(TarsValue::Str(s)) => s.clone(),
            Some(TarsValue::Bytes(b)) => String::from_utf8_lossy(b).into_owned(),
            _ => String::new(),
        }
    }

    pub fn bytes(&self, tag: u8) -> &[u8] {
        match self.get(tag) {
            Some(TarsValue::Bytes(b)) => b,
            _ => &[],
        }
    }

    pub fn strukt(&self, tag: u8) -> TarsStruct {
        match self.get(tag) {
            Some(TarsValue::Struct(s)) => s.clone(),
            _ => TarsStruct::default(),
        }
    }

    pub fn list(&self, tag: u8) -> &[TarsValue] {
        match self.get(tag) {
            Some(TarsValue::List(v)) => v,
            _ => &[],
        }
    }

    pub fn map(&self, tag: u8) -> &[(TarsValue, TarsValue)] {
        match self.get(tag) {
            Some(TarsValue::Map(v)) => v,
            _ => &[],
        }
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.pos + n > self.data.len() {
            bail!("tars: unexpected end of buffer");
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn head(&mut self) -> Result<(u8, u8)> {
        let b = self.take(1)?[0];
        let ty = b & 0x0F;
        let mut tag = b >> 4;
        if tag == 15 {
            tag = self.take(1)?[0];
        }
        Ok((tag, ty))
    }

    fn read_fields(&mut self, until_end: bool) -> Result<TarsStruct> {
        let mut out = BTreeMap::new();
        while self.pos < self.data.len() {
            let (tag, ty) = self.head()?;
            if ty == STRUCT_END {
                return Ok(TarsStruct(out));
            }
            let v = self.value(ty)?;
            out.insert(tag, v);
        }
        if until_end {
            bail!("tars: struct not terminated");
        }
        Ok(TarsStruct(out))
    }

    fn read_int_field(&mut self) -> Result<i64> {
        let (_, ty) = self.head()?;
        match self.value(ty)? {
            TarsValue::Int(v) => Ok(v),
            other => Err(anyhow!("tars: expected int, got {other:?}")),
        }
    }

    fn value(&mut self, ty: u8) -> Result<TarsValue> {
        Ok(match ty {
            INT1 => TarsValue::Int(self.take(1)?[0] as i8 as i64),
            INT2 => TarsValue::Int(i16::from_be_bytes(self.take(2)?.try_into()?) as i64),
            INT4 => TarsValue::Int(i32::from_be_bytes(self.take(4)?.try_into()?) as i64),
            INT8 => TarsValue::Int(i64::from_be_bytes(self.take(8)?.try_into()?)),
            FLOAT => TarsValue::Float(f32::from_be_bytes(self.take(4)?.try_into()?) as f64),
            DOUBLE => TarsValue::Float(f64::from_be_bytes(self.take(8)?.try_into()?)),
            STRING1 => {
                let n = self.take(1)?[0] as usize;
                TarsValue::Str(String::from_utf8_lossy(self.take(n)?).into_owned())
            }
            STRING4 => {
                let n = i32::from_be_bytes(self.take(4)?.try_into()?).max(0) as usize;
                TarsValue::Str(String::from_utf8_lossy(self.take(n)?).into_owned())
            }
            MAP => {
                let n = self.read_int_field()?.max(0) as usize;
                let mut v = Vec::with_capacity(n.min(1024));
                for _ in 0..n {
                    let (_, kt) = self.head()?;
                    let k = self.value(kt)?;
                    let (_, vt) = self.head()?;
                    let val = self.value(vt)?;
                    v.push((k, val));
                }
                TarsValue::Map(v)
            }
            LIST => {
                let n = self.read_int_field()?.max(0) as usize;
                let mut v = Vec::with_capacity(n.min(1024));
                for _ in 0..n {
                    let (_, t) = self.head()?;
                    v.push(self.value(t)?);
                }
                TarsValue::List(v)
            }
            STRUCT_BEGIN => TarsValue::Struct(self.read_fields(true)?),
            ZERO => TarsValue::Int(0),
            SIMPLE_LIST => {
                let _elem_head = self.head()?;
                let n = self.read_int_field()?.max(0) as usize;
                TarsValue::Bytes(self.take(n)?.to_vec())
            }
            other => bail!("tars: unknown type {other}"),
        })
    }
}

// ---------------------------------------------------------------- TUP3 packets

/// Encode a TUP3 request: `{ "tReq": <struct written at tag 0> }` wrapped in a
/// RequestPacket with a 4-byte big-endian length prefix.
pub fn tup_encode(servant: &str, func: &str, req: impl FnOnce(&mut TarsWriter)) -> Vec<u8> {
    let mut req_w = TarsWriter::new();
    req_w.struct_with(0, req);
    let req_bytes = req_w.into_bytes();

    let mut buf_w = TarsWriter::new();
    buf_w.map_str_bytes(0, &[("tReq", &req_bytes)]);
    let s_buffer = buf_w.into_bytes();

    let mut pkt = TarsWriter::new();
    pkt.int(1, 3) // iVersion = TUP3
        .int(2, 0) // cPacketType
        .int(3, 0) // iMessageType
        .int(4, 0) // iRequestId
        .string(5, servant)
        .string(6, func)
        .bytes(7, &s_buffer)
        .int(8, 0) // iTimeout
        .map_str_str(9, &[])
        .map_str_str(10, &[]);
    let body = pkt.into_bytes();

    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&((body.len() + 4) as i32).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

/// Decode a TUP3 response and return the `tRsp` struct. Fails on a non-zero
/// result code.
pub fn tup_decode(data: &[u8]) -> Result<TarsStruct> {
    if data.len() < 4 {
        bail!("tup: response too short");
    }
    let pkt = TarsStruct::decode(&data[4..])?;
    let s_buffer = pkt.bytes(7);
    let m = TarsStruct::decode(s_buffer)?;
    let mut code = 0i64;
    let mut rsp = None;
    for (k, v) in m.map(0) {
        let (TarsValue::Str(key), TarsValue::Bytes(val)) = (k, v) else {
            continue;
        };
        let inner = TarsStruct::decode(val)?;
        match key.as_str() {
            "" => code = inner.int(0),
            "tRsp" => rsp = Some(inner.strukt(0)),
            _ => {}
        }
    }
    if code != 0 {
        bail!("tup: server returned code {code}");
    }
    rsp.ok_or_else(|| anyhow!("tup: response has no tRsp"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_struct() {
        let mut w = TarsWriter::new();
        w.int(0, 7)
            .string(1, "hello")
            .int(2, 300)
            .int(3, 1 << 40)
            .bytes(4, &[1, 2, 3])
            .struct_with(5, |w| {
                w.string(2, "nick");
            });
        let s = TarsStruct::decode(&w.into_bytes()).unwrap();
        assert_eq!(s.int(0), 7);
        assert_eq!(s.string(1), "hello");
        assert_eq!(s.int(2), 300);
        assert_eq!(s.int(3), 1 << 40);
        assert_eq!(s.bytes(4), &[1, 2, 3]);
        assert_eq!(s.strukt(5).string(2), "nick");
    }

    #[test]
    fn huya_heartbeat_is_valid_tars() {
        use base64::Engine;
        let hb = base64::engine::general_purpose::STANDARD
            .decode("ABQdAAwsNgBM")
            .unwrap();
        let s = TarsStruct::decode(&hb).unwrap();
        assert_eq!(s.int(0), 20);
    }
}
