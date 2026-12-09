use super::*;
use gpui_kit::component::select::SelectItem;

#[::core::prelude::v1::test]
fn language_catalog_canonicalizes_common_tags_and_preserves_custom_codes() {
    assert_eq!(canonical_language_code("en-US"), "en");
    assert_eq!(canonical_language_code("eng"), "en");
    assert_eq!(canonical_language_code("jpn"), "ja");
    assert_eq!(canonical_language_code("zh_CN"), "zh");
    assert_eq!(canonical_language_code("zh-Hant"), "zh-TW");
    assert_eq!(canonical_language_code("pt_BR"), "pt-BR");
    assert_eq!(canonical_language_code("eo"), "eo");
    assert_eq!(canonical_language_code("   "), "");

    assert_eq!(format_language_display("en-US"), "🇺🇸 English (en)");
    assert_eq!(format_language_display("ja"), "🇯🇵 Japanese (ja)");
    assert_eq!(format_language_display("eo"), "🌐 eo");
    assert_eq!(format_language_display(""), "");

    let standard = BookLanguageItem::catalog_for("en-US");
    assert!(standard.iter().any(|item| item.code == "en"));
    assert!(
        standard
            .iter()
            .find(|item| item.code == "ja")
            .is_some_and(|item| item.matches("japan") && item.matches("ja"))
    );

    let custom = BookLanguageItem::catalog_for("eo");
    assert_eq!(custom[0].code, "eo");
    assert_eq!(custom[0].flag, "🌐");
}
