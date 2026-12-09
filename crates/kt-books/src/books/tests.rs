use super::metadata::apply_filename_fallback_and_sorts;
use kt_core::model::InspectedSource;

#[test]
fn preserves_embedded_title_with_emdash_when_author_is_known() {
    let raw_stem = r#"Dune & The Art of "Testing" — Special Chars"#;
    let mut info = InspectedSource {
        kind: "book".into(),
        title: raw_stem.into(),
        author: "Sanitization QA".into(),
        series: String::new(),
        series_index: String::new(),
        isbn: String::new(),
        asin: String::new(),
        description: String::new(),
        publisher: String::new(),
        pub_date: String::new(),
        language: "en".into(),
        tags: Vec::new(),
        sort_title: String::new(),
        author_sort: String::new(),
        direction: "ltr".into(),
        pages: 0,
        source_bytes: 0,
        cover: String::new(),
        custom_cover: None,
        pdf_detected_comic: false,
    };
    apply_filename_fallback_and_sorts(&mut info, raw_stem);
    assert_eq!(info.title, raw_stem);
    assert_eq!(info.author, "Sanitization QA");
}
