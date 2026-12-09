//! KFX container metadata & cover inspector.

use super::ParsedBookMetadata;
use anyhow::Result;
use kt_kfx::kfx::KfxContainer;
use kt_metadata::normalize_asin;
use std::path::Path;

pub(super) fn inspect_kfx(path: &Path, fallback_title: &str) -> Result<ParsedBookMetadata> {
    let (meta, cover) = KfxContainer::inspect_file(path)?;
    let title = if meta.title.is_empty() {
        fallback_title.to_owned()
    } else {
        meta.title
    };
    let author = meta.authors.join("; ");
    let asin = normalize_asin(&meta.asin).unwrap_or_default();
    let direction = if meta.direction.eq_ignore_ascii_case("rtl") {
        "rtl".into()
    } else {
        "ltr".into()
    };
    Ok(ParsedBookMetadata {
        title,
        author,
        series: meta.series,
        series_index: meta.series_index,
        isbn: String::new(),
        asin,
        description: meta.description,
        publisher: meta.publisher,
        pub_date: meta.pub_date,
        language: meta.language,
        tags: meta.tags,
        sort_title: meta.title_pronunciation.unwrap_or_default(),
        author_sort: meta.author_pronunciation.unwrap_or_default(),
        direction,
        cover,
    })
}
