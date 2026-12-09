use super::{BVM, IonValue};

/// Single-buffer reverse-order Binary Ion 1.0 encoder.
///
/// Writes values backward from the end of `buf` via `cursor`, growing at the front
/// by doubling only when `cursor < needed`. Container lengths are known in-place
/// without recursive scratch buffers or `O(depth)` memcpys.
#[derive(Default)]
pub struct IonEncoder {
    buf: Vec<u8>,
    cursor: usize,
}

impl IonEncoder {
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            cursor: 0,
        }
    }

    pub fn with_capacity(cap: usize) -> Self {
        let len = cap.max(256).checked_next_power_of_two().unwrap_or(cap);
        Self {
            buf: vec![0u8; len],
            cursor: len,
        }
    }

    #[inline]
    pub(super) fn reset(&mut self) {
        self.cursor = self.buf.len();
    }

    #[inline]
    pub(super) fn written_len(&self) -> usize {
        self.buf.len() - self.cursor
    }

    #[inline]
    pub(super) fn as_slice(&self) -> &[u8] {
        &self.buf[self.cursor..]
    }

    #[inline]
    fn ensure(&mut self, needed: usize) {
        if self.cursor < needed {
            self.grow(needed);
        }
    }

    #[cold]
    #[inline(never)]
    fn grow(&mut self, needed: usize) {
        let written = self.written_len();
        let min_len = written
            .checked_add(needed)
            .expect("IonEncoder buffer size overflow");
        let new_len = self
            .buf
            .len()
            .saturating_mul(2)
            .max(min_len)
            .max(256)
            .checked_next_power_of_two()
            .unwrap_or(min_len);
        let old_len = self.buf.len();
        let new_cursor = new_len - written;
        self.buf.resize(new_len, 0);
        if written > 0 {
            self.buf.copy_within(self.cursor..old_len, new_cursor);
        }
        self.cursor = new_cursor;
    }

    #[inline]
    fn prepend_byte(&mut self, b: u8) {
        self.ensure(1);
        self.cursor -= 1;
        self.buf[self.cursor] = b;
    }

    #[inline]
    pub(super) fn prepend_slice(&mut self, bytes: &[u8]) {
        let n = bytes.len();
        if n == 0 {
            return;
        }
        self.ensure(n);
        self.cursor -= n;
        self.buf[self.cursor..self.cursor + n].copy_from_slice(bytes);
    }

    #[inline]
    pub(super) fn prepend_varuint(&mut self, mut v: u64) {
        if v < 0x80 {
            self.ensure(1);
            self.cursor -= 1;
            self.buf[self.cursor] = (v as u8) | 0x80;
        } else if v < 0x4000 {
            self.ensure(2);
            self.cursor -= 2;
            self.buf[self.cursor] = (v >> 7) as u8;
            self.buf[self.cursor + 1] = ((v & 0x7F) as u8) | 0x80;
        } else {
            self.ensure(10);
            self.cursor -= 1;
            self.buf[self.cursor] = ((v & 0x7F) as u8) | 0x80;
            v >>= 7;
            while v > 0 {
                self.cursor -= 1;
                self.buf[self.cursor] = (v & 0x7F) as u8;
                v >>= 7;
            }
        }
    }

    #[inline]
    fn prepend_varint(&mut self, v: i64) {
        let negative = v < 0;
        let mut rem = v.unsigned_abs();
        if rem < 0x40 {
            let sign = if negative { 0x40 } else { 0 };
            self.prepend_byte(0x80 | sign | (rem as u8));
            return;
        }
        self.ensure(10);
        self.cursor -= 1;
        self.buf[self.cursor] = ((rem & 0x7F) as u8) | 0x80;
        rem >>= 7;
        while rem >= 0x40 {
            self.cursor -= 1;
            self.buf[self.cursor] = (rem & 0x7F) as u8;
            rem >>= 7;
        }
        let sign = if negative { 0x40 } else { 0 };
        self.cursor -= 1;
        self.buf[self.cursor] = sign | (rem as u8);
    }

    #[inline]
    pub(super) fn prepend_typed_len(&mut self, type_code: u8, len: usize) {
        if len <= 13 {
            self.prepend_byte((type_code << 4) | (len as u8));
        } else {
            self.prepend_varuint(len as u64);
            self.prepend_byte((type_code << 4) | 0x0E);
        }
    }

    #[inline]
    pub(super) fn prepend_struct_header(&mut self, len: usize) {
        // Note: for struct (0xD), L==1 means sorted struct with VarUInt length,
        // so a 1-byte unsorted struct must use L==14 (0xDE) + VarUInt length!
        if len == 0 {
            self.prepend_byte(0xD0);
        } else if (2..=13).contains(&len) {
            self.prepend_byte(0xD0 | (len as u8));
        } else {
            self.prepend_varuint(len as u64);
            self.prepend_byte(0xDE);
        }
    }

    #[inline]
    pub(super) fn prepend_u64_int(&mut self, v: u64) {
        if v == 0 {
            self.prepend_byte(0x20);
        } else {
            let bytes = v.to_be_bytes();
            let start = (v.leading_zeros() / 8) as usize;
            let slice = &bytes[start..];
            self.prepend_slice(slice);
            self.prepend_byte(0x20 | (slice.len() as u8));
        }
    }

    #[inline]
    pub(super) fn prepend_str(&mut self, s: &str) {
        let bytes = s.as_bytes();
        self.prepend_slice(bytes);
        self.prepend_typed_len(0x8, bytes.len());
    }

    #[inline]
    fn prepend_signed_int_be(&mut self, v: i128) {
        if v == 0 {
            return;
        }
        let negative = v < 0;
        let mag = v.unsigned_abs();
        if mag <= u64::MAX as u128 {
            let m = mag as u64;
            let bytes = m.to_be_bytes();
            let start = (m.leading_zeros() / 8) as usize;
            let slice = &bytes[start..];
            self.prepend_slice(slice);
            if slice[0] & 0x80 != 0 {
                self.prepend_byte(if negative { 0x80 } else { 0x00 });
            } else if negative {
                self.buf[self.cursor] |= 0x80;
            }
        } else {
            let bytes = mag.to_be_bytes();
            let start = (mag.leading_zeros() / 8) as usize;
            let slice = &bytes[start..];
            self.prepend_slice(slice);
            if slice[0] & 0x80 != 0 {
                self.prepend_byte(if negative { 0x80 } else { 0x00 });
            } else if negative {
                self.buf[self.cursor] |= 0x80;
            }
        }
    }

    #[inline]
    fn prepend_annotated(&mut self, annots: &[u32], inner: &IonValue) {
        let end = self.written_len();
        self.prepend_value(inner);
        let annot_end = self.written_len();
        for &sid in annots.iter().rev() {
            self.prepend_varuint(sid as u64);
        }
        let annot_len = self.written_len() - annot_end;
        self.prepend_varuint(annot_len as u64);
        let total_len = self.written_len() - end;
        self.prepend_typed_len(0xE, total_len);
    }

    fn prepend_value(&mut self, value: &IonValue) {
        match value {
            IonValue::Null(type_code) => {
                self.prepend_byte(((type_code & 0x0F) << 4) | 0x0F);
            }
            IonValue::Bool(b) => {
                self.prepend_byte(if *b { 0x11 } else { 0x10 });
            }
            IonValue::Int(v) => {
                let v = *v;
                if v == 0 {
                    self.prepend_byte(0x20);
                } else if (1..=255).contains(&v) {
                    self.ensure(2);
                    self.cursor -= 2;
                    self.buf[self.cursor] = 0x21;
                    self.buf[self.cursor + 1] = v as u8;
                } else if (256..=65535).contains(&v) {
                    self.ensure(3);
                    self.cursor -= 3;
                    self.buf[self.cursor] = 0x22;
                    self.buf[self.cursor + 1] = (v >> 8) as u8;
                    self.buf[self.cursor + 2] = v as u8;
                } else {
                    let (type_code, mag) = if v > 0 {
                        (0x2u8, v as u128)
                    } else {
                        (0x3u8, v.unsigned_abs())
                    };
                    if mag <= u64::MAX as u128 {
                        let m = mag as u64;
                        let bytes = m.to_be_bytes();
                        let start = (m.leading_zeros() / 8) as usize;
                        let slice = &bytes[start..];
                        self.prepend_slice(slice);
                        self.prepend_byte((type_code << 4) | (slice.len() as u8));
                    } else {
                        let bytes = mag.to_be_bytes();
                        let start = (mag.leading_zeros() / 8) as usize;
                        let slice = &bytes[start..];
                        self.prepend_slice(slice);
                        self.prepend_typed_len(type_code, slice.len());
                    }
                }
            }
            IonValue::Float(v) => {
                if *v == 0.0 && v.is_sign_positive() {
                    self.prepend_byte(0x40);
                } else {
                    self.prepend_slice(&v.to_bits().to_be_bytes());
                    self.prepend_byte(0x48);
                }
            }
            IonValue::Decimal { coeff, exp } => {
                if *coeff == 0 && *exp == 0 {
                    self.prepend_byte(0x50);
                } else {
                    let end = self.written_len();
                    if *coeff != 0 {
                        self.prepend_signed_int_be(*coeff);
                    }
                    self.prepend_varint(*exp as i64);
                    let len = self.written_len() - end;
                    self.prepend_typed_len(0x5, len);
                }
            }
            IonValue::Timestamp(raw) => {
                self.prepend_slice(raw);
                self.prepend_typed_len(0x6, raw.len());
            }
            IonValue::Symbol(sid) => {
                let s = *sid;
                if s == 0 {
                    self.prepend_byte(0x70);
                } else if s <= 0xFF {
                    self.ensure(2);
                    self.cursor -= 2;
                    self.buf[self.cursor] = 0x71;
                    self.buf[self.cursor + 1] = s as u8;
                } else if s <= 0xFFFF {
                    self.ensure(3);
                    self.cursor -= 3;
                    self.buf[self.cursor] = 0x72;
                    self.buf[self.cursor + 1] = (s >> 8) as u8;
                    self.buf[self.cursor + 2] = s as u8;
                } else {
                    let bytes = s.to_be_bytes();
                    let start = (s.leading_zeros() / 8) as usize;
                    let slice = &bytes[start..];
                    self.prepend_slice(slice);
                    self.prepend_byte(0x70 | (slice.len() as u8));
                }
            }
            IonValue::String(s) => {
                self.prepend_str(s);
            }
            IonValue::Clob(b) => {
                self.prepend_slice(b);
                self.prepend_typed_len(0x9, b.len());
            }
            IonValue::Blob(b) => {
                self.prepend_slice(b);
                self.prepend_typed_len(0xA, b.len());
            }
            IonValue::List(items) => {
                if items.is_empty() {
                    self.prepend_byte(0xB0);
                    return;
                }
                let end = self.written_len();
                for item in items.iter().rev() {
                    self.prepend_value(item);
                }
                let len = self.written_len() - end;
                self.prepend_typed_len(0xB, len);
            }
            IonValue::SExp(items) => {
                if items.is_empty() {
                    self.prepend_byte(0xC0);
                    return;
                }
                let end = self.written_len();
                for item in items.iter().rev() {
                    self.prepend_value(item);
                }
                let len = self.written_len() - end;
                self.prepend_typed_len(0xC, len);
            }
            IonValue::Struct(fields) => {
                if fields.is_empty() {
                    self.prepend_byte(0xD0);
                    return;
                }
                let end = self.written_len();
                for (sid, val) in fields.iter().rev() {
                    self.prepend_value(val);
                    self.prepend_varuint(*sid as u64);
                }
                let len = self.written_len() - end;
                self.prepend_struct_header(len);
            }
            IonValue::Annotated(annots, inner) => {
                self.prepend_annotated(annots, inner);
            }
        }
    }

    /// Encode a top-level Binary Ion 1.0 document (with BVM) and return a slice into the internal buffer.
    pub fn encode_doc_slice(&mut self, val: &IonValue) -> &[u8] {
        self.reset();
        self.prepend_value(val);
        self.prepend_slice(&BVM);
        self.as_slice()
    }

    pub fn encode_doc(&mut self, val: &IonValue) -> Vec<u8> {
        self.encode_doc_slice(val).to_vec()
    }

    pub fn encode_doc_into(&mut self, val: &IonValue, out: &mut Vec<u8>) {
        let slice = self.encode_doc_slice(val);
        out.clear();
        out.extend_from_slice(slice);
    }

    pub fn encode_annotated_doc_into(&mut self, annots: &[u32], val: &IonValue, out: &mut Vec<u8>) {
        self.reset();
        self.prepend_annotated(annots, val);
        self.prepend_slice(&BVM);
        out.clear();
        out.extend_from_slice(self.as_slice());
    }

    pub fn encode_value(&mut self, value: &IonValue, out: &mut Vec<u8>) {
        self.reset();
        self.prepend_value(value);
        out.extend_from_slice(self.as_slice());
    }
}

pub fn encode_doc(value: &IonValue) -> Vec<u8> {
    let mut enc = IonEncoder::new();
    enc.encode_doc(value)
}

pub fn encode_value(value: &IonValue, out: &mut Vec<u8>) {
    let mut enc = IonEncoder::new();
    enc.encode_value(value, out);
}

#[inline]
pub fn write_varuint(v: u64, out: &mut Vec<u8>) {
    if v < 0x80 {
        out.push((v as u8) | 0x80);
    } else if v < 0x4000 {
        out.extend_from_slice(&[(v >> 7) as u8, ((v & 0x7F) as u8) | 0x80]);
    } else {
        let mut buf = [0u8; 10];
        let mut len = 0usize;
        let mut rem = v;
        loop {
            buf[len] = (rem & 0x7F) as u8;
            len += 1;
            rem >>= 7;
            if rem == 0 {
                break;
            }
        }
        buf[0] |= 0x80;
        for &b in buf[..len].iter().rev() {
            out.push(b);
        }
    }
}
