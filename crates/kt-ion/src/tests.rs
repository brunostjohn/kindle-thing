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
