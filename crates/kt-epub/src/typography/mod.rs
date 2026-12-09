mod css_overrides;
mod draw_primitives;
mod excerpt;
mod font_engine;
mod font_glyphs_lower;
mod font_glyphs_upper;
mod inspect;
mod live_preview;
mod preview_chrome;
#[cfg(test)]
mod tests;
mod text_layout;
mod toc_parse;
mod types;

pub const PREVIEW_WIDTH: u32 = 340;
pub const PREVIEW_HEIGHT: u32 = 210;

pub use css_overrides::parse_custom_css_overrides;
pub use inspect::inspect_epub_toc_and_excerpt;
pub use kt_core::typography_config::*;
pub use live_preview::render_live_typography_preview;
pub use types::{
    CssLength, CustomCssOverrides, LiveBookExcerpt, LivePalette, LiveTextAlign,
    PreviewRenderOptions, PreviewTheme, PreviewViewport, TocEntry, default_live_excerpt, mix_rgb,
    split_drop_cap_char,
};
