use super::KfxBookMetadata;
use kt_ion::IonValue;

pub(super) fn parse_metadata_ion(md: &IonValue) -> KfxBookMetadata {
    let mut meta = KfxBookMetadata::default();
    let mut has_fixed_layout_cap = false;
    let mut has_textbook_cap = false;

    if let Some(cats) = md.field(491).and_then(IonValue::as_list) {
        for cat in cats {
            let cat_name = cat.field(495).and_then(IonValue::as_str).unwrap_or("");
            let Some(entries) = cat.field(258).and_then(IonValue::as_list) else {
                continue;
            };
            match cat_name {
                "kindle_title_metadata" => {
                    for entry in entries {
                        let key = entry.field(492).and_then(IonValue::as_str).unwrap_or("");
                        let val = entry.field(307).and_then(IonValue::as_str).unwrap_or("");
                        match key {
                            "title" => meta.title = val.to_owned(),
                            "author" if !val.is_empty() => meta.authors.push(val.to_owned()),
                            "ASIN" if !val.is_empty() => meta.asin = val.to_owned(),
                            "cde_content_type" => meta.cde_content_type = val.to_owned(),
                            "cover_image" if !val.is_empty() => {
                                meta.cover_resource = Some(val.to_owned());
                            }
                            "title_pronunciation" if !val.is_empty() => {
                                meta.title_pronunciation = Some(val.to_owned());
                            }
                            "author_pronunciation" if !val.is_empty() => {
                                meta.author_pronunciation = Some(val.to_owned());
                            }
                            "publisher" if !val.is_empty() => meta.publisher = val.to_owned(),
                            "description" if !val.is_empty() => meta.description = val.to_owned(),
                            "issue_date" if !val.is_empty() => meta.pub_date = val.to_owned(),
                            "language" if !val.is_empty() => meta.language = val.to_owned(),
                            _ => {}
                        }
                    }
                }
                "kindle_capability_metadata" => {
                    for entry in entries {
                        let key = entry.field(492).and_then(IonValue::as_str).unwrap_or("");
                        match key {
                            "yj_non_pdf_fixed_layout" | "yj_fixed_layout" | "yj_virtual_panels" => {
                                has_fixed_layout_cap = true;
                            }
                            "yj_textbook" => {
                                has_textbook_cap = true;
                            }
                            _ => {}
                        }
                    }
                }
                "kindle_thing_metadata" => {
                    for entry in entries {
                        let key = entry.field(492).and_then(IonValue::as_str).unwrap_or("");
                        let val = entry
                            .field(307)
                            .and_then(IonValue::as_str)
                            .unwrap_or("")
                            .trim();
                        if val.is_empty() {
                            continue;
                        }
                        match key {
                            "series" => meta.series = val.to_owned(),
                            "series_index" => meta.series_index = val.to_owned(),
                            "tag" if !meta.tags.iter().any(|t| t.eq_ignore_ascii_case(val)) => {
                                meta.tags.push(val.to_owned());
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if has_fixed_layout_cap && !has_textbook_cap {
        meta.is_comic = true;
    }
    meta
}

pub(super) fn apply_document_data_to_metadata(dd: &IonValue, meta: &mut KfxBookMetadata) {
    match dd.field(192).and_then(IonValue::as_symbol) {
        Some(375) => meta.direction = "rtl".into(),
        Some(376) if meta.direction.is_empty() => meta.direction = "ltr".into(),
        _ => {}
    }
}

pub(super) fn extract_max_pid_from_offsets(val: &IonValue) -> Option<i64> {
    let entries = val.as_list()?;
    let mut max_pid = 0i64;
    for entry in entries.iter().rev().take(8) {
        if let Some(pid) = entry.field(184).and_then(IonValue::as_i64)
            && pid > max_pid
        {
            max_pid = pid;
        }
    }
    (max_pid > 0).then_some(max_pid)
}

pub(super) fn extract_max_pid_from_location_map(val: &IonValue, is_comic: bool) -> Option<i64> {
    let groups = val.as_list()?;
    let total_locs: usize = groups
        .iter()
        .filter_map(|g| g.field(182).and_then(IonValue::as_list).map(<[_]>::len))
        .sum();
    if total_locs == 0 {
        return None;
    }
    if is_comic {
        Some(total_locs as i64)
    } else {
        Some((total_locs as i64).saturating_mul(128))
    }
}

pub(super) fn apply_content_features_to_metadata(cf: &IonValue, meta: &mut KfxBookMetadata) {
    let Some(features) = cf.field(590).and_then(IonValue::as_list) else {
        return;
    };
    let mut has_non_pdf_fxl = false;
    let mut has_textbook = false;
    for feat in features {
        let name = feat.field(492).and_then(IonValue::as_str).unwrap_or("");
        match name {
            "yj_non_pdf_fixed_layout" | "yj_publisher_panels" | "yj_virtual_panels" => {
                has_non_pdf_fxl = true;
            }
            "yj_textbook" => has_textbook = true,
            "yj_direction_rtl" => meta.direction = "rtl".into(),
            _ => {}
        }
    }
    if has_non_pdf_fxl && !has_textbook {
        meta.is_comic = true;
    }
    if meta.is_comic && meta.direction.is_empty() {
        meta.direction = "ltr".into();
    }
}

/// Build an optional `$490` `kindle_thing_metadata` category holding structured `series`,
/// `series_index`, and `tag` entries while keeping `kindle_title_metadata` 100% M7-compliant.
pub fn build_kindle_thing_metadata_category(
    series: &str,
    series_index: &str,
    tags: &[String],
) -> Option<IonValue> {
    let kv =
        |k: &str, v: IonValue| IonValue::Struct(vec![(492, IonValue::String(k.into())), (307, v)]);
    let mut entries = Vec::new();
    let s = series.trim();
    if !s.is_empty() {
        entries.push(kv("series", IonValue::String(s.to_owned())));
    }
    let idx = series_index.trim();
    if !idx.is_empty() {
        entries.push(kv("series_index", IonValue::String(idx.to_owned())));
    }
    let mut seen_tags: Vec<String> = Vec::new();
    for raw in tags {
        let t = raw.trim();
        if !t.is_empty() && !seen_tags.iter().any(|e| e.eq_ignore_ascii_case(t)) {
            seen_tags.push(t.to_owned());
            entries.push(kv("tag", IonValue::String(t.to_owned())));
        }
    }
    if entries.is_empty() {
        None
    } else {
        Some(IonValue::Struct(vec![
            (495, IonValue::String("kindle_thing_metadata".into())),
            (258, IonValue::List(entries)),
        ]))
    }
}
