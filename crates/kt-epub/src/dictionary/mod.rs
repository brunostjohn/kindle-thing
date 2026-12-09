mod compile;
mod container;
mod extract;
#[cfg(test)]
mod tests;

pub use compile::compile_dictionary_to_kfx;
pub use extract::{compile_dictionary_epub_to_kfx, extract_dictionary_entries_from_html};

use std::collections::BTreeMap;

pub(super) const SID_ENTITY_MAP: u32 = 419;
pub(super) const MAX_CONTENT_FRAGMENT_BYTES: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DictionaryEntry {
    pub headword: String,
    pub sort_key: String,
    pub inflections: Vec<String>,
    pub part_of_speech: Option<String>,
    pub definition: String,
    pub examples: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct DictionaryData {
    pub source_language: String,
    pub target_language: String,
    pub entries: Vec<DictionaryEntry>,
}

/// Detect whether an EPUB OPF declares a dictionary or tap-to-define glossary.
pub fn is_dictionary_epub_opf(opf_doc: &roxmltree::Document<'_>) -> bool {
    for node in opf_doc.descendants().filter(|n| n.is_element()) {
        let name = node.tag_name().name();
        if name.eq_ignore_ascii_case("DictionaryInLanguage")
            || name.eq_ignore_ascii_case("DictionaryOutLanguage")
        {
            return true;
        }
        if name == "type"
            && node
                .text()
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("dictionary"))
        {
            return true;
        }
        if name == "meta" {
            let prop = node.attribute("property").unwrap_or("");
            let mname = node.attribute("name").unwrap_or("");
            let val = node
                .attribute("content")
                .or_else(|| node.text())
                .unwrap_or("")
                .trim();
            if (prop.eq_ignore_ascii_case("dc:type") || mname.eq_ignore_ascii_case("book-type"))
                && val.eq_ignore_ascii_case("dictionary")
            {
                return true;
            }
            if mname.eq_ignore_ascii_case("is_dictionary") && val.eq_ignore_ascii_case("true") {
                return true;
            }
        }
    }
    false
}

/// Build a deterministic inflection map JSON blob (retained for compatibility/diagnostics;
/// KFX dictionaries emit standard `yj.dictionary.term` properties instead of stuffing raw JSON
/// into `$597`'s `yj.dictionary.inflection_rules`).
#[cfg_attr(not(test), allow(dead_code))]
pub fn build_inflection_rules_blob(entries: &[DictionaryEntry]) -> Vec<u8> {
    let mut rules: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for entry in entries {
        let mut forms = entry.inflections.clone();
        forms.sort();
        forms.dedup();
        if !forms.is_empty() {
            rules.insert(entry.headword.clone(), forms);
        }
    }
    serde_json::to_vec(&rules).unwrap_or_default()
}
