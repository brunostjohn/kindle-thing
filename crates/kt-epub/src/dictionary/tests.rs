use super::*;
use kt_ion::IonValue;
use kt_kfx::kfx::{EntityPayload, KfxContainer};
use uuid::Uuid;

#[test]
fn parses_idx_and_dl_and_compiles_native_kfx_dictionary() {
    let html = r#"
        <html><body>
            <idx:entry>
                <idx:orth value="ephemeral">ephemeral
                    <idx:infl><idx:iform value="ephemerally"/><idx:iform value="ephemera"/></idx:infl>
                </idx:orth>
                <p>Lasting for a very short time.</p>
            </idx:entry>
            <idx:entry>
                <idx:orth value="arcane">arcane</idx:orth>
                <p>Understood by few; mysterious.</p>
            </idx:entry>
        </body></html>
    "#;
    let entries = extract_dictionary_entries_from_html(html);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].inflections, vec!["ephemerally", "ephemera"]);

    let dl_entries = extract_dictionary_entries_from_html(
        "<dl><dt>Cosmere</dt><dd>A fictional dwarf galaxy.</dd></dl>",
    );
    assert_eq!(dl_entries.len(), 1);
    assert_eq!(dl_entries[0].headword, "Cosmere");

    let dir = std::env::temp_dir().join(format!("kindle-dict-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("dict.kfx");
    let id = Uuid::new_v4().to_string();
    compile_dictionary_to_kfx(
        &DictionaryData {
            source_language: "en".into(),
            target_language: "en".into(),
            entries,
        },
        &out,
        "Sample Dictionary",
        "Lexicographer",
        &id,
        None,
        |_, _| {},
    )
    .unwrap();

    let c = KfxContainer::deserialize(&std::fs::read(&out).unwrap()).unwrap();

    // 1. CONT .kfx dictionary emits standard $264/$265/$550 (omits KDF-only $609/$611 and non-standard $266)
    assert!(c.root_ion(264).is_some(), "$264 required for CONT .kfx");
    assert!(c.root_ion(265).is_some(), "$265 required for CONT .kfx");
    assert!(c.root_ion(550).is_some(), "$550 required for CONT .kfx");
    assert!(c.root_ion(611).is_none(), "$611 is KDF SQLite-only");
    assert!(!c.entities.iter().any(|e| e.ftype == 609));
    assert!(
        !c.entities.iter().any(|e| e.ftype == 266),
        "non-standard dict:* $266 anchors must be omitted"
    );
    assert!(c.symtab.lookup("dict:ephemerally").is_none());
    assert!(c.symtab.lookup("dict_rules").is_none());

    // 2. $597 auxiliary_data uses standard `dictionary_rules` fid and clean metadata only
    let doc = c.root_ion(538).unwrap();
    let rules_sid = doc
        .field(597)
        .and_then(|s| s.field(697))
        .and_then(IonValue::as_symbol)
        .unwrap();
    assert_eq!(c.symtab.lookup("dictionary_rules"), Some(rules_sid));
    let aux = c.entity_ion(597, rules_sid).unwrap();
    assert_eq!(
        aux.field(598).and_then(IonValue::as_symbol),
        Some(rules_sid)
    );
    let aux_entries = aux.field(258).and_then(IonValue::as_list).unwrap();
    assert_eq!(aux_entries.len(), 1);
    assert_eq!(
        aux_entries[0].field(492).and_then(IonValue::as_str),
        Some("yj.dictionary.first_head_word")
    );
    assert_eq!(
        aux_entries[0].field(307).and_then(IonValue::as_str),
        Some("arcane")
    );

    // 3. $264 position_map, $265 position_id_map (0-based + eid=0 sentinel), $550, and $419
    let pos_map = c.root_ion(264).unwrap().as_list().unwrap();
    assert_eq!(pos_map.len(), 2);
    let pid_map = c.root_ion(265).unwrap().as_list().unwrap();
    assert!(pid_map.len() >= 3);
    assert_eq!(pid_map[0].field(184).and_then(IonValue::as_i64), Some(0));
    assert_eq!(
        pid_map
            .last()
            .unwrap()
            .field(185)
            .and_then(IonValue::as_i64),
        Some(0)
    );
    let cem = c.root_ion(419).expect("missing root $419");
    let cem_contains: Vec<u32> = cem.field(252).and_then(IonValue::as_list).unwrap()[0]
        .field(181)
        .and_then(IonValue::as_list)
        .unwrap()
        .iter()
        .filter_map(IonValue::as_symbol)
        .collect();
    assert!(cem_contains.contains(&rules_sid));

    // 4. Storylines carry `yj.dictionary.term` and ZERO self-referencing $179 links
    let term_sid = c
        .symtab
        .lookup("yj.dictionary.term")
        .expect("missing yj.dictionary.term symbol");
    let mut all_terms = Vec::new();
    for ent in c.entities.iter().filter(|e| e.ftype == 259) {
        let EntityPayload::Ion(story) = &ent.payload else {
            panic!("$259 must be Ion");
        };
        for node in story.field(146).and_then(IonValue::as_list).unwrap() {
            assert!(
                node.field(142).is_none(),
                "dictionary storyline nodes must not emit self-referencing $142/$179 links"
            );
            if let Some(terms) = node.field(term_sid).and_then(IonValue::as_list) {
                for t in terms {
                    if let Some(s) = t.as_str() {
                        all_terms.push(s.to_owned());
                    }
                }
            }
        }
    }
    assert!(all_terms.contains(&"arcane".to_owned()));
    assert!(all_terms.contains(&"ephemeral".to_owned()));
    assert!(all_terms.contains(&"ephemerally".to_owned()));
    assert!(all_terms.contains(&"ephemera".to_owned()));

    // 5. $490 uses ONLY standard KNOWN_METADATA categories and keys
    let meta = c.root_ion(490).unwrap();
    let cats = meta.field(491).and_then(IonValue::as_list).unwrap();
    let forbidden_keys = [
        "title_sort",
        "author_sort",
        "series_name",
        "series_position",
        "subject",
    ];
    for cat in cats {
        let cat_name = cat.field(495).and_then(IonValue::as_str).unwrap();
        assert_ne!(cat_name, "book_navigation");
        for kv in cat.field(258).and_then(IonValue::as_list).unwrap() {
            let k = kv.field(492).and_then(IonValue::as_str).unwrap();
            assert!(
                !forbidden_keys.contains(&k),
                "non-standard metadata key {k} in {cat_name}"
            );
        }
    }

    // 6. $389 landmarks must not emit unexpected symbol $404
    let nav = c.root_ion(389).unwrap().as_list().unwrap();
    let containers = nav[0].field(392).and_then(IonValue::as_list).unwrap();
    for nc in containers {
        let inner = match nc {
            IonValue::Annotated(_, b) => b.as_ref(),
            other => other,
        };
        if inner.field(235).and_then(IonValue::as_symbol) == Some(236) {
            for unit in inner.field(247).and_then(IonValue::as_list).unwrap() {
                let u = match unit {
                    IonValue::Annotated(_, b) => b.as_ref(),
                    other => other,
                };
                assert_ne!(u.field(238).and_then(IonValue::as_symbol), Some(404));
            }
        }
    }

    // 7. Public helper build_inflection_rules_blob still produces deterministic JSON
    let blob = build_inflection_rules_blob(&extract_dictionary_entries_from_html(html));
    let parsed: serde_json::Value = serde_json::from_slice(&blob).unwrap();
    assert_eq!(
        parsed["ephemeral"],
        serde_json::json!(["ephemera", "ephemerally"])
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn large_dictionary_chunks_content_fragments_under_8192_bytes() {
    let entries: Vec<DictionaryEntry> = (0..120)
        .map(|i| DictionaryEntry {
            headword: format!("word{i:03}"),
            sort_key: format!("word{i:03}"),
            inflections: vec![format!("words{i:03}")],
            part_of_speech: Some("n.".into()),
            definition: "A sufficiently long lexical definition string to force multiple 8 KiB content chunks cleanly.".into(),
            examples: Vec::new(),
        })
        .collect();

    let dir = std::env::temp_dir().join(format!("kindle-dict-big-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("big-dict.kfx");
    let id = Uuid::new_v4().to_string();
    compile_dictionary_to_kfx(
        &DictionaryData {
            source_language: "en".into(),
            target_language: "en".into(),
            entries,
        },
        &out,
        "Large Dictionary",
        "Lexicon",
        &id,
        None,
        |_, _| {},
    )
    .unwrap();

    let c = KfxContainer::deserialize(&std::fs::read(&out).unwrap()).unwrap();
    let content_entities: Vec<_> = c.entities.iter().filter(|e| e.ftype == 145).collect();
    assert!(
        content_entities.len() >= 2,
        "expected chunked $145 content fragments"
    );
    for ent in content_entities {
        let EntityPayload::Ion(val) = &ent.payload else {
            panic!("$145 must be Ion");
        };
        let list = val.field(146).and_then(IonValue::as_list).unwrap();
        let prefix_bytes: usize = list[..list.len().saturating_sub(1)]
            .iter()
            .filter_map(IonValue::as_str)
            .map(str::len)
            .sum();
        assert!(
            prefix_bytes < MAX_CONTENT_FRAGMENT_BYTES,
            "$145 prefix bytes {prefix_bytes} exceeded {MAX_CONTENT_FRAGMENT_BYTES}"
        );
    }

    let _ = std::fs::remove_dir_all(dir);
}
