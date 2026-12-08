use anyhow::{Result, bail};
use rustc_hash::FxHashMap;
use std::sync::Arc;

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
        // Fast i64 path avoids software i128 division (__divti3/__modti3) for normal magnitudes.
        let abs_v = v.abs();
        if abs_v < 9e12 {
            let scaled = (v * 1_000_000.0).round() as i64;
            if scaled == 0 {
                return Self::Decimal { coeff: 0, exp: 0 };
            }
            let mut coeff = scaled;
            let mut exp = -6i32;
            while exp < 0 && coeff % 10 == 0 {
                coeff /= 10;
                exp += 1;
            }
            return Self::Decimal {
                coeff: coeff as i128,
                exp,
            };
        }
        if abs_v < 1e15 {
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
            Self::Annotated(_, inner) => inner.as_str(),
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
            Self::Annotated(_, inner) => inner.as_i64(),
            _ => None,
        }
    }

    pub fn as_symbol(&self) -> Option<u32> {
        match self {
            Self::Symbol(s) => Some(*s),
            Self::Annotated(_, inner) => inner.as_symbol(),
            _ => None,
        }
    }

    pub fn as_struct(&self) -> Option<&[(u32, IonValue)]> {
        match self {
            Self::Struct(fields) => Some(fields),
            Self::Annotated(_, inner) => inner.as_struct(),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[IonValue]> {
        match self {
            Self::List(items) => Some(items),
            Self::Annotated(_, inner) => inner.as_list(),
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
    pub local_symbols: Vec<Arc<str>>,
    local_index: FxHashMap<Arc<str>, u32>,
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
            local_index: FxHashMap::default(),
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
        let shared: Arc<str> = Arc::from(name);
        self.local_index.insert(Arc::clone(&shared), idx);
        self.local_symbols.push(shared);
        self.local_start() + idx
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn lookup(&self, name: &str) -> Option<u32> {
        self.local_index
            .get(name)
            .map(|&idx| self.local_start() + idx)
    }

    /// Encode as a KFX `$ion_symbol_table` annotated Ion AST value.
    #[allow(dead_code)]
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
                        .map(|s| IonValue::String(s.to_string()))
                        .collect(),
                ),
            ));
        }
        IonValue::Annotated(
            vec![SID_ION_SYMBOL_TABLE],
            Box::new(IonValue::Struct(fields)),
        )
    }

    /// Encode directly into a KFX `$ion_symbol_table` Binary Ion 1.0 document
    /// without building an intermediate `IonValue` AST or cloning symbol strings.
    pub fn encode_ion_into(&self, enc: &mut IonEncoder, out: &mut Vec<u8>) {
        enc.reset();
        let annot_body_end = enc.written_len();

        // Outer struct fields in reverse order:
        //   [optional] (SID_SYMBOLS, List(local_symbols))
        //   (SID_IMPORTS, List([import_struct]))
        //   (SID_MAX_ID, Int(self.max_id()))
        let struct_end = enc.written_len();

        if !self.local_symbols.is_empty() {
            let syms_end = enc.written_len();
            for sym in self.local_symbols.iter().rev() {
                enc.prepend_str(sym);
            }
            let syms_len = enc.written_len() - syms_end;
            enc.prepend_typed_len(0xB, syms_len);
            enc.prepend_varuint(SID_SYMBOLS as u64);
        }

        // (SID_IMPORTS, List([Struct([(SID_NAME, "YJ_symbols"), (SID_VERSION, 10), (SID_MAX_ID, yj_max_id)])]))
        {
            let imports_list_end = enc.written_len();
            {
                let imp_end = enc.written_len();
                enc.prepend_u64_int(self.yj_max_id as u64);
                enc.prepend_varuint(SID_MAX_ID as u64);
                enc.prepend_u64_int(YJ_SYMBOLS_VERSION as u64);
                enc.prepend_varuint(SID_VERSION as u64);
                enc.prepend_str("YJ_symbols");
                enc.prepend_varuint(SID_NAME as u64);

                let imp_len = enc.written_len() - imp_end;
                enc.prepend_struct_header(imp_len);
            }
            let imports_list_len = enc.written_len() - imports_list_end;
            enc.prepend_typed_len(0xB, imports_list_len);
            enc.prepend_varuint(SID_IMPORTS as u64);
        }

        // (SID_MAX_ID, Int(self.max_id()))
        enc.prepend_u64_int(self.max_id() as u64);
        enc.prepend_varuint(SID_MAX_ID as u64);

        let struct_len = enc.written_len() - struct_end;
        enc.prepend_struct_header(struct_len);

        // Annotation wrapper: [SID_ION_SYMBOL_TABLE]
        let annot_end = enc.written_len();
        enc.prepend_varuint(SID_ION_SYMBOL_TABLE as u64);
        let annot_len = enc.written_len() - annot_end;
        enc.prepend_varuint(annot_len as u64);
        let total_len = enc.written_len() - annot_body_end;
        enc.prepend_typed_len(0xE, total_len);

        enc.prepend_slice(&BVM);

        out.clear();
        out.extend_from_slice(enc.as_slice());
    }

    /// Encode directly as a KFX `$ion_symbol_table` Binary Ion 1.0 document.
    pub fn encode_ion_doc(&self, enc: &mut IonEncoder) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_ion_into(enc, &mut out);
        out
    }

    /// Parse a KFX or KDF `$ion_symbol_table` value.
    ///
    /// Note: KFX `CONT` containers store `imports[0].max_id` including the 9 system
    /// symbols (e.g., 859 for 850 YJ symbols), whereas some KDF tables store the
    /// shared table's own symbol count (e.g., 850) or the combined max_id (859).
    /// We reconcile using top-level `max_id` and `symbols.len()` so local symbol IDs
    /// always align accurately.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn from_ion(val: &IonValue) -> Result<Self> {
        let inner = match val {
            IonValue::Annotated(annots, v) if annots.contains(&SID_ION_SYMBOL_TABLE) => v.as_ref(),
            IonValue::Struct(_) => val,
            _ => bail!("Expected $ion_symbol_table struct"),
        };
        let top_max_id = inner.field(SID_MAX_ID).and_then(IonValue::as_i64);
        let mut local_symbols: Vec<Arc<str>> = Vec::new();
        if let Some(IonValue::List(syms)) = inner.field(SID_SYMBOLS) {
            local_symbols.reserve(syms.len());
            for s in syms {
                if let Some(text) = s.as_str() {
                    local_symbols.push(Arc::from(text));
                } else {
                    local_symbols.push(Arc::from(""));
                }
            }
        }
        let mut import_max_id: Option<u32> = None;
        let mut import_sum: u32 = 0;
        let mut import_count: usize = 0;
        if let Some(imports) = inner.field(SID_IMPORTS).and_then(IonValue::as_list) {
            for imp in imports {
                if let Some(m) = imp
                    .field(SID_MAX_ID)
                    .and_then(IonValue::as_i64)
                    .and_then(|v| u32::try_from(v).ok())
                {
                    import_count += 1;
                    import_sum = import_sum.saturating_add(m);
                    let name = imp.field(SID_NAME).and_then(IonValue::as_str);
                    if name == Some("YJ_symbols") {
                        import_max_id = Some(m);
                    }
                }
            }
        }
        let yj_max_id = match (top_max_id, import_max_id) {
            (Some(top), _) if top >= local_symbols.len() as i64 => {
                (top as u32).saturating_sub(local_symbols.len() as u32)
            }
            (_, Some(imp)) if import_count == 1 => {
                // If imp looks like pure shared-table count (<= 850) without system symbols,
                // add SYSTEM_MAX_ID; otherwise keep as combined max_id.
                if imp <= 850 { imp + SYSTEM_MAX_ID } else { imp }
            }
            _ if import_count > 0 => {
                if import_sum <= 850 {
                    import_sum + SYSTEM_MAX_ID
                } else {
                    import_sum
                }
            }
            _ => YJ_SYMBOLS_MAX_ID,
        };
        let mut local_index =
            FxHashMap::with_capacity_and_hasher(local_symbols.len(), Default::default());
        for (idx, sym) in local_symbols.iter().enumerate() {
            local_index.entry(Arc::clone(sym)).or_insert(idx as u32);
        }
        Ok(Self {
            yj_max_id,
            local_symbols,
            local_index,
        })
    }
}

// ============================================================================
// Binary Ion 1.0 Reverse Single-Buffer Encoder
// ============================================================================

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
    fn reset(&mut self) {
        self.cursor = self.buf.len();
    }

    #[inline]
    fn written_len(&self) -> usize {
        self.buf.len() - self.cursor
    }

    #[inline]
    fn as_slice(&self) -> &[u8] {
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
    fn prepend_slice(&mut self, bytes: &[u8]) {
        let n = bytes.len();
        if n == 0 {
            return;
        }
        self.ensure(n);
        self.cursor -= n;
        self.buf[self.cursor..self.cursor + n].copy_from_slice(bytes);
    }

    #[inline]
    fn prepend_varuint(&mut self, mut v: u64) {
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
    fn prepend_typed_len(&mut self, type_code: u8, len: usize) {
        if len <= 13 {
            self.prepend_byte((type_code << 4) | (len as u8));
        } else {
            self.prepend_varuint(len as u64);
            self.prepend_byte((type_code << 4) | 0x0E);
        }
    }

    #[inline]
    fn prepend_struct_header(&mut self, len: usize) {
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
    fn prepend_u64_int(&mut self, v: u64) {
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
    fn prepend_str(&mut self, s: &str) {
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

    #[allow(dead_code)]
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

    #[allow(dead_code)]
    pub fn encode_value(&mut self, value: &IonValue, out: &mut Vec<u8>) {
        self.reset();
        self.prepend_value(value);
        out.extend_from_slice(self.as_slice());
    }
}

#[allow(dead_code)]
pub fn encode_doc(value: &IonValue) -> Vec<u8> {
    let mut enc = IonEncoder::new();
    enc.encode_doc(value)
}

#[allow(dead_code)]
pub fn encode_value(value: &IonValue, out: &mut Vec<u8>) {
    let mut enc = IonEncoder::new();
    enc.encode_value(value, out);
}

#[allow(dead_code)]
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

// ============================================================================
// Binary Ion 1.0 Decoder
// ============================================================================

#[allow(dead_code)]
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
    if data.len() < 4 || data[..4] != BVM {
        bail!("Missing Ion 1.0 binary version marker");
    }
    let mut pos = 4;
    let mut found: Option<IonValue> = None;
    while pos < data.len() {
        if let Some(val) = decode_value_or_nop(data, &mut pos)? {
            if found.is_some() {
                bail!("Expected single Ion value, found multiple");
            }
            found = Some(val);
        }
    }
    found.ok_or_else(|| anyhow::anyhow!("Expected single Ion value, found 0"))
}

/// Zero-allocation view over a Binary Ion 1.0 `$ion_symbol_table` document for
/// direct lookup of 1–2 symbol names without decoding all symbols into a `HashMap`.
pub(crate) struct IonSymtabView<'a> {
    local_start: u32,
    syms_slice: &'a [u8],
}

impl<'a> IonSymtabView<'a> {
    pub(crate) fn parse(data: &'a [u8]) -> Result<Self> {
        if data.len() < 4 || data[..4] != BVM {
            bail!("Missing Ion 1.0 binary version marker");
        }
        let mut pos = 4usize;

        let struct_slice = loop {
            if pos >= data.len() {
                bail!("Expected $ion_symbol_table struct");
            }
            let desc = data[pos];
            pos += 1;
            let t = desc >> 4;
            let l = desc & 0x0F;
            if t == 0x0 && l != 0x0F {
                let pad_len = read_len(data, &mut pos, l)?;
                pos = checked_end(data, pos, pad_len)?;
                continue;
            }
            if t == 0xE && l != 0x0F {
                let total_len = read_len(data, &mut pos, l)?;
                let end = checked_end(data, pos, total_len)?;
                let annot_len = read_varuint(data, &mut pos)? as usize;
                let annot_end = checked_end(data, pos, annot_len)?;
                let mut has_symtab_annot = false;
                while pos < annot_end {
                    if read_varuint(data, &mut pos)? as u32 == SID_ION_SYMBOL_TABLE {
                        has_symtab_annot = true;
                    }
                }
                if !has_symtab_annot {
                    bail!("Expected $ion_symbol_table struct");
                }
                if pos >= end {
                    bail!("Unexpected EOF in Ion annotation wrapper");
                }
                let inner_desc = data[pos];
                pos += 1;
                let it = inner_desc >> 4;
                let il = inner_desc & 0x0F;
                if it != 0xD || il == 0x0F {
                    bail!("Expected $ion_symbol_table struct");
                }
                let slen = if il == 1 || il == 0x0E {
                    read_varuint(data, &mut pos)? as usize
                } else {
                    il as usize
                };
                let send = checked_end(data, pos, slen)?;
                if send != end {
                    bail!("Annotation wrapper trailing bytes");
                }
                let slice = &data[pos..send];
                pos = send;
                break slice;
            } else if t == 0xD && l != 0x0F {
                let slen = if l == 1 || l == 0x0E {
                    read_varuint(data, &mut pos)? as usize
                } else {
                    l as usize
                };
                let send = checked_end(data, pos, slen)?;
                let slice = &data[pos..send];
                pos = send;
                break slice;
            } else {
                bail!("Expected $ion_symbol_table struct");
            }
        };

        while pos < data.len() {
            if skip_value_or_nop(data, &mut pos)? {
                bail!("Expected single Ion value, found multiple");
            }
        }

        let mut seen_max_id = false;
        let mut seen_imports = false;
        let mut seen_symbols = false;
        let mut top_max_id: Option<i64> = None;
        let mut import_max_id: Option<u32> = None;
        let mut import_sum: u32 = 0;
        let mut import_count: usize = 0;
        let mut syms_slice: &'a [u8] = &[];
        let mut sym_count: usize = 0;

        let mut spos = 0usize;
        while spos < struct_slice.len() {
            let field_sid = read_varuint(struct_slice, &mut spos)? as u32;
            if spos >= struct_slice.len() {
                bail!("Unexpected EOF in Ion struct");
            }
            let desc = struct_slice[spos];
            let t = desc >> 4;
            let l = desc & 0x0F;
            if t == 0x0 && l != 0x0F {
                spos += 1;
                let pad_len = read_len(struct_slice, &mut spos, l)?;
                spos = checked_end(struct_slice, spos, pad_len)?;
                continue;
            }
            match field_sid {
                SID_MAX_ID if !seen_max_id => {
                    seen_max_id = true;
                    if let Some(val) = decode_value_or_nop(struct_slice, &mut spos)? {
                        top_max_id = val.as_i64();
                    }
                }
                SID_IMPORTS if !seen_imports => {
                    seen_imports = true;
                    if let Some(val) = decode_value_or_nop(struct_slice, &mut spos)?
                        && let Some(imports) = val.as_list()
                    {
                        for imp in imports {
                            if let Some(m) = imp
                                .field(SID_MAX_ID)
                                .and_then(IonValue::as_i64)
                                .and_then(|v| u32::try_from(v).ok())
                            {
                                import_count += 1;
                                import_sum = import_sum.saturating_add(m);
                                let name = imp.field(SID_NAME).and_then(IonValue::as_str);
                                if name == Some("YJ_symbols") {
                                    import_max_id = Some(m);
                                }
                            }
                        }
                    }
                }
                SID_SYMBOLS if !seen_symbols => {
                    seen_symbols = true;
                    if t == 0xB && l != 0x0F {
                        spos += 1;
                        let list_len = read_len(struct_slice, &mut spos, l)?;
                        let list_end = checked_end(struct_slice, spos, list_len)?;
                        syms_slice = &struct_slice[spos..list_end];
                        spos = list_end;

                        let mut lpos = 0usize;
                        while lpos < syms_slice.len() {
                            if skip_value_or_nop(syms_slice, &mut lpos)? {
                                sym_count += 1;
                            }
                        }
                    } else {
                        skip_value_or_nop(struct_slice, &mut spos)?;
                    }
                }
                _ => {
                    skip_value_or_nop(struct_slice, &mut spos)?;
                }
            }
        }

        let yj_max_id = match (top_max_id, import_max_id) {
            (Some(top), _) if top >= sym_count as i64 => {
                (top as u32).saturating_sub(sym_count as u32)
            }
            (_, Some(imp)) if import_count == 1 => {
                if imp <= 850 {
                    imp + SYSTEM_MAX_ID
                } else {
                    imp
                }
            }
            _ if import_count > 0 => {
                if import_sum <= 850 {
                    import_sum + SYSTEM_MAX_ID
                } else {
                    import_sum
                }
            }
            _ => YJ_SYMBOLS_MAX_ID,
        };
        Ok(Self {
            local_start: yj_max_id + 1,
            syms_slice,
        })
    }

    pub(crate) fn lookup(&self, target: &str) -> Option<u32> {
        let target_bytes = target.as_bytes();
        let mut pos = 0usize;
        let mut idx = 0u32;
        while pos < self.syms_slice.len() {
            let desc = self.syms_slice[pos];
            pos += 1;
            let t = desc >> 4;
            let l = desc & 0x0F;
            if t == 0x0 && l != 0x0F {
                let pad_len = read_len(self.syms_slice, &mut pos, l).ok()?;
                pos = checked_end(self.syms_slice, pos, pad_len).ok()?;
                continue;
            }
            if t == 0x8 && l != 0x0F {
                let len = read_len(self.syms_slice, &mut pos, l).ok()?;
                let end = checked_end(self.syms_slice, pos, len).ok()?;
                if &self.syms_slice[pos..end] == target_bytes {
                    return Some(self.local_start + idx);
                }
                pos = end;
            } else {
                if l != 0x0F {
                    pos -= 1;
                    skip_value_or_nop(self.syms_slice, &mut pos).ok()?;
                }
                if target_bytes.is_empty() {
                    return Some(self.local_start + idx);
                }
            }
            idx += 1;
        }
        None
    }
}

fn skip_value_or_nop(data: &[u8], pos: &mut usize) -> Result<bool> {
    if *pos >= data.len() {
        bail!("Unexpected EOF in Ion stream");
    }
    let desc = data[*pos];
    *pos += 1;
    let t = desc >> 4;
    let l = desc & 0x0F;

    if t == 0x0 {
        if l == 0x0F {
            return Ok(true);
        }
        let pad_len = read_len(data, pos, l)?;
        *pos = checked_end(data, *pos, pad_len)?;
        return Ok(false);
    }

    if l == 0x0F {
        return Ok(true);
    }

    match t {
        0x1 => match l {
            0 | 1 => Ok(true),
            _ => bail!("Invalid Ion bool length nibble {l}"),
        },
        0x4 => match l {
            0 => Ok(true),
            4 => {
                *pos = checked_end(data, *pos, 4)?;
                Ok(true)
            }
            8 => {
                *pos = checked_end(data, *pos, 8)?;
                Ok(true)
            }
            _ => bail!("Invalid Ion float length {l}"),
        },
        0xD => {
            let len = if l == 1 || l == 0x0E {
                read_varuint(data, pos)? as usize
            } else {
                l as usize
            };
            *pos = checked_end(data, *pos, len)?;
            Ok(true)
        }
        0x2 | 0x3 | 0x5 | 0x6 | 0x7 | 0x8 | 0x9 | 0xA | 0xB | 0xC | 0xE => {
            let len = read_len(data, pos, l)?;
            *pos = checked_end(data, *pos, len)?;
            Ok(true)
        }
        _ => bail!("Unknown Ion type nibble {t:#x}"),
    }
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
        let pad_end = checked_end(data, *pos, pad_len)?;
        *pos = pad_end;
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
            let signed = i128::try_from(val).map_err(|_| anyhow::anyhow!("Ion Int overflow"))?;
            Ok(Some(IonValue::Int(signed)))
        }
        0x3 => {
            let len = read_len(data, pos, l)?;
            let mag = read_uint_be(data, pos, len)?;
            let signed = if mag == (i128::MAX as u128) + 1 {
                i128::MIN
            } else {
                let pos_val =
                    i128::try_from(mag).map_err(|_| anyhow::anyhow!("Ion NegInt overflow"))?;
                -pos_val
            };
            Ok(Some(IonValue::Int(signed)))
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
    let p = *pos;
    if p >= data.len() {
        bail!("Truncated VarUInt");
    }
    let b0 = data[p];
    if b0 & 0x80 != 0 {
        *pos = p + 1;
        return Ok((b0 & 0x7F) as u64);
    }
    if p + 1 < data.len() {
        let b1 = data[p + 1];
        if b1 & 0x80 != 0 {
            *pos = p + 2;
            return Ok((((b0 & 0x7F) as u64) << 7) | (b1 & 0x7F) as u64);
        }
    }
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
    if negative {
        if mag == (i64::MAX as u64) + 1 {
            Ok(i64::MIN)
        } else {
            let signed = i64::try_from(mag).map_err(|_| anyhow::anyhow!("VarInt overflow"))?;
            Ok(-signed)
        }
    } else {
        i64::try_from(mag).map_err(|_| anyhow::anyhow!("VarInt overflow"))
    }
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
    Ok(if negative {
        signed.wrapping_neg()
    } else {
        signed
    })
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
        let decoded_names: Vec<&str> = st_decoded.local_symbols.iter().map(AsRef::as_ref).collect();
        assert_eq!(decoded_names, vec!["c0", "resource/rsrc0"]);
        let mut enc = IonEncoder::new();
        assert_eq!(st.encode_ion_doc(&mut enc), st_bytes);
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

    #[test]
    fn reverse_encoder_empty_nested_primitives_and_large_documents() {
        let mut enc = IonEncoder::new();

        // 1. Empty containers & zero-length values + exact Binary Ion 1.0 byte checks
        assert_eq!(
            enc.encode_doc(&IonValue::Null(0)),
            [0xE0, 0x01, 0x00, 0xEA, 0x0F]
        );
        assert_eq!(
            enc.encode_doc(&IonValue::Null(8)),
            [0xE0, 0x01, 0x00, 0xEA, 0x8F]
        );
        assert_eq!(
            enc.encode_doc(&IonValue::Bool(false)),
            [0xE0, 0x01, 0x00, 0xEA, 0x10]
        );
        assert_eq!(
            enc.encode_doc(&IonValue::Bool(true)),
            [0xE0, 0x01, 0x00, 0xEA, 0x11]
        );
        assert_eq!(
            enc.encode_doc(&IonValue::Int(0)),
            [0xE0, 0x01, 0x00, 0xEA, 0x20]
        );
        assert_eq!(
            enc.encode_doc(&IonValue::Float(0.0)),
            [0xE0, 0x01, 0x00, 0xEA, 0x40]
        );
        assert_eq!(
            enc.encode_doc(&IonValue::Decimal { coeff: 0, exp: 0 }),
            [0xE0, 0x01, 0x00, 0xEA, 0x50]
        );
        assert_eq!(
            enc.encode_doc(&IonValue::Symbol(0)),
            [0xE0, 0x01, 0x00, 0xEA, 0x70]
        );
        assert_eq!(
            enc.encode_doc(&IonValue::String(String::new())),
            [0xE0, 0x01, 0x00, 0xEA, 0x80]
        );
        assert_eq!(
            enc.encode_doc(&IonValue::Clob(Vec::new())),
            [0xE0, 0x01, 0x00, 0xEA, 0x90]
        );
        assert_eq!(
            enc.encode_doc(&IonValue::Blob(Vec::new())),
            [0xE0, 0x01, 0x00, 0xEA, 0xA0]
        );
        assert_eq!(
            enc.encode_doc(&IonValue::List(Vec::new())),
            [0xE0, 0x01, 0x00, 0xEA, 0xB0]
        );
        assert_eq!(
            enc.encode_doc(&IonValue::SExp(Vec::new())),
            [0xE0, 0x01, 0x00, 0xEA, 0xC0]
        );
        assert_eq!(
            enc.encode_doc(&IonValue::Struct(Vec::new())),
            [0xE0, 0x01, 0x00, 0xEA, 0xD0]
        );

        // Format capabilities empty list annotated with $593 must be exact 9 bytes
        let mut fc_buf = Vec::new();
        enc.encode_annotated_doc_into(&[593], &IonValue::List(Vec::new()), &mut fc_buf);
        assert_eq!(
            fc_buf,
            [0xE0, 0x01, 0x00, 0xEA, 0xE4, 0x82, 0x04, 0xD1, 0xB0]
        );
        assert_eq!(
            fc_buf,
            encode_doc(&IonValue::Annotated(
                vec![593],
                Box::new(IonValue::List(Vec::new()))
            ))
        );

        // 2. Boundary primitive round-trips (ints, decimals, floats, symbols, varuints, lengths 13/14)
        let edge_values = vec![
            IonValue::Int(1),
            IonValue::Int(-1),
            IonValue::Int(127),
            IonValue::Int(128),
            IonValue::Int(-128),
            IonValue::Int(255),
            IonValue::Int(256),
            IonValue::Int(i64::MAX as i128),
            IonValue::Int(i64::MIN as i128),
            IonValue::Int(u64::MAX as i128),
            IonValue::Int((u64::MAX as i128) + 1),
            IonValue::Int(i128::MAX),
            IonValue::Int(i128::MIN),
            IonValue::Float(-0.0),
            IonValue::Float(std::f64::consts::PI),
            IonValue::Float(-1e-100),
            IonValue::Decimal { coeff: 0, exp: -2 },
            IonValue::Decimal { coeff: 127, exp: 0 },
            IonValue::Decimal {
                coeff: -127,
                exp: -63,
            },
            IonValue::Decimal {
                coeff: 128,
                exp: 63,
            },
            IonValue::Decimal {
                coeff: -128,
                exp: 64,
            },
            IonValue::Decimal {
                coeff: 32768,
                exp: -64,
            },
            IonValue::Decimal {
                coeff: -32768,
                exp: -8192,
            },
            IonValue::Decimal {
                coeff: 1_000_000_000_000_000_000_000i128,
                exp: 8192,
            },
            IonValue::Decimal {
                coeff: -1_000_000_000_000_000_000_000i128,
                exp: -100_000,
            },
            IonValue::dec_from_f64(8.9e12),
            IonValue::dec_from_f64(-8.9e12),
            IonValue::dec_from_f64(5e13),
            IonValue::dec_from_f64(-5e13),
            IonValue::Symbol(0),
            IonValue::Symbol(1),
            IonValue::Symbol(127),
            IonValue::Symbol(128),
            IonValue::Symbol(16383),
            IonValue::Symbol(16384),
            IonValue::Symbol(0x00FF_FFFF),
            IonValue::Symbol(u32::MAX),
            IonValue::String("a".repeat(13)),
            IonValue::String("b".repeat(14)),
            IonValue::Clob(b"clob-14-bytes!".to_vec()),
            IonValue::Blob(vec![0xAB; 13]),
            IonValue::Blob(vec![0xCD; 14]),
            IonValue::Timestamp(vec![0xC0, 0x0F, 0xE8, 0x81, 0x81]),
            IonValue::SExp(vec![
                IonValue::Symbol(10),
                IonValue::Int(42),
                IonValue::Bool(true),
            ]),
            IonValue::Annotated(
                vec![3, 127, 128, 16383, 16384],
                Box::new(IonValue::Struct(vec![
                    (1, IonValue::Null(0)),
                    (127, IonValue::Bool(true)),
                    (128, IonValue::Int(999)),
                    (16383, IonValue::String("mid".into())),
                    (16384, IonValue::List(vec![IonValue::Struct(Vec::new())])),
                ])),
            ),
        ];

        let mut buf = Vec::new();
        for val in &edge_values {
            enc.encode_doc_into(val, &mut buf);
            let decoded = decode_single(&buf).unwrap();
            match (val, &decoded) {
                (IonValue::Float(a), IonValue::Float(b)) => {
                    assert_eq!(a.to_bits(), b.to_bits());
                }
                _ => assert_eq!(&decoded, val),
            }
        }

        // 3. VarUInt boundary check (1-byte, 2-byte fast path, multi-byte)
        for v in [
            0u64,
            1,
            127,
            128,
            593,
            16383,
            16384,
            1_000_000,
            u32::MAX as u64,
            u64::MAX,
        ] {
            let mut tmp = Vec::new();
            write_varuint(v, &mut tmp);
            let mut pos = 0;
            assert_eq!(read_varuint(&tmp, &mut pos).unwrap(), v);
            assert_eq!(pos, tmp.len());
        }

        // 4. Deeply nested + large (>512 KiB) document testing repeated front-growth & reuse
        let large_items: Vec<IonValue> = (0..6000u32)
            .map(|i| {
                IonValue::Annotated(
                    vec![393, 593 + (i % 7)],
                    Box::new(IonValue::Struct(vec![
                        (155, IonValue::Int(1000 + i as i128)),
                        (174, IonValue::Symbol(860 + i)),
                        (
                            244,
                            IonValue::String(format!(
                                "chapter-entry-{i:04}-payload-text-padding-0123456789abcdef"
                            )),
                        ),
                        (42, IonValue::dec_from_f64((i as f64) * 0.125 - 10.5)),
                        (
                            146,
                            IonValue::List(vec![IonValue::Struct(vec![
                                (143, IonValue::Int(i as i128)),
                                (417, IonValue::Blob(vec![(i & 0xFF) as u8; 48])),
                            ])]),
                        ),
                    ])),
                )
            })
            .collect();
        let large_doc = IonValue::Struct(vec![
            (491, IonValue::List(large_items)),
            (590, IonValue::Blob(vec![0x5A; 600 * 1024])),
        ]);
        let large_bytes = enc.encode_doc(&large_doc);
        assert!(
            large_bytes.len() > 1_000_000,
            "expected >1 MiB encoded Ion doc, got {} bytes",
            large_bytes.len()
        );
        assert_eq!(decode_single(&large_bytes).unwrap(), large_doc);

        // Reuse the same encoder immediately on a tiny doc to verify clean cursor reset
        let tiny = IonValue::Struct(vec![(410, IonValue::Int(0)), (411, IonValue::Int(0))]);
        let tiny_bytes = enc.encode_doc(&tiny);
        assert_eq!(decode_single(&tiny_bytes).unwrap(), tiny);
        assert_eq!(tiny_bytes, encode_doc(&tiny));
    }

    #[test]
    fn symbol_table_direct_encode_and_zero_alloc_view_match_full_decode() {
        let mut enc = IonEncoder::new();

        // Empty symbol table
        let empty = SymbolTable::new();
        let empty_direct = empty.encode_ion_doc(&mut enc);
        let empty_ast = encode_doc(&empty.to_ion());
        assert_eq!(empty_direct, empty_ast);
        let empty_view = IonSymtabView::parse(&empty_direct).unwrap();
        assert_eq!(empty_view.lookup("anything"), None);

        // Large symbol table (>1500 symbols crossing 2-byte and 3-byte boundaries)
        let mut st = SymbolTable::new();
        for i in 0..1600 {
            st.intern(&format!("resource/rsrc{i}"));
        }
        let direct = st.encode_ion_doc(&mut enc);
        let ast = encode_doc(&st.to_ion());
        assert_eq!(direct, ast);

        let full = SymbolTable::from_ion(&decode_single(&direct).unwrap()).unwrap();
        let view = IonSymtabView::parse(&direct).unwrap();
        for name in [
            "resource/rsrc0",
            "resource/rsrc1",
            "resource/rsrc799",
            "resource/rsrc1599",
            "missing",
        ] {
            assert_eq!(view.lookup(name), full.lookup(name));
        }

        // Duplicate symbols & KDF import_max_id <= 850 reconciliation
        let kdf_st = IonValue::Annotated(
            vec![SID_ION_SYMBOL_TABLE],
            Box::new(IonValue::Struct(vec![
                (
                    SID_IMPORTS,
                    IonValue::List(vec![IonValue::Struct(vec![
                        (SID_NAME, IonValue::String("YJ_symbols".into())),
                        (SID_VERSION, IonValue::Int(10)),
                        (SID_MAX_ID, IonValue::Int(850)),
                    ])]),
                ),
                (
                    SID_SYMBOLS,
                    IonValue::List(vec![
                        IonValue::String("dup".into()),
                        IonValue::Null(8),
                        IonValue::String("cover".into()),
                        IonValue::String("dup".into()),
                    ]),
                ),
            ])),
        );
        let kdf_bytes = enc.encode_doc(&kdf_st);
        let kdf_full = SymbolTable::from_ion(&decode_single(&kdf_bytes).unwrap()).unwrap();
        let kdf_view = IonSymtabView::parse(&kdf_bytes).unwrap();
        for name in ["dup", "cover", "", "missing"] {
            assert_eq!(kdf_view.lookup(name), kdf_full.lookup(name));
        }
    }
}
