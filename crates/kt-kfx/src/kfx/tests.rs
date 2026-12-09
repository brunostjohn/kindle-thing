use super::*;
use kt_ion::IonEncoder;
use kt_media::images::sha256_hex;
use std::{fs, io::Cursor};

#[test]
fn rejects_short_header_len_without_panicking() {
    // Build a minimal 24-byte buffer with valid KFX magic + version 2, but header_len = 10 (< 18)
    let mut malformed = vec![0u8; 24];
    malformed[0..4].copy_from_slice(b"CONT");
    malformed[4..6].copy_from_slice(&2u16.to_le_bytes());
    malformed[6..10].copy_from_slice(&10u32.to_le_bytes());

    assert!(KfxContainer::deserialize(&malformed).is_err());

    let tmp = std::env::temp_dir().join(format!("kt-kfx-malformed-{}.kfx", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, &malformed).unwrap();
    let res = KfxContainer::inspect_file(&tmp);
    let _ = std::fs::remove_file(&tmp);
    assert!(res.is_err());
}

#[test]
fn encoded_ion_payload_is_byte_identical_and_inspects_cleanly() {
    let mut symtab = SymbolTable::new();
    let res_sid = symtab.intern("e0");
    let raw_sid = symtab.intern("resource/rsrc0");
    let cover_bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46];

    let meta_ion = IonValue::Struct(vec![(
        491,
        IonValue::List(vec![IonValue::Struct(vec![
            (495, IonValue::String("kindle_title_metadata".into())),
            (
                258,
                IonValue::List(vec![
                    IonValue::Struct(vec![
                        (492, IonValue::String("title".into())),
                        (307, IonValue::String("EncodedIon Test".into())),
                    ]),
                    IonValue::Struct(vec![
                        (492, IonValue::String("author".into())),
                        (307, IonValue::String("Author One".into())),
                    ]),
                    IonValue::Struct(vec![
                        (492, IonValue::String("cover_image".into())),
                        (307, IonValue::String("e0".into())),
                    ]),
                ]),
            ),
        ])]),
    )]);
    let res_ion = IonValue::Struct(vec![
        (161, IonValue::Symbol(285)),
        (165, IonValue::String("resource/rsrc0".into())),
        (422, IonValue::dec_int(800)),
        (423, IonValue::dec_int(1200)),
        (175, IonValue::Symbol(res_sid)),
    ]);

    let mut enc = IonEncoder::new();
    let meta_encoded = enc.encode_doc(&meta_ion);
    let res_encoded = enc.encode_doc(&res_ion);

    let mut container_ast = KfxContainer {
        container_id: make_container_id("encoded-ion-seed"),
        creator_app: "Kindle Thing".into(),
        creator_version: "0.2.0".into(),
        symtab: symtab.clone(),
        format_capabilities: IonValue::List(Vec::new()),
        entities: vec![
            KfxEntity {
                ftype: 490,
                fid: None,
                payload: EntityPayload::Ion(meta_ion),
            },
            KfxEntity {
                ftype: 164,
                fid: Some(res_sid),
                payload: EntityPayload::Ion(res_ion),
            },
            KfxEntity {
                ftype: SID_RAW_MEDIA,
                fid: Some(raw_sid),
                payload: EntityPayload::Raw(cover_bytes.clone()),
            },
        ],
    };
    let mut container_pre = KfxContainer {
        container_id: make_container_id("encoded-ion-seed"),
        creator_app: "Kindle Thing".into(),
        creator_version: "0.2.0".into(),
        symtab,
        format_capabilities: IonValue::List(Vec::new()),
        entities: vec![
            KfxEntity {
                ftype: 490,
                fid: None,
                payload: EntityPayload::EncodedIon(meta_encoded),
            },
            KfxEntity {
                ftype: 164,
                fid: Some(res_sid),
                payload: EntityPayload::EncodedIon(res_encoded),
            },
            KfxEntity {
                ftype: SID_RAW_MEDIA,
                fid: Some(raw_sid),
                payload: EntityPayload::Raw(cover_bytes.clone()),
            },
        ],
    };

    let mut bytes_ast = Cursor::new(Vec::new());
    let (len_ast, sha_ast) = container_ast.write_to_writer(&mut bytes_ast).unwrap();
    let mut bytes_pre = Cursor::new(Vec::new());
    let (len_pre, sha_pre) = container_pre.write_to_writer(&mut bytes_pre).unwrap();

    assert_eq!(len_ast, len_pre);
    assert_eq!(sha_ast, sha_pre);
    assert_eq!(bytes_ast.get_ref(), bytes_pre.get_ref());

    // Inspect written file (exercises zero-alloc index scan + IonSymtabView cover lookup + stack einfo)
    let tmp = std::env::temp_dir().join(format!("kt-kfx-encoded-ion-{}.kfx", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, bytes_pre.get_ref()).unwrap();
    let (meta, cover) = KfxContainer::inspect_file(&tmp).unwrap();
    let _ = std::fs::remove_file(&tmp);

    assert_eq!(meta.title, "EncodedIon Test");
    assert_eq!(meta.authors, vec!["Author One"]);
    assert_eq!(meta.cover_resource.as_deref(), Some("e0"));
    assert_eq!(cover, Some(("jpg", cover_bytes)));
}

#[test]
fn fragment_order_and_make_container_id_match_reference() {
    const EXPECTED_ORDER: &[u32] = &[
        585, 490, 258, 538, 389, 390, 260, 259, 145, 756, 692, 263, 157, 391, 266, 394, 264, 265,
        550, 609, 611, 597, 395, 262, 164, 418, 417, 419,
    ];
    for (idx, &ftype) in EXPECTED_ORDER.iter().enumerate() {
        assert_eq!(fragment_order(ftype), idx);
    }
    assert_eq!(fragment_order(9999), EXPECTED_ORDER.len());

    // Verify make_container_id matches legacy sha256_hex + hex::decode formula identically
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    for seed in ["", "comic:abc", "pdf:12345", "epub:hello-world"] {
        let legacy_raw = hex::decode(sha256_hex(seed.as_bytes())).unwrap();
        let mut expected = String::from("CR!");
        for i in 0..29 {
            let b = legacy_raw[i % legacy_raw.len()];
            expected.push(ALPHABET[(b as usize) % ALPHABET.len()] as char);
        }
        assert_eq!(make_container_id(seed), expected);
    }
}

#[test]
fn multi_spool_cache_matches_memory_byte_for_byte() {
    let dir = std::env::temp_dir().join(format!("kt-kfx-multisp-{}.dir", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();

    // Create 5 distinct spool files to exercise cache hits, sequential offset skipping, and eviction (>4)
    let mut blobs_mem = Vec::new();
    let mut blobs_spool = Vec::new();
    for f_idx in 0..5usize {
        let path = dir.join(format!("spool_{f_idx}.bin"));
        let chunk_a = vec![(f_idx as u8).wrapping_mul(31).wrapping_add(1); 1024];
        let chunk_b = vec![(f_idx as u8).wrapping_mul(31).wrapping_add(2); 2048];
        let mut file_bytes = Vec::new();
        file_bytes.extend_from_slice(&chunk_a);
        file_bytes.extend_from_slice(&chunk_b);
        fs::write(&path, &file_bytes).unwrap();

        blobs_mem.push(MediaBlob::Memory(chunk_a));
        blobs_mem.push(MediaBlob::Memory(chunk_b));
        blobs_spool.push(MediaBlob::Spool {
            path: path.clone(),
            offset: 0,
            len: 1024,
        });
        blobs_spool.push(MediaBlob::Spool {
            path,
            offset: 1024,
            len: 2048,
        });
    }

    let build = |blobs: Vec<MediaBlob>| -> KfxContainer {
        let mut symtab = SymbolTable::new();
        let entities = blobs
            .into_iter()
            .enumerate()
            .map(|(i, blob)| {
                let fid = symtab.intern(&format!("resource/rsrc{i}"));
                KfxEntity {
                    ftype: SID_RAW_MEDIA,
                    fid: Some(fid),
                    payload: EntityPayload::RawBlob(blob),
                }
            })
            .collect();
        KfxContainer {
            container_id: make_container_id("multisp"),
            creator_app: "Kindle Thing".into(),
            creator_version: "0.2.0".into(),
            symtab,
            format_capabilities: IonValue::List(Vec::new()),
            entities,
        }
    };

    let mut mem_buf = Cursor::new(Vec::new());
    let mut spool_buf = Cursor::new(Vec::new());
    let (mlen, msha) = build(blobs_mem).write_to_writer(&mut mem_buf).unwrap();
    let (slen, ssha) = build(blobs_spool).write_to_writer(&mut spool_buf).unwrap();

    let _ = fs::remove_dir_all(&dir);
    assert_eq!(mlen, slen);
    assert_eq!(msha, ssha);
    assert_eq!(mem_buf.get_ref(), spool_buf.get_ref());
}
