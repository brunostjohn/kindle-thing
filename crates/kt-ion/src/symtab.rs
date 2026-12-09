use super::{
    BVM, IonEncoder, IonValue, SID_IMPORTS, SID_ION_SYMBOL_TABLE, SID_MAX_ID, SID_NAME,
    SID_SYMBOLS, SID_VERSION, SYSTEM_MAX_ID, YJ_SYMBOLS_MAX_ID, YJ_SYMBOLS_VERSION,
};
use anyhow::{Result, bail};
use rustc_hash::FxHashMap;
use std::sync::Arc;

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

    pub fn lookup(&self, name: &str) -> Option<u32> {
        self.local_index
            .get(name)
            .map(|&idx| self.local_start() + idx)
    }

    /// Encode as a KFX `$ion_symbol_table` annotated Ion AST value.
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
