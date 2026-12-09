use super::synth_preview::render_live_preview_jpeg;
use crate::typography::*;
use crate::typography::{PREVIEW_HEIGHT, PREVIEW_WIDTH};
use image::Rgb;
use std::collections::HashSet;

#[test]
fn default_config_is_noop_and_emits_empty_css() {
    let cfg = TypographyConfig::default();
    assert_eq!(cfg.preset, ReadingPreset::Publisher);
    assert_eq!(cfg.line_height_pct, 0);
    assert_eq!(cfg.paragraph_spacing_pct, 0);
    assert_eq!(cfg.paragraph_indent_pct, 0);
    assert!(!cfg.drop_caps);
    assert_eq!(cfg.justify_text, None);
    assert_eq!(cfg.letter_spacing_milli_em, 0);
    assert_eq!(cfg.code_font_scale_pct, DEFAULT_CODE_SCALE_PCT);
    assert!(cfg.custom_css.is_empty());
    assert!(cfg.is_noop());
    assert!(cfg.build_override_css().is_empty());

    // Whitespace-only custom CSS is still a no-op
    let ws = TypographyConfig {
        custom_css: "   \n\t  ".to_owned(),
        ..Default::default()
    };
    assert!(ws.is_noop());
    assert!(ws.build_override_css().is_empty());

    // Matches from_preset(Publisher)
    assert_eq!(TypographyConfig::from_preset(ReadingPreset::Publisher), cfg);
}

#[test]
fn every_preset_emits_expected_css_distinct_fingerprints_and_valid_jpeg_preview() {
    let mut fingerprints = HashSet::new();
    let mut previews = Vec::new();

    for &preset in ReadingPreset::all() {
        assert!(!preset.as_str().is_empty());
        assert!(!preset.label().is_empty());
        assert!(!preset.description().is_empty());

        let cfg = TypographyConfig::from_preset(preset);
        let css = cfg.build_override_css();
        let fp = cfg.fingerprint();
        assert!(
            fingerprints.insert(fp.clone()),
            "duplicate fingerprint {fp} for preset {preset:?}"
        );

        if preset == ReadingPreset::Publisher {
            assert!(cfg.is_noop());
            assert!(css.is_empty());
        } else {
            assert!(!cfg.is_noop());
            assert!(!css.is_empty(), "preset {preset:?} must emit non-empty CSS");
        }

        let jpg = render_live_preview_jpeg(&cfg).unwrap();
        assert!(
            jpg.starts_with(&[0xFF, 0xD8, 0xFF]),
            "preset {preset:?} preview must be valid JPEG"
        );
        let decoded = image::load_from_memory(&jpg).unwrap();
        assert_eq!(
            (decoded.width(), decoded.height()),
            (PREVIEW_WIDTH, PREVIEW_HEIGHT)
        );
        previews.push((preset, jpg));
    }

    assert_eq!(fingerprints.len(), ReadingPreset::all().len());
    // Distinct presets should yield distinct rendered preview pixels
    let novel_jpg = &previews
        .iter()
        .find(|(p, _)| *p == ReadingPreset::Novel)
        .unwrap()
        .1;
    let tech_jpg = &previews
        .iter()
        .find(|(p, _)| *p == ReadingPreset::Technical)
        .unwrap()
        .1;
    assert_ne!(novel_jpg, tech_jpg);
}

#[test]
fn preset_css_rules_match_specifications_and_are_kfx_compatible() {
    let novel = TypographyConfig::from_preset(ReadingPreset::Novel).build_override_css();
    assert!(novel.contains("line-height: 1.5;"));
    assert!(novel.contains("text-indent: 1.2em;"));
    assert!(novel.contains("margin-bottom: 0.15em;"));
    assert!(novel.contains("text-align: justify;"));
    assert!(novel.contains("p.chapter-lead::first-letter"));
    assert!(novel.contains("float: left;"));
    assert!(novel.contains("font-size: 3em;"));

    let modern = TypographyConfig::from_preset(ReadingPreset::Modern).build_override_css();
    assert!(modern.contains("line-height: 1.55;"));
    assert!(modern.contains("text-indent: 0;"));
    assert!(modern.contains("margin-bottom: 0.65em;"));
    assert!(modern.contains("text-align: left;"));
    assert!(!modern.contains("first-letter"));

    let compact = TypographyConfig::from_preset(ReadingPreset::Compact).build_override_css();
    assert!(compact.contains("line-height: 1.32;"));
    assert!(compact.contains("text-indent: 1em;"));
    assert!(compact.contains("margin-bottom: 0.2em;"));
    assert!(compact.contains("font-size: 0.92em;"));
    assert!(compact.contains("font-size: 0.85em;"));

    let accessible = TypographyConfig::from_preset(ReadingPreset::Accessible).build_override_css();
    assert!(accessible.contains("line-height: 1.75;"));
    assert!(accessible.contains("margin-bottom: 0.85em;"));
    assert!(accessible.contains("letter-spacing: 0.03em;"));
    assert!(accessible.contains("text-align: left;"));
    assert!(accessible.contains("hyphens: none;"));
    assert!(!accessible.contains("first-letter"));

    let technical = TypographyConfig::from_preset(ReadingPreset::Technical).build_override_css();
    assert!(technical.contains("line-height: 1.5;"));
    assert!(technical.contains("margin-bottom: 0.55em;"));
    assert!(technical.contains("font-size: 0.88em;"));
    assert!(technical.contains("font-family: monospace;"));
    assert!(technical.contains("border: 0.8pt solid #c8c8c8;"));
    assert!(technical.contains("padding: 6pt 8pt;"));
    assert!(technical.contains("text-align: left;"));
}

#[test]
fn numeric_overrides_clamp_cleanly() {
    let extreme = TypographyConfig {
        preset: ReadingPreset::Publisher,
        line_height_pct: 400,
        paragraph_spacing_pct: 999,
        paragraph_indent_pct: 999,
        drop_caps: false,
        justify_text: Some(true),
        letter_spacing_milli_em: 999,
        code_font_scale_pct: 20,
        custom_css: String::new(),
    };
    let css = extreme.build_override_css();
    assert!(css.contains("line-height: 2.2;"));
    assert!(css.contains("margin-bottom: 1.5em;"));
    assert!(css.contains("text-indent: 2.5em;"));
    assert!(css.contains("letter-spacing: 0.25em;"));
    assert!(css.contains("font-size: 0.7em;"));

    let low_lh = TypographyConfig {
        line_height_pct: 50,
        code_font_scale_pct: 200,
        ..Default::default()
    };
    let css_low = low_lh.build_override_css();
    assert!(css_low.contains("line-height: 1.1;"));
    assert!(css_low.contains("font-size: 1.15em;"));
}

#[test]
fn custom_css_is_sanitized_and_capped_at_32_kib_safely() {
    let dirty = concat!(
        "\0\x07</STYLE><script>alert(1)</script>\r\n",
        "@IMPORT url(\"https://evil.example/track.css\");\r\n",
        "p { color: #222; width: expression(alert(1)); background: url(javascript:alert(1)); }\n",
        "div > p { margin-bottom: 0.5em; behavior: url(x.htc); }\n",
        "/* safe comment */\n"
    );
    let clean = sanitize_custom_css(dirty);
    assert!(!clean.contains('\0'));
    assert!(!clean.contains('\x07'));
    assert!(!clean.contains('\r'));
    assert!(!clean.to_ascii_lowercase().contains("</style"));
    assert!(!clean.to_ascii_lowercase().contains("<script"));
    assert!(!clean.to_ascii_lowercase().contains("alert(1)"));
    assert!(!clean.to_ascii_lowercase().contains("@import"));
    assert!(!clean.to_ascii_lowercase().contains("expression("));
    assert!(!clean.to_ascii_lowercase().contains("javascript:"));
    assert!(!clean.to_ascii_lowercase().contains("behavior:"));
    assert!(clean.contains("p { color: #222;"));
    assert!(clean.contains("div > p { margin-bottom: 0.5em;"));
    assert!(clean.contains("/* safe comment */"));

    // Nested reassembly, comment/whitespace bypasses, protocol-relative URLs,
    // and preservation of `scroll-behavior: smooth;`
    let tricky = concat!(
        "</st</style>yle><scr<script>ipt>alert(2)</script>",
        "a { background: url( /*x*/ //evil.example/a.png ); ",
        "width: expression /*x*/ (alert(3)); ",
        "behavior /*x*/ : url(bad.htc); ",
        "scroll-behavior: smooth; }"
    );
    let clean_tricky = sanitize_custom_css(tricky);
    assert!(!clean_tricky.to_ascii_lowercase().contains("</style"));
    assert!(!clean_tricky.to_ascii_lowercase().contains("<script"));
    assert!(!clean_tricky.to_ascii_lowercase().contains("evil.example"));
    assert!(!clean_tricky.to_ascii_lowercase().contains("expression"));
    assert!(!clean_tricky.to_ascii_lowercase().contains("bad.htc"));
    assert!(clean_tricky.contains("scroll-behavior: smooth;"));

    // Truncation cap at 32 KiB including multi-byte UTF-8 right on the boundary
    let prefix = "p { color: #111; } /* ";
    let mut oversized = String::from(prefix);
    while oversized.len() < MAX_CUSTOM_CSS_BYTES - 1 {
        oversized.push('a');
    }
    oversized.push_str("日本語テスト—extra trailing bytes that must be truncated");
    assert!(oversized.len() > MAX_CUSTOM_CSS_BYTES);

    let capped = sanitize_custom_css(&oversized);
    assert!(capped.len() <= MAX_CUSTOM_CSS_BYTES);
    assert!(capped.len() >= MAX_CUSTOM_CSS_BYTES - 4);
    assert!(capped.starts_with(prefix));

    // Verify custom_css is appended after preset rules
    let mut cfg = TypographyConfig::from_preset(ReadingPreset::Modern);
    cfg.custom_css = "h1 { text-align: center; }".to_owned();
    let combined = cfg.build_override_css();
    let p_pos = combined.find("p {").unwrap();
    let custom_pos = combined.find("h1 { text-align: center; }").unwrap();
    assert!(custom_pos > p_pos);
}

#[test]
fn serde_round_trip_and_missing_field_defaults() {
    let from_empty: TypographyConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(from_empty, TypographyConfig::default());
    assert!(from_empty.is_noop());

    let partial: TypographyConfig =
        serde_json::from_str(r#"{"preset":"technical","drop_caps":true}"#).unwrap();
    assert_eq!(partial.preset, ReadingPreset::Technical);
    assert!(partial.drop_caps);
    assert_eq!(partial.code_font_scale_pct, DEFAULT_CODE_SCALE_PCT);
    assert_eq!(partial.justify_text, None);
    assert!(partial.custom_css.is_empty());

    for &preset in ReadingPreset::all() {
        let mut cfg = TypographyConfig::from_preset(preset);
        if preset != ReadingPreset::Publisher {
            cfg.custom_css = "blockquote { font-style: italic; }".to_owned();
        }
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(json.contains(&format!("\"{}\"", preset.as_str())));
        let decoded: TypographyConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, cfg);
    }
}

#[test]
fn preview_viewport_and_theme_metadata_defaults_and_serde() {
    assert_eq!(PreviewViewport::default(), PreviewViewport::Paperwhite);
    assert_eq!(PreviewViewport::all().len(), 3);
    assert_eq!(PreviewViewport::Paperwhite.canvas_size(), (420, 560));
    assert_eq!(PreviewViewport::Scribe.canvas_size(), (465, 620));
    assert_eq!(PreviewViewport::Basic.canvas_size(), (390, 526));
    for &vp in PreviewViewport::all() {
        assert!(!vp.label().is_empty());
        let json = serde_json::to_string(&vp).unwrap();
        let decoded: PreviewViewport = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, vp);
    }

    assert_eq!(PreviewTheme::default(), PreviewTheme::EInkLight);
    assert_eq!(PreviewTheme::all().len(), 3);
    for &theme in PreviewTheme::all() {
        assert!(!theme.label().is_empty());
        let json = serde_json::to_string(&theme).unwrap();
        let decoded: PreviewTheme = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, theme);
    }

    let opts = PreviewRenderOptions::default();
    assert_eq!(opts.viewport, PreviewViewport::Paperwhite);
    assert_eq!(opts.theme, PreviewTheme::EInkLight);
    assert_eq!(opts.font_scale_pct, 100);
    assert!(opts.custom_excerpt.is_none());
}

#[test]
fn live_preview_renders_all_viewports_themes_scales_and_presets() {
    let cfg = TypographyConfig::from_preset(ReadingPreset::Novel);

    for &viewport in PreviewViewport::all() {
        for &theme in PreviewTheme::all() {
            let opts = PreviewRenderOptions {
                viewport,
                theme,
                font_scale_pct: 100,
                custom_excerpt: None,
            };
            let img = render_live_typography_preview(&cfg, &opts);
            assert_eq!((img.width(), img.height()), viewport.canvas_size());

            let expected_paper = match theme {
                PreviewTheme::EInkLight => Rgb([0xF4, 0xF3, 0xEE]),
                PreviewTheme::EInkWarm => Rgb([0xF3, 0xE7, 0xD0]),
                PreviewTheme::EInkDark => Rgb([0x14, 0x14, 0x14]),
            };
            assert_eq!(*img.get_pixel(4, 4), expected_paper);
            assert!(
                img.pixels().any(|&px| px != expected_paper),
                "preview for {viewport:?}/{theme:?} must not be blank"
            );
        }
    }

    let base_opts = PreviewRenderOptions::default();
    let img_50 = render_live_typography_preview(
        &cfg,
        &PreviewRenderOptions {
            font_scale_pct: 50,
            ..base_opts.clone()
        },
    );
    let img_75 = render_live_typography_preview(
        &cfg,
        &PreviewRenderOptions {
            font_scale_pct: 75,
            ..base_opts.clone()
        },
    );
    let img_100 = render_live_typography_preview(&cfg, &base_opts);
    let img_150 = render_live_typography_preview(
        &cfg,
        &PreviewRenderOptions {
            font_scale_pct: 150,
            ..base_opts.clone()
        },
    );
    let img_220 = render_live_typography_preview(
        &cfg,
        &PreviewRenderOptions {
            font_scale_pct: 220,
            ..base_opts.clone()
        },
    );
    assert_eq!(img_50.as_raw(), img_75.as_raw());
    assert_eq!(img_150.as_raw(), img_220.as_raw());
    assert_ne!(img_75.as_raw(), img_100.as_raw());
    assert_ne!(img_100.as_raw(), img_150.as_raw());

    let novel_img = render_live_typography_preview(
        &TypographyConfig::from_preset(ReadingPreset::Novel),
        &base_opts,
    );
    let tech_img = render_live_typography_preview(
        &TypographyConfig::from_preset(ReadingPreset::Technical),
        &base_opts,
    );
    let access_img = render_live_typography_preview(
        &TypographyConfig::from_preset(ReadingPreset::Accessible),
        &base_opts,
    );
    assert_ne!(novel_img.as_raw(), tech_img.as_raw());
    assert_ne!(tech_img.as_raw(), access_img.as_raw());

    let mut big_code = TypographyConfig::from_preset(ReadingPreset::Technical);
    big_code.code_font_scale_pct = 115;
    let big_code_img = render_live_typography_preview(&big_code, &base_opts);
    assert_ne!(tech_img.as_raw(), big_code_img.as_raw());
}

#[test]
fn live_preview_applies_custom_css_overrides_in_real_time() {
    let opts = PreviewRenderOptions::default();
    let baseline = render_live_typography_preview(&TypographyConfig::default(), &opts);

    let css_cases = [
        "p { line-height: 2.0; }",
        "p { text-indent: 2.4em; }",
        "p { margin-bottom: 1.4em; }",
        "p { text-align: right; }",
        "p { letter-spacing: 0.12em; }",
        "p { font-size: 1.35em; }",
        "p { color: #882211; }",
        "body { background-color: #18222c; color: #eceff4; }",
        "body { margin-left: 12%; margin-right: 12%; }",
    ];

    for css in css_cases {
        let cfg = TypographyConfig {
            custom_css: css.to_owned(),
            ..Default::default()
        };
        let rendered = render_live_typography_preview(&cfg, &opts);
        assert_ne!(
            rendered.as_raw(),
            baseline.as_raw(),
            "custom CSS `{css}` must visibly update the live preview"
        );
    }

    let unclosed_cfg = TypographyConfig {
        custom_css: "body { background-color: #223344; color: #f5f5f0;".to_owned(),
        ..Default::default()
    };
    let unclosed_img = render_live_typography_preview(&unclosed_cfg, &opts);
    assert_eq!(*unclosed_img.get_pixel(4, 4), Rgb([0x22, 0x33, 0x44]));

    let bare_cfg = TypographyConfig {
        custom_css: "background-color: #efe2cc; line-height: 1.9;".to_owned(),
        ..Default::default()
    };
    let bare_img = render_live_typography_preview(&bare_cfg, &opts);
    assert_eq!(*bare_img.get_pixel(4, 4), Rgb([0xEF, 0xE2, 0xCC]));

    let parsed = parse_custom_css_overrides(
        "p.chapter-lead::first-letter { font-size: 3em; line-height: 0.85; }",
    );
    assert!(parsed.font_size_mult.is_none());
    assert!(parsed.line_height.is_none());
}
