use super::{
    BVM, IonValue, SID_IMPORTS, SID_ION_SYMBOL_TABLE, SID_MAX_ID, SID_NAME, SID_SYMBOLS,
    SYSTEM_MAX_ID, YJ_SYMBOLS_MAX_ID,
    decoder::{checked_end, decode_value_or_nop, read_len, read_varuint, skip_value_or_nop},
};
use anyhow::{Result, bail};

/// Zero-allocation view over a Binary Ion 1.0 `$ion_symbol_table` document for
/// direct lookup of 1–2 symbol names without decoding all symbols into a `HashMap`.
pub struct IonSymtabView<'a> {
    local_start: u32,
    syms_slice: &'a [u8],
}

impl<'a> IonSymtabView<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self> {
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

    pub fn lookup(&self, target: &str) -> Option<u32> {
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
