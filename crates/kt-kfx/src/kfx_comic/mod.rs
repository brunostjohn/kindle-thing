mod blob_dedup;
mod media_pack;
mod metadata;
mod navigation;
mod page_nodes;
mod plan_and_derive;
mod popup_cards;
mod popup_render;
mod sections;
mod styles;
mod writer;

#[cfg(test)]
mod tests;

pub use kt_media::tiles::*;
pub use writer::{write_comic_kfx_with_options, write_comic_kfx_with_options_cancellable};

use crate::kfx::KfxEntity;
use kt_core::settings::{ComicPanelMode, Settings};
use kt_ion::{IonEncoder, IonValue, SID_VERSION, SymbolTable};
use kt_media::{
    images::MediaBlob,
    panels::{DetectedPanel, PanelRect},
};
use rustc_hash::FxHashMap;

pub(super) const SID_RAW_MEDIA: u32 = 417;
pub(super) const SID_ENTITY_MAP: u32 = 419;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpreadSide {
    Single,
    Left,
    Right,
    Center,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComicTextPopup {
    pub ordinal: u32,
    pub source_rect: PanelRect,
    pub popup_rect: PanelRect,
    pub text: String,
    pub font_size_pt: u16,
    pub bg_argb: u32,
    pub fg_argb: u32,
}

#[derive(Clone, Debug, Default)]
pub struct ComicPageAnnotations {
    pub panels: Vec<DetectedPanel>,
    pub backdrop_argb: Option<u32>,
    pub backdrop_opacity_pct: Option<u8>,
    pub popups: Vec<ComicTextPopup>,
    pub spread_side: Option<SpreadSide>,
    /// Optional reflowable text for this fixed-layout page (enables Switchable Dual Reading Order
    /// `$351`/`$701`/`$702` ONLY when `ComicKfxOptions::is_magazine` is `true`).
    pub reflow_text: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ComicExtraMetadata {
    pub language: Option<String>,
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub issue_date: Option<String>,
    pub illustrator: Option<String>,
    pub title_pronunciation: Option<String>,
    pub author_pronunciation: Option<String>,
    pub series_name: Option<String>,
    pub series_position: Option<String>,
    pub sort_title: Option<String>,
    pub author_sort: Option<String>,
    pub tags: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ComicKfxOptions {
    pub panel_mode: ComicPanelMode,
    pub facing_pages: bool,
    pub webtoon_scroll: bool,
    pub hdv_tiles: bool,
    pub hdv_tile_threshold: u32,
    pub hdv_tile_size: u32,
    pub hdv_tile_padding: u32,
    pub thumbnails: bool,
    #[allow(dead_code)]
    pub auto_crop: bool,
    #[allow(dead_code)]
    pub max_crop_pct: f64,
    pub auto_contrast: bool,
    pub page_annotations: Vec<ComicPageAnnotations>,
    pub extra_metadata: ComicExtraMetadata,
    /// Optional custom cover JPEG bytes to embed as the book's `cover_image` resource (`e_cover`)
    /// inside the KFX container instead of defaulting to page 0 (`e0`).
    pub custom_cover_jpeg: Option<Vec<u8>>,
    /// Emit Kindle Magazine (`MAGZ` + `periodicals_generation_V2`) switchable dual reading orders
    /// (`$351` reflowable + `$701` fixed-layout + `$702` switch map) when `reflow_text` page
    /// annotations are present. Defaults to `false` because regular `PDOC`/`EBOK` fixed-layout
    /// books must emit a single `$351 default` reading order containing the illustrated plates.
    pub is_magazine: bool,
}

impl Default for ComicKfxOptions {
    fn default() -> Self {
        Self {
            panel_mode: ComicPanelMode::VirtualPanels,
            facing_pages: true,
            webtoon_scroll: false,
            hdv_tiles: false,
            hdv_tile_threshold: 1920,
            hdv_tile_size: 512,
            hdv_tile_padding: 4,
            thumbnails: true,
            auto_crop: false,
            max_crop_pct: 5.0,
            auto_contrast: false,
            page_annotations: Vec::new(),
            extra_metadata: ComicExtraMetadata::default(),
            custom_cover_jpeg: None,
            is_magazine: false,
        }
    }
}

impl ComicKfxOptions {
    #[allow(dead_code)]
    pub fn from_settings(settings: &Settings, panel_mode: ComicPanelMode) -> Self {
        let facing = settings.facing_pages && !settings.webtoon_scroll;
        Self {
            panel_mode,
            facing_pages: facing,
            webtoon_scroll: settings.webtoon_scroll,
            hdv_tiles: settings.hdv_tiles,
            thumbnails: settings.thumbnails,
            auto_crop: settings.crop_margins,
            auto_contrast: settings.auto_contrast,
            ..Default::default()
        }
    }

    /// Plain 1:1 fixed-layout comic options matching legacy single-page tests.
    pub fn plain_single_pages() -> Self {
        Self {
            panel_mode: ComicPanelMode::Off,
            facing_pages: false,
            webtoon_scroll: false,
            hdv_tiles: false,
            thumbnails: false,
            auto_crop: false,
            auto_contrast: false,
            ..Default::default()
        }
    }
}

pub(super) struct PageDerivedAssets {
    pub(super) panels: Vec<DetectedPanel>,
    pub(super) backdrop_argb: u32,
    pub(super) backdrop_opacity_pct: u8,
    pub(super) thumbnail_jpeg: Option<(MediaBlob, u32, u32)>,
    pub(super) hdv_tiles: Option<HdvTiledPage>,
}

/// Deduplication key for top-level Amazon Guided View & Text Popup `$157` style fragments (`s_gv_N`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct GvStyleKey {
    pub(super) top: i64,
    pub(super) left: i64,
    pub(super) width: i64,
    pub(super) height: i64,
    pub(super) clip: bool,
    /// Optional `($70 fill_color, $72 fill_opacity_pct)` pair:
    /// - Backdrop box: `Some((0, 100))` -> `$70: 0`, `$72: 1`
    pub(super) fill: Option<(u32, u8)>,
}

pub(super) enum SectionPlan {
    Single {
        page_idx: usize,
        is_dps: bool,
    },
    /// True Amazon KFX facing-page spread (`$156: $438 facing_page` on `$260` with NO `$66`/`$67`/`$140`,
    /// and EXACTLY TWO `$156: $326 scale_fit` child containers in the `$259` storyline).
    /// Renders 1 full-screen scaled page per turn in portrait and 2 facing pages side-by-side in landscape.
    FacingPair {
        first_idx: usize,
        second_idx: usize,
    },
}

pub(super) struct ResourceIds {
    pub(super) resource_ids: Vec<u32>,
    pub(super) raw_ids: Vec<u32>,
    pub(super) hdv_res_ids: Vec<Option<u32>>,
    pub(super) thumb_res_ids: Vec<Option<u32>>,
    pub(super) thumb_raw_ids: Vec<Option<u32>>,
}

pub(super) struct ComicFlags {
    pub(super) rtl: bool,
    pub(super) has_facing_spread: bool,
    pub(super) has_dps: bool,
    pub(super) has_text_popups: bool,
    pub(super) has_guided_view_panels: bool,
    pub(super) has_hdv_tiles: bool,
    pub(super) has_hdv_overlapped_tiles: bool,
    pub(super) has_thumbnails: bool,
    pub(super) has_dual_reading_order: bool,
}

pub(super) struct ComicBuildCtx {
    pub(super) symtab: SymbolTable,
    pub(super) entities: Vec<KfxEntity>,
    pub(super) contains: Vec<IonValue>,
    pub(super) dependencies: Vec<IonValue>,
    pub(super) gv_style_map: FxHashMap<GvStyleKey, u32>,
    pub(super) backdrop_style_map: FxHashMap<(u32, u8), u32>,
    pub(super) next_eid: i64,
    pub(super) has_jpeg_rst_marker: bool,
    pub(super) ion_enc: IonEncoder,
}

impl ComicBuildCtx {
    pub(super) fn alloc_eid(&mut self) -> i64 {
        let e = self.next_eid;
        self.next_eid += 1;
        e
    }

    /// Pre-encode a finished Ion entity to compact binary bytes immediately so multi-thousand-page
    /// comics never hold tens of thousands of boxed `IonValue` ASTs in RAM simultaneously.
    pub(super) fn push_encoded_ion(&mut self, ftype: u32, fid: Option<u32>, value: &IonValue) {
        let encoded = self.ion_enc.encode_doc(value);
        self.entities.push(KfxEntity {
            ftype,
            fid,
            payload: crate::kfx::EntityPayload::EncodedIon(encoded),
        });
    }
}

pub(super) fn feature_entry(ns: &str, name: &str, major: i128, minor: i128) -> IonValue {
    IonValue::Struct(vec![
        (586, IonValue::String(ns.into())),
        (492, IonValue::String(name.into())),
        (
            589,
            IonValue::Struct(vec![(
                SID_VERSION,
                IonValue::Struct(vec![
                    (587, IonValue::Int(major)),
                    (588, IonValue::Int(minor)),
                ]),
            )]),
        ),
    ])
}
