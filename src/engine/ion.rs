use anyhow::{Result, bail};
use std::collections::HashMap;

pub const BVM: [u8; 4] = [0xE0, 0x01, 0x00, 0xEA];

// Ion 1.0 System Symbol IDs (1..=9)
pub const SID_ION_SYMBOL_TABLE: u32 = 3;
pub const SID_NAME: u32 = 4;
pub const SID_VERSION: u32 = 5;
pub const SID_IMPORTS: u32 = 6;
pub const SID_SYMBOLS: u32 = 7;
pub const SID_MAX_ID: u32 = 8;

/// System symbols occupy 1..=9; YJ_symbols v10 occupies 10..=859 (850 symbols).
pub const SYSTEM_MAX_ID: u32 = 9;
pub const YJ_SYMBOLS_VERSION: i128 = 10;
pub const YJ_SYMBOLS_MAX_ID: u32 = 859;

#[derive(Clone, Debug, PartialEq)]
pub enum IonValue {
    Null(u8),
    Bool(bool),
    Int(i128),
    Float(f64),
    Decimal { coeff: i128, exp: i32 },
    Timestamp(Vec<u8>),
    Symbol(u32),
    String(String),
    Clob(Vec<u8>),
    Blob(Vec<u8>),
    List(Vec<IonValue>),
    SExp(Vec<IonValue>),
    Struct(Vec<(u32, IonValue)>),
    Annotated(Vec<u32>, Box<IonValue>),
}

impl IonValue {
    pub fn dec_int(v: i128) -> Self {
        Self::Decimal { coeff: v, exp: 0 }
    }

    pub fn dec_from_f64(v: f64) -> Self {
        if !v.is_finite() || v == 0.0 {
            return Self::Decimal { coeff: 0, exp: 0 };
        }
        // Round to 6 decimal places (matches KFX style decimal precision) and strip trailing zeros.
        // Fast zero-allocation integer path for normal magnitudes; fallback for extreme floats.
        if v.abs() < 1e15 {
            let scaled = (v * 1_000_000.0).round() as i128;
            if scaled == 0 {
                return Self::Decimal { coeff: 0, exp: 0 };
            }
            let mut coeff = scaled;
            let mut exp = -6i32;
            while exp < 0 && coeff % 10 == 0 {
                coeff /= 10;
                exp += 1;
            }
            return Self::Decimal { coeff, exp };
        }
        let rounded = format!("{v:.6}");
        let negative = rounded.starts_with('-');
        let s = rounded.trim_start_matches('-');
        let (int_part, frac_part) = s.split_once('.').unwrap_or((s, ""));
        let frac_trimmed = frac_part.trim_end_matches('0');
        let digits = format!("{int_part}{frac_trimmed}");
        let mut coeff: i128 = digits.parse().unwrap_or(0);
        let mut exp: i32 = -(frac_trimmed.len() as i32);
        if coeff == 0 {
            return Self::Decimal { coeff: 0, exp: 0 };
        }
        while exp < 0 && coeff % 10 == 0 {
            coeff /= 10;
            exp += 1;
        }
        if negative {
            coeff = -coeff;
        }
        Self::Decimal { coeff, exp }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(v) => i64::try_from(*v).ok(),
            Self::Decimal { coeff, exp } if *exp >= 0 => {
                let mut val = *coeff;
                for _ in 0..*exp {
                    val = val.checked_mul(10)?;
                }
                i64::try_from(val).ok()
            }
            Self::Decimal { coeff, exp } if *exp < 0 => {
                let divisor = 10i128.checked_pow((-*exp) as u32)?;
                if coeff % divisor == 0 {
                    i64::try_from(coeff / divisor).ok()
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub fn as_symbol(&self) -> Option<u32> {
        match self {
            Self::Symbol(s) => Some(*s),
            _ => None,
        }
    }

    pub fn as_struct(&self) -> Option<&[(u32, IonValue)]> {
        match self {
            Self::Struct(fields) => Some(fields),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[IonValue]> {
        match self {
            Self::List(items) => Some(items),
            _ => None,
        }
    }

    pub fn field(&self, sid: u32) -> Option<&IonValue> {
        self.as_struct()?
            .iter()
            .find(|(k, _)| *k == sid)
            .map(|(_, v)| v)
    }
}

#[derive(Clone, Debug)]
pub struct SymbolTable {
    pub yj_max_id: u32,
    pub local_symbols: Vec<String>,
    local_index: HashMap<String, u32>,
}

impl Default for SymbolTable {
    fn default() -> Self {
        Self::new()
    }
}

impl SymbolTable {
    pub fn new() -> Self {
        Self {
            yj_max_id: YJ_SYMBOLS_MAX_ID,
            local_symbols: Vec::new(),
            local_index: HashMap::new(),
        }
    }

    pub fn local_start(&self) -> u32 {
        self.yj_max_id + 1
    }

    pub fn max_id(&self) -> u32 {
        self.yj_max_id + self.local_symbols.len() as u32
    }

    pub fn intern(&mut self, name: &str) -> u32 {
        if let Some(&idx) = self.local_index.get(name) {
            return self.local_start() + idx;
        }
        let idx = self.local_symbols.len() as u32;
        let owned = name.to_owned();
        self.local_index.insert(owned.clone(), idx);
        self.local_symbols.push(owned);
        self.local_start() + idx
    }

    pub fn lookup(&self, name: &str) -> Option<u32> {
        self.local_index
            .get(name)
            .map(|&idx| self.local_start() + idx)
    }

    /// Encode as a KFX `$ion_symbol_table` annotated Ion binary document.
    pub fn to_ion(&self) -> IonValue {
        let import_struct = IonValue::Struct(vec![
            (SID_NAME, IonValue::String("YJ_symbols".into())),
            (SID_VERSION, IonValue::Int(YJ_SYMBOLS_VERSION)),
            (SID_MAX_ID, IonValue::Int(self.yj_max_id as i128)),
        ]);
        let mut fields = vec![
            (SID_MAX_ID, IonValue::Int(self.max_id() as i128)),
            (SID_IMPORTS, IonValue::List(vec![import_struct])),
        ];
        if !self.local_symbols.is_empty() {
            fields.push((
                SID_SYMBOLS,
                IonValue::List(
                    self.local_symbols
                        .iter()
                        .cloned()
                        .map(IonValue::String)
                        .collect(),
                ),
            ));
        }
        IonValue::Annotated(
            vec![SID_ION_SYMBOL_TABLE],
            Box::new(IonValue::Struct(fields)),
        )
    }

    /// Parse a KFX or KDF `$ion_symbol_table` value.
    ///
    /// Note: KFX `CONT` containers store `imports[0].max_id` including the 9 system
    /// symbols (e.g., 859 for 850 YJ symbols), whereas some KDF tables store the
    /// shared table's own symbol count (e.g., 850) or the combined max_id (859).
    /// We reconcile using top-level `max_id` and `symbols.len()` so local symbol IDs
    /// always align accurately.
    pub fn from_ion(val: &IonValue) -> Result<Self> {
        let inner = match val {
            IonValue::Annotated(annots, v) if annots.contains(&SID_ION_SYMBOL_TABLE) => v.as_ref(),
            IonValue::Struct(_) => val,
            _ => bail!("Expected $ion_symbol_table struct"),
        };
        let top_max_id = inner.field(SID_MAX_ID).and_then(IonValue::as_i64);
        let mut local_symbols = Vec::new();
        if let Some(IonValue::List(syms)) = inner.field(SID_SYMBOLS) {
            for s in syms {
                if let Some(text) = s.as_str() {
                    local_symbols.push(text.to_owned());
                } else {
                    local_symbols.push(String::new());
                }
            }
        }
        let mut import_max_id: Option<u32> = None;
        if let Some(IonValue::List(imports)) = inner.field(SID_IMPORTS) {
            for imp in imports {
                let name = imp.field(SID_NAME).and_then(IonValue::as_str);
                if name == Some("YJ_symbols")
                    && let Some(m) = imp.field(SID_MAX_ID).and_then(IonValue::as_i64)
                {
                    import_max_id = u32::try_from(m).ok();
                }
            }
        }
        let yj_max_id = match (top_max_id, import_max_id) {
            (Some(top), _) if top >= local_symbols.len() as i64 => {
                (top as u32).saturating_sub(local_symbols.len() as u32)
            }
            (_, Some(imp)) => {
                // If imp looks like pure shared-table count (<= 850) without system symbols,
                // add SYSTEM_MAX_ID; otherwise keep as combined max_id.
                if imp <= 850 { imp + SYSTEM_MAX_ID } else { imp }
            }
            _ => YJ_SYMBOLS_MAX_ID,
        };
        let mut local_index = HashMap::with_capacity(local_symbols.len());
        for (idx, sym) in local_symbols.iter().enumerate() {
            local_index.entry(sym.clone()).or_insert(idx as u32);
        }
        Ok(Self {
            yj_max_id,
            local_symbols,
            local_index,
        })
    }
}

// ============================================================================
// Binary Ion 1.0 Encoder
// ============================================================================

const MAX_POOLED_SCRATCH_CAP: usize = 512 * 1024;

/// Reusable scratch buffer pool for Binary Ion encoding so encoding thousands of
/// nested KFX entities does ~O(depth) allocations total instead of millions.
#[derive(Default)]
pub struct IonEncoder {
    pool: Vec<Vec<u8>>,
}

impl IonEncoder {
    pub fn new() -> Self {
        Self {
            pool: Vec::with_capacity(16),
        }
    }

    #[inline]
    fn take_buf(&mut self) -> Vec<u8> {
        let mut buf = self.pool.pop().unwrap_or_default();
        buf.clear();
        buf
    }

    #[inline]
    fn return_buf(&mut self, mut buf: Vec<u8>) {
        if buf.capacity() <= MAX_POOLED_SCRATCH_CAP && self.pool.len() < 32 {
            buf.clear();
            self.pool.push(buf);
        }
    }

    pub fn encode_doc_into(&mut self, value: &IonValue, out: &mut Vec<u8>) {
        out.clear();
        out.extend_from_slice(&BVM);
        self.encode_value(value, out);
    }

    pub fn encode_value(&mut self, value: &IonValue, out: &mut Vec<u8>) {
        match value {
            IonValue::Null(type_code) => {
                out.push(((type_code & 0x0F) << 4) | 0x0F);
            }
            IonValue::Bool(b) => {
                out.push(if *b { 0x11 } else { 0x10 });
            }
            IonValue::Int(v) => {
                if *v == 0 {
                    out.push(0x20);
                } else if *v > 0 {
                    let (buf, start) = encode_uint_be_stack(*v as u128);
                    let bytes = &buf[start..];
                    write_typed_len(0x2, bytes.len(), out);
                    out.extend_from_slice(bytes);
                } else {
                    let (buf, start) = encode_uint_be_stack(v.unsigned_abs());
                    let bytes = &buf[start..];
                    write_typed_len(0x3, bytes.len(), out);
                    out.extend_from_slice(bytes);
                }
            }
            IonValue::Float(v) => {
                if *v == 0.0 && v.is_sign_positive() {
                    out.push(0x40);
                } else {
                    out.push(0x48);
                    out.extend_from_slice(&v.to_bits().to_be_bytes());
                }
            }
            IonValue::Decimal { coeff, exp } => {
                if *coeff == 0 && *exp == 0 {
                    out.push(0x50);
                } else {
                    let mut payload = [0u8; 32];
                    let mut len = write_varint_stack(*exp as i64, &mut payload);
                    if *coeff != 0 {
                        len += write_signed_int_be_stack(*coeff, &mut payload[len..]);
                    }
                    write_typed_len(0x5, len, out);
                    out.extend_from_slice(&payload[..len]);
                }
            }
            IonValue::Timestamp(raw) => {
                write_typed_len(0x6, raw.len(), out);
                out.extend_from_slice(raw);
            }
            IonValue::Symbol(sid) => {
                if *sid == 0 {
                    out.push(0x70);
                } else {
                    let (buf, start) = encode_uint_be_stack(*sid as u128);
                    let bytes = &buf[start..];
                    write_typed_len(0x7, bytes.len(), out);
                    out.extend_from_slice(bytes);
                }
            }
            IonValue::String(s) => {
                let bytes = s.as_bytes();
                write_typed_len(0x8, bytes.len(), out);
                out.extend_from_slice(bytes);
            }
            IonValue::Clob(b) => {
                write_typed_len(0x9, b.len(), out);
                out.extend_from_slice(b);
            }
            IonValue::Blob(b) => {
                write_typed_len(0xA, b.len(), out);
                out.extend_from_slice(b);
            }
            IonValue::List(items) => {
                if items.is_empty() {
                    out.push(0xB0);
                    return;
                }
                let mut body = self.take_buf();
                for item in items {
                    self.encode_value(item, &mut body);
                }
                write_typed_len(0xB, body.len(), out);
                out.extend_from_slice(&body);
                self.return_buf(body);
            }
            IonValue::SExp(items) => {
                if items.is_empty() {
                    out.push(0xC0);
                    return;
                }
                let mut body = self.take_buf();
                for item in items {
                    self.encode_value(item, &mut body);
                }
                write_typed_len(0xC, body.len(), out);
                out.extend_from_slice(&body);
                self.return_buf(body);
            }
            IonValue::Struct(fields) => {
                if fields.is_empty() {
                    out.push(0xD0);
                } else {
                    let mut body = self.take_buf();
                    for (sid, val) in fields {
                        write_varuint(*sid as u64, &mut body);
                        self.encode_value(val, &mut body);
                    }
                    // Note: for struct (0xD), L==1 means sorted struct with VarUInt length,
                    // so a 1-byte unsorted struct must use L==14 (0xDE) + VarUInt length!
                    if body.len() >= 2 && body.len() <= 13 {
                        out.push(0xD0 | (body.len() as u8));
                    } else {
                        out.push(0xDE);
                        write_varuint(body.len() as u64, out);
                    }
                    out.extend_from_slice(&body);
                    self.return_buf(body);
                }
            }
            IonValue::Annotated(annots, inner) => {
                let mut body = self.take_buf();
                if annots.len() <= 3 {
                    let mut annot_stack = [0u8; 32];
                    let mut annot_len = 0usize;
                    for &sid in annots {
                        annot_len += write_varuint_stack(sid as u64, &mut annot_stack[annot_len..]);
                    }
                    write_varuint(annot_len as u64, &mut body);
                    body.extend_from_slice(&annot_stack[..annot_len]);
                } else {
                    let mut annot_bytes = self.take_buf();
                    for &sid in annots {
                        write_varuint(sid as u64, &mut annot_bytes);
                    }
                    write_varuint(annot_bytes.len() as u64, &mut body);
                    body.extend_from_slice(&annot_bytes);
                    self.return_buf(annot_bytes);
                }
                self.encode_value(inner, &mut body);
                write_typed_len(0xE, body.len(), out);
                out.extend_from_slice(&body);
                self.return_buf(body);
            }
        }
    }
}

pub fn encode_doc(value: &IonValue) -> Vec<u8> {
    let mut enc = IonEncoder::new();
    let mut out = Vec::with_capacity(64);
    enc.encode_doc_into(value, &mut out);
    out
}

#[allow(dead_code)]
pub fn encode_value(value: &IonValue, out: &mut Vec<u8>) {
    let mut enc = IonEncoder::new();
    enc.encode_value(value, out);
}

#[inline]
fn write_typed_len(type_code: u8, len: usize, out: &mut Vec<u8>) {
    if len <= 13 {
        out.push((type_code << 4) | (len as u8));
    } else {
        out.push((type_code << 4) | 0x0E);
        write_varuint(len as u64, out);
    }
}

#[inline]
fn write_varuint_stack(mut v: u64, dst: &mut [u8]) -> usize {
    let mut buf = [0u8; 10];
    let mut len = 0usize;
    loop {
        buf[len] = (v & 0x7F) as u8;
        len += 1;
        v >>= 7;
        if v == 0 {
            break;
        }
    }
    for i in 0..len {
        let mut b = buf[len - 1 - i];
        if i + 1 == len {
            b |= 0x80;
        }
        dst[i] = b;
    }
    len
}

#[inline]
pub fn write_varuint(v: u64, out: &mut Vec<u8>) {
    if v < 0x80 {
        out.push((v as u8) | 0x80);
        return;
    }
    let mut buf = [0u8; 10];
    let len = write_varuint_stack(v, &mut buf);
    out.extend_from_slice(&buf[..len]);
}

#[inline]
fn write_varint_stack(v: i64, dst: &mut [u8]) -> usize {
    let negative = v < 0;
    let mag = v.unsigned_abs();
    let mut chunks = [0u8; 10];
    let mut len = 0usize;
    let mut rem = mag;
    loop {
        chunks[len] = (rem & 0x7F) as u8;
        len += 1;
        rem >>= 7;
        if rem == 0 {
            break;
        }
    }
    // Top byte only has 6 value bits (bit 6 is sign, bit 7 is stop flag).
    if chunks[len - 1] & 0x40 != 0 {
        chunks[len] = 0;
        len += 1;
    }
    if negative {
        chunks[len - 1] |= 0x40;
    }
    chunks[0] |= 0x80;
    for i in 0..len {
        dst[i] = chunks[len - 1 - i];
    }
    len
}

#[inline]
fn encode_uint_be_stack(mut v: u128) -> ([u8; 16], usize) {
    let mut buf = [0u8; 16];
    let mut pos = 16usize;
    while v > 0 {
        pos -= 1;
        buf[pos] = (v & 0xFF) as u8;
        v >>= 8;
    }
    (buf, pos)
}

#[inline]
fn write_signed_int_be_stack(v: i128, dst: &mut [u8]) -> usize {
    let negative = v < 0;
    let (buf, start) = encode_uint_be_stack(v.unsigned_abs());
    let mag_len = 16 - start;
    if mag_len == 0 {
        return 0;
    }
    let mut out_len = 0usize;
    if buf[start] & 0x80 != 0 {
        dst[0] = if negative { 0x80 } else { 0x00 };
        out_len = 1;
        dst[1..1 + mag_len].copy_from_slice(&buf[start..]);
        out_len += mag_len;
    } else {
        dst[..mag_len].copy_from_slice(&buf[start..]);
        if negative {
            dst[0] |= 0x80;
        }
        out_len += mag_len;
    }
    out_len
}

// ============================================================================
// Binary Ion 1.0 Decoder
// ============================================================================

pub fn decode_doc(data: &[u8]) -> Result<Vec<IonValue>> {
    if data.len() < 4 || data[..4] != BVM {
        bail!("Missing Ion 1.0 binary version marker");
    }
    let mut pos = 4;
    let mut values = Vec::new();
    while pos < data.len() {
        if let Some(val) = decode_value_or_nop(data, &mut pos)? {
            values.push(val);
        }
    }
    Ok(values)
}

pub fn decode_single(data: &[u8]) -> Result<IonValue> {
    let mut vals = decode_doc(data)?;
    if vals.len() != 1 {
        bail!("Expected single Ion value, found {}", vals.len());
    }
    Ok(vals.remove(0))
}

fn decode_value_or_nop(data: &[u8], pos: &mut usize) -> Result<Option<IonValue>> {
    if *pos >= data.len() {
        bail!("Unexpected EOF in Ion stream");
    }
    let desc = data[*pos];
    *pos += 1;
    let t = desc >> 4;
    let l = desc & 0x0F;

    // Handle NOP padding (type 0x0 with L != 0xF)
    if t == 0x0 {
        if l == 0x0F {
            return Ok(Some(IonValue::Null(0)));
        }
        let pad_len = if l == 0x0E {
            read_varuint(data, pos)? as usize
        } else {
            l as usize
        };
        if *pos + pad_len > data.len() {
            bail!("Truncated Ion NOP pad");
        }
        *pos += pad_len;
        return Ok(None);
    }

    if l == 0x0F {
        return Ok(Some(IonValue::Null(t)));
    }

    match t {
        0x1 => match l {
            0 => Ok(Some(IonValue::Bool(false))),
            1 => Ok(Some(IonValue::Bool(true))),
            _ => bail!("Invalid Ion bool length nibble {l}"),
        },
        0x2 => {
            let len = read_len(data, pos, l)?;
            let val = read_uint_be(data, pos, len)?;
            Ok(Some(IonValue::Int(val as i128)))
        }
        0x3 => {
            let len = read_len(data, pos, l)?;
            let mag = read_uint_be(data, pos, len)?;
            Ok(Some(IonValue::Int(-(mag as i128))))
        }
        0x4 => match l {
            0 => Ok(Some(IonValue::Float(0.0))),
            4 => {
                let slice = read_slice(data, pos, 4)?;
                let bits = u32::from_be_bytes(slice.try_into().unwrap());
                Ok(Some(IonValue::Float(f32::from_bits(bits) as f64)))
            }
            8 => {
                let slice = read_slice(data, pos, 8)?;
                let bits = u64::from_be_bytes(slice.try_into().unwrap());
                Ok(Some(IonValue::Float(f64::from_bits(bits))))
            }
            _ => bail!("Invalid Ion float length {l}"),
        },
        0x5 => {
            let len = read_len(data, pos, l)?;
            if len == 0 {
                return Ok(Some(IonValue::Decimal { coeff: 0, exp: 0 }));
            }
            let end = checked_end(data, *pos, len)?;
            let exp = read_varint(data, pos)? as i32;
            let rem = end.saturating_sub(*pos);
            let coeff = if rem == 0 {
                0
            } else {
                read_signed_int_be(data, pos, rem)?
            };
            Ok(Some(IonValue::Decimal { coeff, exp }))
        }
        0x6 => {
            let len = read_len(data, pos, l)?;
            let raw = read_slice(data, pos, len)?.to_vec();
            Ok(Some(IonValue::Timestamp(raw)))
        }
        0x7 => {
            let len = read_len(data, pos, l)?;
            let sid = read_uint_be(data, pos, len)? as u32;
            Ok(Some(IonValue::Symbol(sid)))
        }
        0x8 => {
            let len = read_len(data, pos, l)?;
            let raw = read_slice(data, pos, len)?;
            let s = std::str::from_utf8(raw)?.to_owned();
            Ok(Some(IonValue::String(s)))
        }
        0x9 => {
            let len = read_len(data, pos, l)?;
            let raw = read_slice(data, pos, len)?.to_vec();
            Ok(Some(IonValue::Clob(raw)))
        }
        0xA => {
            let len = read_len(data, pos, l)?;
            let raw = read_slice(data, pos, len)?.to_vec();
            Ok(Some(IonValue::Blob(raw)))
        }
        0xB => {
            let len = read_len(data, pos, l)?;
            let end = checked_end(data, *pos, len)?;
            let mut items = Vec::new();
            while *pos < end {
                if let Some(v) = decode_value_or_nop(data, pos)? {
                    items.push(v);
                }
            }
            Ok(Some(IonValue::List(items)))
        }
        0xC => {
            let len = read_len(data, pos, l)?;
            let end = checked_end(data, *pos, len)?;
            let mut items = Vec::new();
            while *pos < end {
                if let Some(v) = decode_value_or_nop(data, pos)? {
                    items.push(v);
                }
            }
            Ok(Some(IonValue::SExp(items)))
        }
        0xD => {
            // In Ion 1.0 binary, L == 1 on struct means sorted struct with VarUInt length!
            let len = if l == 1 || l == 0x0E {
                read_varuint(data, pos)? as usize
            } else {
                l as usize
            };
            let end = checked_end(data, *pos, len)?;
            let mut fields = Vec::new();
            while *pos < end {
                let field_sid = read_varuint(data, pos)? as u32;
                let Some(val) = decode_value_or_nop(data, pos)? else {
                    continue;
                };
                fields.push((field_sid, val));
            }
            Ok(Some(IonValue::Struct(fields)))
        }
        0xE => {
            let total_len = read_len(data, pos, l)?;
            let end = checked_end(data, *pos, total_len)?;
            let annot_len = read_varuint(data, pos)? as usize;
            let annot_end = checked_end(data, *pos, annot_len)?;
            let mut annots = Vec::new();
            while *pos < annot_end {
                annots.push(read_varuint(data, pos)? as u32);
            }
            let Some(val) = decode_value_or_nop(data, pos)? else {
                bail!("Annotation wrapper contained NOP instead of value");
            };
            if *pos != end {
                bail!("Annotation wrapper trailing bytes");
            }
            Ok(Some(IonValue::Annotated(annots, Box::new(val))))
        }
        _ => bail!("Unknown Ion type nibble {t:#x}"),
    }
}

fn read_len(data: &[u8], pos: &mut usize, l: u8) -> Result<usize> {
    if l == 0x0E {
        Ok(read_varuint(data, pos)? as usize)
    } else {
        Ok(l as usize)
    }
}

fn checked_end(data: &[u8], pos: usize, len: usize) -> Result<usize> {
    let end = pos
        .checked_add(len)
        .ok_or_else(|| anyhow::anyhow!("Ion length overflow"))?;
    if end > data.len() {
        bail!(
            "Truncated Ion value (need {len} bytes at {pos}, total {})",
            data.len()
        );
    }
    Ok(end)
}

fn read_slice<'a>(data: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8]> {
    let end = checked_end(data, *pos, len)?;
    let slice = &data[*pos..end];
    *pos = end;
    Ok(slice)
}

pub fn read_varuint(data: &[u8], pos: &mut usize) -> Result<u64> {
    let mut val = 0u64;
    for _ in 0..10 {
        if *pos >= data.len() {
            bail!("Truncated VarUInt");
        }
        let b = data[*pos];
        *pos += 1;
        val = (val << 7) | (b & 0x7F) as u64;
        if b & 0x80 != 0 {
            return Ok(val);
        }
    }
    bail!("VarUInt overflow")
}

fn read_varint(data: &[u8], pos: &mut usize) -> Result<i64> {
    if *pos >= data.len() {
        bail!("Truncated VarInt");
    }
    let first = data[*pos];
    *pos += 1;
    let negative = first & 0x40 != 0;
    let mut mag = (first & 0x3F) as u64;
    if first & 0x80 == 0 {
        let mut done = false;
        for _ in 0..9 {
            if *pos >= data.len() {
                bail!("Truncated VarInt");
            }
            let b = data[*pos];
            *pos += 1;
            mag = (mag << 7) | (b & 0x7F) as u64;
            if b & 0x80 != 0 {
                done = true;
                break;
            }
        }
        if !done {
            bail!("VarInt overflow");
        }
    }
    let signed = mag as i64;
    Ok(if negative { -signed } else { signed })
}

fn read_uint_be(data: &[u8], pos: &mut usize, len: usize) -> Result<u128> {
    if len > 16 {
        bail!("UInt too large ({len} bytes)");
    }
    let slice = read_slice(data, pos, len)?;
    let mut val = 0u128;
    for &b in slice {
        val = (val << 8) | b as u128;
    }
    Ok(val)
}

fn read_signed_int_be(data: &[u8], pos: &mut usize, len: usize) -> Result<i128> {
    if len == 0 {
        return Ok(0);
    }
    if len > 16 {
        bail!("Signed Int too large ({len} bytes)");
    }
    let slice = read_slice(data, pos, len)?;
    let negative = slice[0] & 0x80 != 0;
    let mut mag = (slice[0] & 0x7F) as u128;
    for &b in &slice[1..] {
        mag = (mag << 8) | b as u128;
    }
    let signed = mag as i128;
    Ok(if negative { -signed } else { signed })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_ion_values_and_symbol_table() {
        let mut st = SymbolTable::new();
        let c0 = st.intern("c0");
        assert_eq!(c0, 860);
        let rsrc = st.intern("resource/rsrc0");
        assert_eq!(rsrc, 861);

        let val = IonValue::Annotated(
            vec![593],
            Box::new(IonValue::Struct(vec![
                (409, IonValue::String("CR!TEST".into())),
                (410, IonValue::Int(0)),
                (411, IonValue::Int(-42)),
                (16, IonValue::dec_int(16)),
                (42, IonValue::dec_from_f64(1.2000000476837158)),
                (
                    170,
                    IonValue::List(vec![IonValue::Symbol(c0), IonValue::Symbol(rsrc)]),
                ),
                (417, IonValue::Blob(vec![0xFF, 0xD8, 0xFF])),
                (560, IonValue::Bool(true)),
            ])),
        );
        let encoded = encode_doc(&val);
        let decoded = decode_single(&encoded).unwrap();
        assert_eq!(decoded, val);

        let st_bytes = encode_doc(&st.to_ion());
        let st_decoded = SymbolTable::from_ion(&decode_single(&st_bytes).unwrap()).unwrap();
        assert_eq!(st_decoded.yj_max_id, YJ_SYMBOLS_MAX_ID);
        assert_eq!(st_decoded.local_symbols, vec!["c0", "resource/rsrc0"]);
    }

    #[test]
    fn decodes_reference_kfx_container_info() {
        // Exact container_info bytes from tests/work/generated.kfx
        let bytes = hex::decode(
            "e00100eadec903998e9f43522138494d3444584a304f585539343648313343414f4e51355032504343039a20039b20039d2112039e220210039f22022203a0219c039c22100004d22202be04d32109"
        ).unwrap();
        let val = decode_single(&bytes).unwrap();
        assert_eq!(
            val.field(409).and_then(IonValue::as_str),
            Some("CR!8IM4DXJ0OXU946H13CAONQ5P2PCC")
        );
        assert_eq!(val.field(413).and_then(IonValue::as_i64), Some(18));
        assert_eq!(val.field(414).and_then(IonValue::as_i64), Some(528));
        assert_eq!(val.field(415).and_then(IonValue::as_i64), Some(546));
        assert_eq!(val.field(416).and_then(IonValue::as_i64), Some(156));
        assert_eq!(val.field(412).and_then(IonValue::as_i64), Some(4096));
        assert_eq!(val.field(594).and_then(IonValue::as_i64), Some(702));
        assert_eq!(val.field(595).and_then(IonValue::as_i64), Some(9));
        // Re-encoding should be byte-for-byte identical!
        assert_eq!(encode_doc(&val), bytes);
    }

    #[test]
    fn symbol_table_o1_index_encoder_reuse_and_decimal_edges() {
        let mut st = SymbolTable::new();
        for i in 0..500 {
            let name = format!("sym_{i}");
            let first = st.intern(&name);
            assert_eq!(st.intern(&name), first);
            assert_eq!(st.lookup(&name), Some(first));
        }
        assert_eq!(st.lookup("missing_sym"), None);

        // First-index semantics when decoding a symbol table containing duplicate names.
        let dup_ion = IonValue::Annotated(
            vec![3],
            Box::new(IonValue::Struct(vec![(
                7,
                IonValue::List(vec![
                    IonValue::String("dup".into()),
                    IonValue::String("other".into()),
                    IonValue::String("dup".into()),
                ]),
            )])),
        );
        let decoded_st = SymbolTable::from_ion(&dup_ion).unwrap();
        assert_eq!(decoded_st.lookup("dup"), Some(YJ_SYMBOLS_MAX_ID + 1));
        assert_eq!(decoded_st.lookup("other"), Some(YJ_SYMBOLS_MAX_ID + 2));

        // Decimal edge cases: integer, fractional, negative, tiny rounding to zero, large.
        assert_eq!(
            IonValue::dec_from_f64(0.0),
            IonValue::Decimal { exp: 0, coeff: 0 }
        );
        assert_eq!(
            IonValue::dec_from_f64(-0.0000001),
            IonValue::Decimal { exp: 0, coeff: 0 }
        );
        assert_eq!(
            IonValue::dec_from_f64(16.0),
            IonValue::Decimal { exp: 0, coeff: 16 }
        );
        assert_eq!(
            IonValue::dec_from_f64(-1.25),
            IonValue::Decimal {
                exp: -2,
                coeff: -125
            }
        );
        assert_eq!(
            IonValue::dec_from_f64(1.2000000476837158),
            IonValue::Decimal { exp: -1, coeff: 12 }
        );
        assert_eq!(
            IonValue::dec_from_f64(1e16),
            IonValue::Decimal {
                exp: 0,
                coeff: 10_000_000_000_000_000
            }
        );

        // Reusing a single IonEncoder across multiple docs produces identical bytes to encode_doc.
        let docs = vec![
            IonValue::Struct(vec![
                (409, IonValue::String("hello".into())),
                (410, IonValue::Int(-123456)),
                (411, IonValue::dec_from_f64(-2.75325)),
            ]),
            IonValue::Annotated(
                vec![593, 608],
                Box::new(IonValue::List(vec![
                    IonValue::Symbol(860),
                    IonValue::Bool(false),
                    IonValue::Blob(vec![1, 2, 3, 4]),
                ])),
            ),
            st.to_ion(),
        ];
        let mut enc = IonEncoder::new();
        let mut buf = Vec::new();
        for doc in &docs {
            enc.encode_doc_into(doc, &mut buf);
            assert_eq!(buf, encode_doc(doc));
            assert_eq!(decode_single(&buf).unwrap(), *doc);
        }
    }
}
