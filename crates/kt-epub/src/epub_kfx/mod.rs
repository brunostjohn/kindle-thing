mod builder;
mod code_blocks;
mod compile;
mod css_parse;
mod css_sheet;
mod dom_helpers;
mod dom_walk;
mod finalize;
mod finalize_items;
mod inline_accum;
mod inline_math;
mod inline_math_walk;
mod inline_walk;
mod ion_lists_events;
mod ion_story;
mod ion_tables;
mod opf;
mod packager;
mod packager_meta;
mod packager_nav;
mod packager_sections;
mod pipeline;
mod style_key;
mod tables_media;
mod text_emit;
mod toc;
mod types;

#[cfg(test)]
mod tests;

pub use compile::{
    EpubCompileOverrides, compile_epub_to_kfx_with_overrides, compile_epub_to_kfx_with_sidecars,
};

use crate::epub_rich::FontFaceSpec;
use css_sheet::CssSheet;
use rustc_hash::FxHashMap;

type TargetMap = FxHashMap<String, (Option<i64>, FxHashMap<String, i64>)>;
type CssCache = FxHashMap<String, (CssSheet, Vec<FontFaceSpec>)>;

const MAX_CONTENT_FRAGMENT_SIZE: usize = 8192;
const SID_RAW_MEDIA: u32 = 417;
const SID_RAW_FONT: u32 = 418;
const SID_ENTITY_MAP: u32 = 419;
