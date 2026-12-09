use super::super::builder::EpubBuilder;
use super::super::packager::build_reflowable_container;
use super::super::style_key::StyleKey;
use super::super::types::{ChapterSection, ImageAsset, StoryItem, TextBlock};
use super::find_feature_major;
use crate::epub_rich::RichEpubMetadata;
use kt_ion::IonValue;
use kt_kfx::kfx::EntityPayload;
use kt_media::images::{MediaBlob, MediaSpool, jpeg_scan_has_restart_marker};
use std::collections::BTreeSet;
use uuid::Uuid;

#[test]
fn wave2_content_features_hdv_jpeg_rst_large_section_and_jp_vertical() {
    let spool_dir = std::env::temp_dir().join(format!("kindle-epub-spool-{}", Uuid::new_v4()));
    let mut spool = MediaSpool::new(spool_dir.join("s1.bin"));
    let mut builder = EpubBuilder::new(&mut spool);
    // HDV image (>1920px) + JPEG with DRI + RST0 inside scan
    let jpeg_with_rst = vec![
        0xFF, 0xD8, // SOI
        0xFF, 0xDD, 0x00, 0x04, 0x00, 0x01, // DRI
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, // SOS
        0x12, 0x34, 0xFF, 0xD0, 0x56, // scan data with RST0
        0xFF, 0xD9, // EOI
    ];
    builder.images.push(ImageAsset {
        res_name: "e0".into(),
        raw_name: "resource/rsrc0".into(),
        format_sid: 285,
        width: 2400,
        height: 1600,
        has_rst_marker: jpeg_scan_has_restart_marker(&jpeg_with_rst),
        blob: MediaBlob::Memory(jpeg_with_rst),
    });
    builder.has_vertical_writing = true;
    // 90,000-character section => 90,001 PIDs (1 template + 90,000 chars)
    // Expected reflow-section-size = min(((90001 - 65536) / 16384) + 2, 256) = 3
    builder.sections.push(ChapterSection {
        sec_name: "c0".into(),
        story_name: "l0".into(),
        template_eid: 1000,
        cover_dims: None,
        items: vec![StoryItem::Text(TextBlock {
            eid: 1001,
            text: "あ".repeat(90_000),
            style: StyleKey::default(),
            heading_level: None,
            spans: Vec::new(),
            footnote_role: None,
            is_sidebar: false,
            is_caption: false,
        })],
        used_resources: BTreeSet::from(["e0".to_string()]),
        illustrated_triggers: Vec::new(),
        body_writing_mode_sid: None,
    });
    builder.next_eid = 1002;

    let (container, _, _) = build_reflowable_container(
        builder,
        &[],
        &[],
        &[],
        &[],
        &[],
        Vec::new(),
        &[],
        &RichEpubMetadata::default(),
        None,
        None,
        None,
        None,
        "Large JP Book",
        "Author",
        "ja-JP",
        true,
        &Uuid::new_v4().to_string(),
        None,
        false,
    );

    assert_eq!(
        find_feature_major(&container, "com.amazon.yjconversion", "yj_hdv"),
        Some(1)
    );
    assert_eq!(
        find_feature_major(
            &container,
            "com.amazon.yjconversion",
            "yj_jpg_rst_marker_present"
        ),
        Some(1)
    );
    assert_eq!(
        find_feature_major(&container, "com.amazon.yjconversion", "reflow-section-size"),
        Some(3)
    );
    assert_eq!(
        find_feature_major(&container, "SDK.Marker", "CanonicalFormat"),
        Some(1)
    );

    // JP vertical $538 keeps $560: $559 (vertical_rl) and $192: $376 (ltr)
    let doc_data = container.entities.iter().find(|e| e.ftype == 538).unwrap();
    let EntityPayload::Ion(dd_ion) = &doc_data.payload else {
        panic!("$538 must be Ion");
    };
    assert_eq!(dd_ion.field(560).and_then(IonValue::as_symbol), Some(559));
    assert_eq!(dd_ion.field(192).and_then(IonValue::as_symbol), Some(376));

    // Negative test: small image + EXIF-only 0xFF 0xD0 + small section emits none of the 3 features
    let mut spool2 = MediaSpool::new(spool_dir.join("s2.bin"));
    let mut builder2 = EpubBuilder::new(&mut spool2);
    let jpeg_exif_only = vec![
        0xFF, 0xD8, // SOI
        0xFF, 0xE1, 0x00, 0x06, 0xFF, 0xD0, 0x00, 0x00, // APP1 with fake 0xFF 0xD0
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00, // SOS
        0x12, 0x34, 0x56, // clean scan data
        0xFF, 0xD9, // EOI
    ];
    builder2.images.push(ImageAsset {
        res_name: "e0".into(),
        raw_name: "resource/rsrc0".into(),
        format_sid: 285,
        width: 1920,
        height: 1080,
        has_rst_marker: jpeg_scan_has_restart_marker(&jpeg_exif_only),
        blob: MediaBlob::Memory(jpeg_exif_only),
    });
    builder2.sections.push(ChapterSection {
        sec_name: "c0".into(),
        story_name: "l0".into(),
        template_eid: 1000,
        cover_dims: None,
        items: vec![StoryItem::Text(TextBlock {
            eid: 1001,
            text: "Short chapter".into(),
            style: StyleKey::default(),
            heading_level: None,
            spans: Vec::new(),
            footnote_role: None,
            is_sidebar: false,
            is_caption: false,
        })],
        used_resources: BTreeSet::from(["e0".to_string()]),
        illustrated_triggers: Vec::new(),
        body_writing_mode_sid: None,
    });
    builder2.next_eid = 1002;

    let (container2, _, _) = build_reflowable_container(
        builder2,
        &[],
        &[],
        &[],
        &[],
        &[],
        Vec::new(),
        &[],
        &RichEpubMetadata::default(),
        None,
        None,
        None,
        None,
        "Small Book",
        "Author",
        "en",
        false,
        &Uuid::new_v4().to_string(),
        None,
        false,
    );
    assert!(find_feature_major(&container2, "com.amazon.yjconversion", "yj_hdv").is_none());
    assert!(
        find_feature_major(
            &container2,
            "com.amazon.yjconversion",
            "yj_jpg_rst_marker_present"
        )
        .is_none()
    );
    assert!(
        find_feature_major(
            &container2,
            "com.amazon.yjconversion",
            "reflow-section-size"
        )
        .is_none()
    );
    let _ = std::fs::remove_dir_all(spool_dir);
}
