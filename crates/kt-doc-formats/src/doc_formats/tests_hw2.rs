use kt_core::fs_util::workspace_fixtures_dir;
use kt_epub::epub_kfx::{EpubCompileOverrides, compile_epub_to_kfx_with_overrides};
use kt_ion::{IonValue, SID_VERSION};
use kt_kfx::kfx::{EntityPayload, KfxContainer};
use uuid::Uuid;

fn find_feature_major(container: &KfxContainer, ns: &str, name: &str) -> Option<i64> {
    let ent = container.entities.iter().find(|e| e.ftype == 585)?;
    let EntityPayload::Ion(ion) = &ent.payload else {
        return None;
    };
    for feat in ion.field(590)?.as_list()? {
        if feat.field(586).and_then(IonValue::as_str) == Some(ns)
            && feat.field(492).and_then(IonValue::as_str) == Some(name)
        {
            return feat.field(589)?.field(SID_VERSION)?.field(587)?.as_i64();
        }
    }
    None
}

#[test]
fn hw2_real_fixtures_book32_and_markdown21_compile_cleanly() {
    let fixtures = workspace_fixtures_dir();
    let root = fixtures.parent().unwrap_or(&fixtures);
    let tmp_dir = std::env::temp_dir().join(format!("kt_hw2_fix_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let book32_src = root
        .join("adversarial-fixtures/05-kfx-complete-features/32-kfx-css-nav-illustrated-max.epub");
    if book32_src.exists() {
        let out32 = tmp_dir.join("book32_hw2.kfx");
        let id = Uuid::new_v4().to_string();
        compile_epub_to_kfx_with_overrides(
            &book32_src,
            &out32,
            "KFX CSS Nav Illustrated Max",
            "Fixture Suite",
            &id,
            None,
            &EpubCompileOverrides::default(),
            |_, _| {},
        )
        .unwrap();
        let c = KfxContainer::deserialize(&std::fs::read(&out32).unwrap()).unwrap();
        assert_eq!(
            find_feature_major(&c, "com.amazon.yjconversion", "reflow-style"),
            Some(14)
        );
        assert_eq!(
            find_feature_major(&c, "com.amazon.yjconversion", "yj.illustrated_layout"),
            Some(1)
        );
        assert!(c.symtab.lookup("e_grad_0").is_some());
        assert!(c.symtab.lookup("s_il_0").is_some());
        assert!(c.symtab.lookup("s_il_body").is_some());
        assert!(
            c.entities.iter().any(|e| e.ftype == 263),
            "Book 32 must emit native $263 gradient entities for linear/radial CSS gradients"
        );
        let mut saw_fill_gradient = false;
        for e in &c.entities {
            if e.ftype == 157
                && let EntityPayload::Ion(ion) = &e.payload
            {
                if ion.field(71).is_some() {
                    saw_fill_gradient = true;
                }
                assert!(ion.field(716).is_none(), "Book 32 style must not emit $716");
                if ion.field(479).is_some() {
                    assert!(
                        ion.field(70).is_none(),
                        "Book 32 $479 style must not mix $70"
                    );
                    for forbidden in [83u32, 84, 85, 86, 87, 459, 460, 461, 462, 496] {
                        assert!(
                            ion.field(forbidden).is_none(),
                            "Book 32 $479 style must not carry frame prop ${forbidden}"
                        );
                    }
                }
            }
        }
        assert!(
            saw_fill_gradient,
            "Book 32 must emit native $71 fill_gradient on $157 styles"
        );
    }

    let md21_src = root.join("adversarial-fixtures/03-ebooks-all-formats/21-markdown-math-code.md");
    if md21_src.exists() {
        let out21 = tmp_dir.join("book21_hw2.kfx");
        let id = Uuid::new_v4().to_string();
        crate::doc_formats::compile_doc_to_kfx_with_overrides(
            &md21_src,
            &out21,
            "Markdown Math+Code",
            "Fixture Suite",
            &id,
            None,
            &EpubCompileOverrides::default(),
            |_, _| {},
        )
        .unwrap();
        let c = KfxContainer::deserialize(&std::fs::read(&out21).unwrap()).unwrap();
        let mut found_code_container = false;
        for e in &c.entities {
            if e.ftype == 157
                && let EntityPayload::Ion(ion) = &e.payload
            {
                assert!(ion.field(716).is_none(), "Book 21 style must not emit $716");
            }
            if e.ftype == 259
                && let EntityPayload::Ion(ion) = &e.payload
                && let Some(nodes) = ion.field(146).and_then(IonValue::as_list)
                && nodes
                    .iter()
                    .any(|n| n.field(159).and_then(IonValue::as_symbol) == Some(270))
            {
                found_code_container = true;
            }
        }
        assert!(
            found_code_container,
            "Book 21 must emit $270 containers for fenced <pre><code> blocks"
        );
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
