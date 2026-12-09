mod decoder;
mod encoder;
mod symtab;
mod symtab_view;
#[cfg(test)]
mod tests;

pub use decoder::{decode_doc, decode_single, read_varuint};
pub use encoder::{IonEncoder, encode_doc, encode_value, write_varuint};
pub use symtab::SymbolTable;
pub use symtab_view::IonSymtabView;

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
