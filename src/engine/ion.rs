use anyhow::{Result, bail};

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

    pub fn as_struct_mut(&mut self) -> Option<&mut Vec<(u32, IonValue)>> {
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

    pub fn field_mut(&mut self, sid: u32) -> Option<&mut IonValue> {
        self.as_struct_mut()?
            .iter_mut()
            .find(|(k, _)| *k == sid)
            .map(|(_, v)| v)
    }

    pub fn set_field(&mut self, sid: u32, value: IonValue) {
        if let Some(fields) = self.as_struct_mut() {
            if let Some((_, slot)) = fields.iter_mut().find(|(k, _)| *k == sid) {
                *slot = value;
            } else {
                fields.push((sid, value));
            }
        }
    }

    pub fn remove_field(&mut self, sid: u32) -> Option<IonValue> {
        let fields = self.as_struct_mut()?;
        let idx = fields.iter().position(|(k, _)| *k == sid)?;
        Some(fields.remove(idx).1)
    }
}

#[derive(Clone, Debug)]
pub struct SymbolTable {
    pub yj_max_id: u32,
    pub local_symbols: Vec<String>,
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
        }
    }

    pub fn local_start(&self) -> u32 {
        self.yj_max_id + 1
    }

    pub fn max_id(&self) -> u32 {
        self.yj_max_id + self.local_symbols.len() as u32
    }

    pub fn intern(&mut self, name: &str) -> u32 {
        if let Some(idx) = self.local_symbols.iter().position(|s| s == name) {
            return self.local_start() + idx as u32;
        }
        let sid = self.local_start() + self.local_symbols.len() as u32;
        self.local_symbols.push(name.to_owned());
        sid
    }

    pub fn lookup(&self, name: &str) -> Option<u32> {
        self.local_symbols
            .iter()
            .position(|s| s == name)
            .map(|idx| self.local_start() + idx as u32)
    }

    pub fn local_name(&self, sid: u32) -> Option<&str> {
        let idx = sid.checked_sub(self.local_start())? as usize;
        self.local_symbols.get(idx).map(String::as_str)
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
        IonValue::Annotated(vec![SID_ION_SYMBOL_TABLE], Box::new(IonValue::Struct(fields)))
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
                if name == Some("YJ_symbols") {
                    if let Some(m) = imp.field(SID_MAX_ID).and_then(IonValue::as_i64) {
                        import_max_id = u32::try_from(m).ok();
                    }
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
                if imp <= 850 {
                    imp + SYSTEM_MAX_ID
                } else {
                    imp
                }
            }
            _ => YJ_SYMBOLS_MAX_ID,
        };
        Ok(Self {
            yj_max_id,
            local_symbols,
        })
    }
}

// ============================================================================
// Binary Ion 1.0 Encoder
// ============================================================================

pub fn encode_doc(value: &IonValue) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&BVM);
    encode_value(value, &mut out);
    out
}

pub fn encode_value(value: &IonValue, out: &mut Vec<u8>) {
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
                let bytes = encode_uint_be(*v as u128);
                write_typed_len(0x2, bytes.len(), out);
                out.extend_from_slice(&bytes);
            } else {
                let mag = v.unsigned_abs();
                let bytes = encode_uint_be(mag);
                write_typed_len(0x3, bytes.len(), out);
                out.extend_from_slice(&bytes);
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
                let mut payload = Vec::with_capacity(16);
                write_varint(*exp as i64, &mut payload);
                if *coeff != 0 {
                    write_signed_int_be(*coeff, &mut payload);
                }
                write_typed_len(0x5, payload.len(), out);
                out.extend_from_slice(&payload);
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
                let bytes = encode_uint_be(*sid as u128);
                write_typed_len(0x7, bytes.len(), out);
                out.extend_from_slice(&bytes);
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
            let mut body = Vec::new();
            for item in items {
                encode_value(item, &mut body);
            }
            write_typed_len(0xB, body.len(), out);
            out.extend_from_slice(&body);
        }
        IonValue::SExp(items) => {
            let mut body = Vec::new();
            for item in items {
                encode_value(item, &mut body);
            }
            write_typed_len(0xC, body.len(), out);
            out.extend_from_slice(&body);
        }
        IonValue::Struct(fields) => {
            if fields.is_empty() {
                out.push(0xD0);
            } else {
                let mut body = Vec::new();
                for (sid, val) in fields {
                    write_varuint(*sid as u64, &mut body);
                    encode_value(val, &mut body);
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
            }
        }
        IonValue::Annotated(annots, inner) => {
            let mut annot_bytes = Vec::new();
            for sid in annots {
                write_varuint(*sid as u64, &mut annot_bytes);
            }
            let mut body = Vec::new();
            write_varuint(annot_bytes.len() as u64, &mut body);
            body.extend_from_slice(&annot_bytes);
            encode_value(inner, &mut body);
            write_typed_len(0xE, body.len(), out);
            out.extend_from_slice(&body);
        }
    }
}

fn write_typed_len(type_code: u8, len: usize, out: &mut Vec<u8>) {
    if len <= 13 {
        out.push((type_code << 4) | (len as u8));
    } else {
        out.push((type_code << 4) | 0x0E);
        write_varuint(len as u64, out);
    }
}

pub fn write_varuint(mut v: u64, out: &mut Vec<u8>) {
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
    for i in (0..len).rev() {
        let mut b = buf[i];
        if i == 0 {
            b |= 0x80;
        }
        out.push(b);
    }
}

fn write_varint(v: i64, out: &mut Vec<u8>) {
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
    for i in (0..len).rev() {
        out.push(chunks[i]);
    }
}

fn encode_uint_be(mut v: u128) -> Vec<u8> {
    if v == 0 {
        return Vec::new();
    }
    let mut buf = Vec::with_capacity(16);
    while v > 0 {
        buf.push((v & 0xFF) as u8);
        v >>= 8;
    }
    buf.reverse();
    buf
}

fn write_signed_int_be(v: i128, out: &mut Vec<u8>) {
    let negative = v < 0;
    let mut bytes = encode_uint_be(v.unsigned_abs());
    if bytes.is_empty() {
        return;
    }
    if bytes[0] & 0x80 != 0 {
        bytes.insert(0, 0);
    }
    if negative {
        bytes[0] |= 0x80;
    }
    out.extend_from_slice(&bytes);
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
        bail!("Truncated Ion value (need {len} bytes at {pos}, total {})", data.len());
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
                (170, IonValue::List(vec![IonValue::Symbol(c0), IonValue::Symbol(rsrc)])),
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
}
