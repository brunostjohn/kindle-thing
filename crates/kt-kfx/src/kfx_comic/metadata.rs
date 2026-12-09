use super::{ComicBuildCtx, ComicFlags, ComicKfxOptions, feature_entry};
use crate::{
    dual_reading::{
        SwitchMapping, build_dual_reading_orders, build_reading_order_switch_map,
        dual_reading_order_feature_entry,
    },
    kfx::{EntityPayload, KfxEntity, build_kindle_thing_metadata_category},
};
use kt_ion::IonValue;

pub(super) struct MetadataInputs<'a> {
    pub(super) title: &'a str,
    pub(super) author: &'a str,
    pub(super) identity: &'a str,
    pub(super) effective_id: &'a str,
    pub(super) cde_content_type: &'a str,
    pub(super) container_id: &'a str,
    pub(super) cover_image_name: &'a str,
    pub(super) options: &'a ComicKfxOptions,
    pub(super) flags: &'a ComicFlags,
    pub(super) page_list_targets: &'a [i64],
    pub(super) reflow_section_sids: &'a [u32],
    pub(super) fixed_section_sids: &'a [u32],
    pub(super) switch_mappings: &'a [SwitchMapping],
}

/// Emit `$585 content_features`, `$490 book_metadata`, `$258 metadata`, and `$538 document_data`.
pub(super) fn emit_metadata_and_document_data(
    ctx: &mut ComicBuildCtx,
    inputs: &MetadataInputs<'_>,
) {
    let options = inputs.options;
    let flags = inputs.flags;

    // Reading orders (single fixed vs switchable dual reading orders)
    let reading_order = if !inputs.reflow_section_sids.is_empty() {
        build_dual_reading_orders(inputs.reflow_section_sids, inputs.fixed_section_sids)
    } else {
        IonValue::List(vec![IonValue::Struct(vec![
            (178, IonValue::Symbol(351)),
            (
                170,
                IonValue::List(
                    inputs
                        .fixed_section_sids
                        .iter()
                        .copied()
                        .map(IonValue::Symbol)
                        .collect(),
                ),
            ),
        ])])
    };

    // $585 content_features — emit ONLY features genuinely present in the book.
    // Per Amazon `com.amazon.adapter.common.n.a.t` & `a.a.c`, `yj_has_text_popups` and
    // `yj_publisher_panels` are strictly mutually exclusive.
    let mut features = vec![feature_entry(
        "com.amazon.yjconversion",
        "yj_non_pdf_fixed_layout",
        2,
        0,
    )];
    if flags.has_text_popups {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_has_text_popups",
            1,
            0,
        ));
    } else if flags.has_guided_view_panels {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_publisher_panels",
            3,
            0,
        ));
    }
    if flags.has_facing_spread {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_facing_page",
            1,
            0,
        ));
    }
    if flags.has_dps {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_double_page_spread",
            1,
            0,
        ));
    }
    if flags.has_hdv_overlapped_tiles {
        features.push(feature_entry("com.amazon.yjconversion", "yj_hdv", 2, 0));
    } else if flags.has_hdv_tiles {
        features.push(feature_entry("com.amazon.yjconversion", "yj_hdv", 1, 0));
    }
    if ctx.has_jpeg_rst_marker {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_jpg_rst_marker_present",
            1,
            0,
        ));
    }
    if flags.has_thumbnails {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_thumbnails_present",
            1,
            0,
        ));
    }
    if options.webtoon_scroll {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_forced_continuous_scroll",
            1,
            0,
        ));
    }
    if flags.rtl {
        features.push(feature_entry(
            "com.amazon.yjconversion",
            "yj_direction_rtl",
            1,
            0,
        ));
    }
    if !inputs.reflow_section_sids.is_empty() {
        features.push(dual_reading_order_feature_entry());
    }
    features.push(feature_entry("SDK.Marker", "CanonicalFormat", 1, 0));

    ctx.entities.push(KfxEntity {
        ftype: 585,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(590, IonValue::List(features))])),
    });

    // $490 book_metadata
    let kv =
        |k: &str, v: IonValue| IonValue::Struct(vec![(492, IonValue::String(k.into())), (307, v)]);
    let mut cap_entries = Vec::new();
    if flags.has_text_popups {
        cap_entries.push(kv("yj_has_text_popups", IonValue::Int(1)));
        cap_entries.push(kv("has_text_popups", IonValue::Int(1)));
        cap_entries.push(kv("continuous_popup_progression", IonValue::Int(1)));
    } else if options.webtoon_scroll {
        cap_entries.push(kv(
            "yj_default_navigation_mode",
            IonValue::String("swipe_and_scroll".into()),
        ));
        cap_entries.push(kv("yj_forced_continuous_scroll", IonValue::Int(1)));
    } else {
        cap_entries.push(kv("yj_fixed_layout", IonValue::Int(1)));
        if flags.has_guided_view_panels {
            cap_entries.push(kv("yj_publisher_panels", IonValue::Int(1)));
        }
    }
    if flags.has_facing_spread {
        cap_entries.push(kv("yj_facing_page", IonValue::Int(1)));
    }
    if flags.has_dps {
        cap_entries.push(kv("yj_double_page_spread", IonValue::Int(1)));
    }
    if options.webtoon_scroll && flags.has_text_popups {
        cap_entries.push(kv(
            "yj_default_navigation_mode",
            IonValue::String("swipe_and_scroll".into()),
        ));
        cap_entries.push(kv("yj_forced_continuous_scroll", IonValue::Int(1)));
    }

    let language = options
        .extra_metadata
        .language
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("en-US");
    let mut title_entries = vec![
        kv("ASIN", IonValue::String(inputs.effective_id.into())),
        kv("asset_id", IonValue::String(inputs.container_id.into())),
        kv("book_id", IonValue::String(inputs.identity.into())),
        kv(
            "cde_content_type",
            IonValue::String(inputs.cde_content_type.into()),
        ),
        kv("content_id", IonValue::String(inputs.effective_id.into())),
        kv(
            "cover_image",
            IonValue::String(inputs.cover_image_name.into()),
        ),
        kv("is_sample", IonValue::Bool(false)),
        kv("language", IonValue::String(language.into())),
        kv("override_kindle_font", IonValue::Bool(false)),
        kv("title", IonValue::String(inputs.title.into())),
    ];
    if flags.has_dual_reading_order {
        title_entries.push(kv(
            "periodicals_generation_V2",
            IonValue::String("true".into()),
        ));
    }
    for name in inputs
        .author
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        title_entries.push(kv("author", IonValue::String(name.into())));
    }
    if let Some(ref pub_name) = options.extra_metadata.publisher
        && !pub_name.trim().is_empty()
    {
        title_entries.push(kv("publisher", IonValue::String(pub_name.trim().into())));
    }
    if let Some(ref desc) = options.extra_metadata.description
        && !desc.trim().is_empty()
    {
        title_entries.push(kv("description", IonValue::String(desc.trim().into())));
    }
    if let Some(ref date) = options.extra_metadata.issue_date
        && !date.trim().is_empty()
    {
        title_entries.push(kv("issue_date", IonValue::String(date.trim().into())));
    }
    if let Some(ref ill) = options.extra_metadata.illustrator
        && !ill.trim().is_empty()
    {
        title_entries.push(kv("illustrator", IonValue::String(ill.trim().into())));
    }
    let effective_title_pron = options
        .extra_metadata
        .sort_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            options
                .extra_metadata
                .title_pronunciation
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    if let Some(tp) = effective_title_pron {
        title_entries.push(kv("title_pronunciation", IonValue::String(tp.into())));
    }
    let effective_author_pron = options
        .extra_metadata
        .author_sort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            options
                .extra_metadata
                .author_pronunciation
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    if let Some(ap) = effective_author_pron {
        title_entries.push(kv("author_pronunciation", IonValue::String(ap.into())));
    }
    let mut ebook_entries = vec![kv("selection", IonValue::String("enabled".into()))];
    if !inputs.page_list_targets.is_empty() {
        ebook_entries.push(kv(
            "user_visible_labeling",
            IonValue::String("page_exclusive".into()),
        ));
    }
    if options.webtoon_scroll {
        ebook_entries.push(kv(
            "book_orientation_lock",
            IonValue::String("portrait".into()),
        ));
    } else if flags.has_facing_spread || flags.has_dps {
        ebook_entries.push(kv("book_orientation_lock", IonValue::String("none".into())));
    }

    let mut meta_cats = vec![
        IonValue::Struct(vec![
            (495, IonValue::String("kindle_capability_metadata".into())),
            (258, IonValue::List(cap_entries)),
        ]),
        IonValue::Struct(vec![
            (495, IonValue::String("kindle_title_metadata".into())),
            (258, IonValue::List(title_entries)),
        ]),
        IonValue::Struct(vec![
            (495, IonValue::String("kindle_ebook_metadata".into())),
            (258, IonValue::List(ebook_entries)),
        ]),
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
    ];
    if let Some(kt_cat) = build_kindle_thing_metadata_category(
        options.extra_metadata.series_name.as_deref().unwrap_or(""),
        options
            .extra_metadata
            .series_position
            .as_deref()
            .unwrap_or(""),
        &options.extra_metadata.tags,
    ) {
        meta_cats.push(kt_cat);
    }

    ctx.entities.push(KfxEntity {
        ftype: 490,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(491, IonValue::List(meta_cats))])),
    });

    // $258 metadata
    ctx.entities.push(KfxEntity {
        ftype: 258,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(vec![(169, reading_order.clone())])),
    });

    // $538 document_data
    let dir_sid = if flags.rtl { 375 } else { 376 };
    let mut doc_data_fields = vec![
        (16, IonValue::dec_int(16)),
        (560, IonValue::Symbol(557)),
        (8, IonValue::Int(ctx.next_eid as i128)), // max_id
        (192, IonValue::Symbol(dir_sid)),
        (581, IonValue::Symbol(441)), // pan_zoom: enabled
        (169, reading_order),
    ];
    if flags.has_guided_view_panels {
        doc_data_fields.push((665, IonValue::Symbol(666))); // yj.comic_panel_view_mode: yj.guided_view
    }
    if options.auto_contrast {
        doc_data_fields.push((668, IonValue::Symbol(441)));
    }
    if !inputs.switch_mappings.is_empty() {
        doc_data_fields.push((702, build_reading_order_switch_map(inputs.switch_mappings)));
    }
    ctx.entities.push(KfxEntity {
        ftype: 538,
        fid: None,
        payload: EntityPayload::Ion(IonValue::Struct(doc_data_fields)),
    });
}
