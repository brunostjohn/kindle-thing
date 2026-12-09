use super::{BVM, IonValue};
use anyhow::{Result, bail};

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

pub(super) fn skip_value_or_nop(data: &[u8], pos: &mut usize) -> Result<bool> {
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

pub(super) fn decode_value_or_nop(data: &[u8], pos: &mut usize) -> Result<Option<IonValue>> {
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

pub(super) fn read_len(data: &[u8], pos: &mut usize, l: u8) -> Result<usize> {
    if l == 0x0E {
        Ok(read_varuint(data, pos)? as usize)
    } else {
        Ok(l as usize)
    }
}

pub(super) fn checked_end(data: &[u8], pos: usize, len: usize) -> Result<usize> {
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
