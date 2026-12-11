use super::*;
use crate::typography_config::{ReadingPreset, TypographyConfig};
use std::path::PathBuf;

#[test]
fn defaults_and_round_trip_persistence() {
    let root = std::env::temp_dir().join(format!("kindle-thing-settings-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();

    let defaults = Settings::load(&root).unwrap();
    assert_eq!(defaults.spread_mode, SpreadMode::Keep);
    assert_eq!(defaults.series_title_format, SeriesTitleFormat::SortOnly);
    assert!(defaults.crop_margins);
    assert!(defaults.slice_webtoons);
    assert!(defaults.rainbow_eraser);
    assert!(defaults.clean_scans);
    assert!(defaults.auto_stitch_spreads);
    assert_eq!(defaults.comic_upscale, ComicUpscale::Auto);
    assert!(defaults.auto_detect_pdf_comics);

    assert_eq!(PdfMode::PrintReplica.as_str(), "print_replica");
    assert_eq!(PdfMode::Reflow.as_str(), "reflow");
    assert_eq!(PdfMode::Comic.as_str(), "comic");
    assert_eq!(PdfMode::PrintReplica.label(), "Print Replica");
    assert_eq!(PdfMode::Reflow.label(), "Reflowable");
    assert_eq!(PdfMode::Comic.label(), "Comic");
    assert_eq!(
        serde_json::from_str::<PdfMode>("\"print_replica\"").unwrap(),
        PdfMode::PrintReplica
    );
    assert_eq!(
        serde_json::from_str::<PdfMode>("\"reflow\"").unwrap(),
        PdfMode::Reflow
    );
    assert_eq!(
        serde_json::from_str::<PdfMode>("\"comic\"").unwrap(),
        PdfMode::Comic
    );

    let updated = Settings {
        settings_version: CURRENT_SETTINGS_VERSION,
        spread_mode: SpreadMode::Split,
        crop_margins: false,
        slice_webtoons: true,
        rainbow_eraser: false,
        clean_scans: false,
        one_bit_bw: true,
        four_bit_png: true,
        smart_bw_compression: false,
        smart_compression_profile: SmartCompressionProfile::Compact,
        ink_weight: InkWeight::Bold,
        comic_upscale: ComicUpscale::Ai,
        comic_ai_model: ComicAiModel::Waifu2x,
        color_profile: ColorProfile::Hyper,
        local_contrast: false,
        auto_deskew: false,
        auto_stitch_spreads: true,
        panel_mode: ComicPanelMode::GuidedView,
        facing_pages: false,
        webtoon_scroll: true,
        hdv_tiles: true,
        thumbnails: false,
        auto_contrast: true,
        comic_sharpen: ComicSharpen::Medium,
        comic_gamma_pct: 85,
        kindle_model: KindleModel::Colorsoft,
        series_title_format: SeriesTitleFormat::PrefixSeries,
        device_folder_layout: DeviceFolderLayout::ByAuthorSeries,
        pdf_reflow: true,
        auto_detect_pdf_comics: false,
        auto_generate_covers: false,
        generate_xray: false,
        generate_wordwise: true,
        wordwise_difficulty: 3,
        device_profiles: vec![KindleDeviceProfile {
            id: "prof-1".into(),
            serial: "G0920X0123456789".into(),
            display_name: "Colorsoft".into(),
            kindle_model: KindleModel::Colorsoft,
            folder_layout: DeviceFolderLayout::BySeries,
            compress: true,
            rainbow_eraser: true,
            one_bit_bw: false,
            four_bit_png: true,
            color_profile: ColorProfile::Vivid,
            auto_stitch_spreads: true,
            series_title_format: SeriesTitleFormat::PrefixSeries,
            last_seen_epoch_ms: 1_700_000_000_000,
        }],
        typography: TypographyConfig::from_preset(ReadingPreset::Novel),
        typography_presets: vec![SavedTypographyPreset::new(
            "Classic Novel",
            TypographyConfig::from_preset(ReadingPreset::Novel),
        )],
        calibre_library_path: Some(PathBuf::from("/tmp/Calibre Library")),
        zlib_domain: "https://z-lib.by".to_owned(),
        zlib_email: "reader@example.com".to_owned(),
        max_parallel_downloads: 4,
    };
    updated.save(&root).unwrap();
    let reloaded = Settings::load(&root).unwrap();
    assert_eq!(reloaded, updated);
    let pid = &reloaded.typography_presets[0].id;
    assert_eq!(
        reloaded.typography_for_preset(Some(pid)).preset,
        ReadingPreset::Novel
    );
    assert!(reloaded.typography_for_preset(None).is_noop());

    std::fs::write(
        root.join("settings.json"),
        r#"{"spread_mode":"rotate","crop_margins":false,"hdv_tiles":false,"webtoon_scroll":false,"auto_contrast":false}"#,
    )
    .unwrap();
    let legacy = Settings::load(&root).unwrap();
    assert_eq!(legacy.spread_mode, SpreadMode::Rotate);
    assert_eq!(legacy.series_title_format, SeriesTitleFormat::SortOnly);
    assert!(!legacy.crop_margins);
    assert_eq!(legacy.panel_mode, ComicPanelMode::VirtualPanels);
    assert!(legacy.facing_pages);
    assert!(legacy.webtoon_scroll);
    assert!(legacy.hdv_tiles);
    assert_eq!(legacy.settings_version, CURRENT_SETTINGS_VERSION);
    assert!(legacy.thumbnails);
    assert!(legacy.auto_contrast);
    assert!(legacy.clean_scans);
    assert!(legacy.auto_stitch_spreads);
    assert_eq!(legacy.comic_upscale, ComicUpscale::Auto);
    assert!(legacy.auto_detect_pdf_comics);
    assert!(legacy.typography.is_noop());

    let explicit_off = Settings {
        webtoon_scroll: false,
        hdv_tiles: false,
        auto_contrast: false,
        auto_stitch_spreads: false,
        comic_upscale: ComicUpscale::Fast,
        ..Settings::default()
    };
    explicit_off.save(&root).unwrap();
    let reloaded_off = Settings::load(&root).unwrap();
    assert!(!reloaded_off.webtoon_scroll);
    assert!(!reloaded_off.hdv_tiles);
    assert!(!reloaded_off.auto_contrast);
    assert!(!reloaded_off.auto_stitch_spreads);
    assert_eq!(reloaded_off.comic_upscale, ComicUpscale::Fast);

    assert_eq!(
        KindleModel::detect_from_device_info("Kindle Scribe Colorsoft", None, None, None),
        Some(KindleModel::ScribeColorsoft)
    );
    assert_eq!(KindleModel::ScribeColorsoft.dimensions(), (1980, 2640));
    assert!(KindleModel::ScribeColorsoft.is_color());

    assert_eq!(KindleModel::Scribe11.dimensions(), (1980, 2640));
    assert!(!KindleModel::Scribe11.is_color());
    assert_eq!(
        KindleModel::detect_from_device_info(
            "Kindle Scribe",
            None,
            Some(0x9981),
            Some("G6G4XXXXXXXXXXXX"),
        ),
        Some(KindleModel::Scribe11)
    );
    assert_eq!(
        KindleModel::detect_from_device_info(
            "Kindle",
            None,
            Some(0x9981),
            Some("G6G4XXXXXXXXXXXX"),
        ),
        Some(KindleModel::Scribe11)
    );
    assert_eq!(
        KindleModel::detect_from_device_info(
            "Kindle Scribe",
            None,
            Some(0x9981),
            Some("G8S1XXXXXXXXXXXX"),
        ),
        Some(KindleModel::Scribe)
    );
    assert_eq!(
        KindleModel::detect_from_device_info("Kindle Scribe", None, Some(0x9981), None),
        Some(KindleModel::Scribe)
    );
    assert_eq!(
        KindleModel::detect_from_device_info(
            "Kindle Scribe Colorsoft",
            None,
            None,
            Some("G6G4XXXXXXXXXXXX"),
        ),
        Some(KindleModel::ScribeColorsoft)
    );
    assert_eq!(
        serde_json::from_str::<KindleModel>("\"scribe\"").unwrap(),
        KindleModel::Scribe
    );
    assert_eq!(
        serde_json::from_str::<KindleModel>("\"scribe_11\"").unwrap(),
        KindleModel::Scribe11
    );
    assert_eq!(KindleModel::Scribe11.as_str(), "scribe_11");

    assert_eq!(
        KindleModel::detect_from_device_info("Kindle Paperwhite", None, Some(0x9980), None),
        Some(KindleModel::Paperwhite12)
    );
    assert_eq!(
        KindleModel::detect_from_device_info(
            "Kindle Paperwhite",
            Some("Kindle 5.12.2 (Paperwhite 11th Gen)"),
            None,
            None,
        ),
        Some(KindleModel::Paperwhite11)
    );

    let folders = DeviceFolderLayout::ByAuthorSeries.subfolders("CON", "AUX");
    assert_eq!(folders.len(), 2);
    assert!(!folders[0].eq_ignore_ascii_case("CON"));
    assert!(!folders[1].eq_ignore_ascii_case("AUX"));

    // Semicolons split co-authors (primary author folder), never series titles like "Steins;Gate".
    let sg = DeviceFolderLayout::ByAuthorSeries
        .subfolders("Yomi Sarachi; 5pb.; Nitroplus", "Steins;Gate");
    assert_eq!(sg, vec!["Yomi Sarachi", "SteinsGate"]);

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn device_profile_upsert_apply_and_delete_round_trip() {
    let mut settings = Settings {
        kindle_model: KindleModel::ScribeColorsoft,
        device_folder_layout: DeviceFolderLayout::BySeries,
        rainbow_eraser: true,
        one_bit_bw: false,
        auto_stitch_spreads: true,
        series_title_format: SeriesTitleFormat::PrefixSeries,
        ..Settings::default()
    };

    let p1 = settings
        .upsert_profile_from_current("G001TESTCOLOR", "My Colorsoft", None)
        .expect("profile should save");
    assert_eq!(p1.display_name, "My Colorsoft");
    assert_eq!(p1.kindle_model, KindleModel::ScribeColorsoft);
    assert!(settings.find_profile_by_serial("g001testcolor").is_some());

    settings.kindle_model = KindleModel::Paperwhite12;
    settings.device_folder_layout = DeviceFolderLayout::ByAuthor;
    settings.rainbow_eraser = false;
    settings.one_bit_bw = true;
    settings.auto_stitch_spreads = false;
    settings.series_title_format = SeriesTitleFormat::SortOnly;
    let p2 = settings
        .upsert_profile_from_current("G002TESTPW12", "Bedside PW12", None)
        .expect("second profile should save");
    assert_eq!(settings.device_profiles.len(), 2);

    let applied = settings.apply_device_profile("g001testcolor");
    assert_eq!(applied.as_deref(), Some("My Colorsoft"));
    assert_eq!(settings.kindle_model, KindleModel::ScribeColorsoft);
    assert_eq!(settings.device_folder_layout, DeviceFolderLayout::BySeries);
    assert!(settings.rainbow_eraser);
    assert!(!settings.one_bit_bw);
    assert!(settings.auto_stitch_spreads);
    assert_eq!(
        settings.series_title_format,
        SeriesTitleFormat::PrefixSeries
    );

    settings.auto_stitch_spreads = false;
    let p1_updated = settings
        .upsert_profile_from_current("G001TESTCOLOR", "Desk Colorsoft", None)
        .unwrap();
    assert_eq!(p1_updated.id, p1.id);
    assert_eq!(settings.device_profiles.len(), 2);
    assert_eq!(p1_updated.display_name, "Desk Colorsoft");
    assert!(!p1_updated.auto_stitch_spreads);

    assert!(settings.delete_device_profile(&p2.id));
    assert_eq!(settings.device_profiles.len(), 1);
    assert!(!settings.delete_device_profile("nonexistent"));
}
