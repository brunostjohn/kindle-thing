use crate::epub_rich::{RichEpubMetadata, language_reflow_features};
use crate::kfx_extras::{conditional_structure_feature_entry, illustrated_layout_feature_entry};
use kt_ion::{IonValue, SID_VERSION};
use kt_kfx::kfx::{EntityPayload, KfxEntity, build_kindle_thing_metadata_category};

pub(super) struct ContentFeatureFlags<'a> {
    pub(super) language: &'a str,
    pub(super) is_jp_vertical: bool,
    pub(super) has_mixed_writing: bool,
    pub(super) has_advanced_style: bool,
    pub(super) has_tables: bool,
    pub(super) emitted_ruby: bool,
    pub(super) has_mathml: bool,
    pub(super) has_hdv_image: bool,
    pub(super) has_jpeg_rst_marker: bool,
    pub(super) max_section_pid_count: i64,
    pub(super) has_illustrated_layout: bool,
    pub(super) has_conditional_illustrated: bool,
}

pub(super) fn build_content_features_entity(f: ContentFeatureFlags<'_>) -> KfxEntity {
    let feature_entry = |ns: &str, name: &str, major: i128| {
        IonValue::Struct(vec![
            (586, IonValue::String(ns.into())),
            (492, IonValue::String(name.into())),
            (
                589,
                IonValue::Struct(vec![(
                    SID_VERSION,
                    IonValue::Struct(vec![(587, IonValue::Int(major)), (588, IonValue::Int(0))]),
                )]),
            ),
        ])
    };

    let reflow_style_ver = if f.has_advanced_style { 14 } else { 10 };
    let mut features = vec![feature_entry(
        "com.amazon.yjconversion",
        "reflow-style",
        reflow_style_ver,
    )];
    for (feat_name, feat_ver) in
        language_reflow_features(f.language, f.is_jp_vertical, f.has_mixed_writing)
    {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            feat_name,
            feat_ver,
        ));
    }
    if f.has_tables {
        features.push(feature_entry("com.amazon.yjconversion", "yj_table", 7));
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_table_viewer",
            1,
        ));
    }
    if f.emitted_ruby {
        features.push(feature_entry("com.amazon.yjconversion", "yj_ruby", 1));
    }
    if f.has_mathml {
        features.push(feature_entry("com.amazon.yjconversion", "yj_mathml", 1));
    }
    if f.has_hdv_image {
        features.push(feature_entry("com.amazon.yjconversion", "yj_hdv", 1));
    }
    if f.has_jpeg_rst_marker {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_jpg_rst_marker_present",
            1,
        ));
    }
    if f.max_section_pid_count > 65_536 {
        let reflow_sec_ver = (((f.max_section_pid_count - 65_536) / (16 * 1024)) + 2).min(256);
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "reflow-section-size",
            reflow_sec_ver as i128,
        ));
    }
    if f.has_illustrated_layout {
        features.push(illustrated_layout_feature_entry());
        if f.has_conditional_illustrated {
            features.push(conditional_structure_feature_entry());
        }
    }
    features.push(feature_entry(
        "SDK.Marker",
        "CanonicalFormat",
        if f.has_illustrated_layout { 2 } else { 1 },
    ));
    KfxEntity {
        ftype: 585,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(590, IonValue::List(features))])),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_book_metadata_entity(
    effective_id: &str,
    container_id: &str,
    identity: &str,
    cde_content_type: &str,
    language: &str,
    has_embedded_fonts: bool,
    title: &str,
    author: &str,
    cover_res_name: Option<&str>,
    rich_meta: &RichEpubMetadata,
    title_sort: Option<&str>,
    author_sort: Option<&str>,
    has_illustrated_layout: bool,
) -> KfxEntity {
    let kv =
        |k: &str, v: IonValue| IonValue::Struct(vec![(492, IonValue::String(k.into())), (307, v)]);
    let mut title_entries = vec![
        kv("ASIN", IonValue::String(effective_id.to_owned())),
        kv("asset_id", IonValue::String(container_id.to_owned())),
        kv("book_id", IonValue::String(identity.into())),
        kv(
            "cde_content_type",
            IonValue::String(cde_content_type.into()),
        ),
        kv("content_id", IonValue::String(effective_id.to_owned())),
        kv("is_sample", IonValue::Bool(false)),
        kv("language", IonValue::String(language.into())),
        kv("override_kindle_font", IonValue::Bool(has_embedded_fonts)),
        kv("title", IonValue::String(title.into())),
    ];
    if let Some(cov_res) = cover_res_name {
        title_entries.push(kv("cover_image", IonValue::String(cov_res.into())));
    }
    for name in author.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        title_entries.push(kv("author", IonValue::String(name.into())));
    }
    if let Some(ref pub_name) = rich_meta.publisher
        && !pub_name.trim().is_empty()
    {
        title_entries.push(kv("publisher", IonValue::String(pub_name.trim().into())));
    }
    if let Some(ref desc) = rich_meta.description
        && !desc.trim().is_empty()
    {
        title_entries.push(kv("description", IonValue::String(desc.trim().into())));
    }
    if let Some(ref date) = rich_meta.issue_date
        && !date.trim().is_empty()
    {
        title_entries.push(kv("issue_date", IonValue::String(date.trim().into())));
    }
    if let Some(ref ill) = rich_meta.illustrator {
        title_entries.push(kv("illustrator", IonValue::String(ill.clone())));
    }
    if let Some(ts) = title_sort.map(str::trim).filter(|s| !s.is_empty()) {
        title_entries.push(kv("title_pronunciation", IonValue::String(ts.into())));
    } else if let Some(ref tp) = rich_meta.title_pronunciation
        && !tp.trim().is_empty()
    {
        title_entries.push(kv(
            "title_pronunciation",
            IonValue::String(tp.trim().into()),
        ));
    }
    if let Some(asort) = author_sort.map(str::trim).filter(|s| !s.is_empty()) {
        title_entries.push(kv("author_pronunciation", IonValue::String(asort.into())));
    } else if let Some(ref ap) = rich_meta.author_pronunciation
        && !ap.trim().is_empty()
    {
        title_entries.push(kv(
            "author_pronunciation",
            IonValue::String(ap.trim().into()),
        ));
    }

    let mut capability_entries = Vec::new();
    if has_illustrated_layout {
        capability_entries.push(kv("yj_illustrated_layout", IonValue::Int(1)));
    }
    let mut categories = vec![
        IonValue::Struct(vec![
            (495, IonValue::String("kindle_audit_metadata".into())),
            (
                258,
                IonValue::List(vec![
                    kv("file_creator", IonValue::String("Kindle Thing".into())),
                    kv(
                        "creator_version",
                        IonValue::String(env!("CARGO_PKG_VERSION").into()),
                    ),
                ]),
            ),
        ]),
        IonValue::Struct(vec![
            (495, IonValue::String("kindle_ebook_metadata".into())),
            (
                258,
                IonValue::List(vec![
                    kv("selection", IonValue::String("enabled".into())),
                    kv("nested_span", IonValue::String("enabled".into())),
                ]),
            ),
        ]),
        IonValue::Struct(vec![
            (495, IonValue::String("kindle_title_metadata".into())),
            (258, IonValue::List(title_entries)),
        ]),
        IonValue::Struct(vec![
            (495, IonValue::String("kindle_capability_metadata".into())),
            (258, IonValue::List(capability_entries)),
        ]),
    ];
    if let Some(kt_cat) = build_kindle_thing_metadata_category(
        rich_meta.series_name.as_deref().unwrap_or(""),
        rich_meta.series_position.as_deref().unwrap_or(""),
        &rich_meta.tags,
    ) {
        categories.push(kt_cat);
    }
    KfxEntity {
        ftype: 490,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(491, IonValue::List(categories))])),
    }
}

pub(super) fn build_document_data_entity(
    is_jp_vertical: bool,
    rtl: bool,
    next_eid: i64,
    reading_order: IonValue,
    semantic_groups: Vec<IonValue>,
) -> KfxEntity {
    let (writing_mode_sid, direction_sid) = if is_jp_vertical {
        (559u32, 376u32)
    } else if rtl {
        (557u32, 375u32)
    } else {
        (557u32, 376u32)
    };
    let mut doc_data_fields = vec![
        (112, IonValue::Symbol(383)),
        (560, IonValue::Symbol(writing_mode_sid)),
        (
            16,
            IonValue::Struct(vec![
                (307, IonValue::dec_int(1)),
                (306, IonValue::Symbol(308)),
            ]),
        ),
        (192, IonValue::Symbol(direction_sid)),
        (436, IonValue::Symbol(441)),
        (8, IonValue::Int(next_eid as i128)),
        (
            42,
            IonValue::Struct(vec![
                (307, IonValue::dec_from_f64(1.2)),
                (306, IonValue::Symbol(308)),
            ]),
        ),
        (477, IonValue::Symbol(56)),
        (169, reading_order),
    ];
    if !semantic_groups.is_empty() {
        doc_data_fields.push((
            855,
            IonValue::Struct(vec![(856, IonValue::List(semantic_groups))]),
        ));
    }
    KfxEntity {
        ftype: 538,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(doc_data_fields)),
    }
}
