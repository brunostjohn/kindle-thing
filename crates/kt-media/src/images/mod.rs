mod analyze;
mod color_png;
mod color_png_map;
mod cover_enhance;
mod covers;
mod discovery;
mod encode;
mod four_bit;
mod jpeg_inspect;
mod one_bit;
mod page_decode;
mod page_luma;
mod page_rgb;
mod palette_bw;
mod pipeline;
mod pipeline_io;
mod pipeline_stream;
mod png_enc;
mod smart_bw;
mod smart_color;
mod spool;
mod stitch;
#[cfg(test)]
mod tests;
mod types;

pub use analyze::{
    auto_level_bw, has_highlights_for_scan_cleanup, is_bw_page, is_bw_page_for_model,
};
pub use color_png::try_encode_color_palette_png;
pub use cover_enhance::{
    encode_cover_thumbnail_enhanced_from_rgb, enhance_cover_rgb, enhance_embedded_cover_bytes,
    trim_cover_borders,
};
pub use covers::{
    decode_cover_to_rgb, encode_cover_thumbnail_from_rgb, peek_simple_jpeg_no_exif,
    save_cover_thumbnail_from_bytes, save_cover_thumbnail_from_file, save_cover_thumbnail_from_rgb,
    try_decode_simple_jpeg_rgb,
};
pub use discovery::{
    cbz_image_entries, cbz_scan_central_dir, extract_chapter_markers, image_paths, is_cbz,
    is_comic_source, is_pdf_path, read_cbz_entry, sha256_hex, source_fingerprint,
};
pub use encode::{encode_opaque_jpeg_luma, encode_opaque_jpeg_rgb, encode_opaque_jpeg_rgb_444};
pub use four_bit::{dither_4bit_eink_rgb_in_place, encode_2bit_eink_png, encode_4bit_eink_png};
pub use jpeg_inspect::{
    flatten_to_rgb, into_flatten_to_rgb, is_baseline_jpeg, jpeg_scan_has_restart_marker,
};
pub use one_bit::{
    dither_1bit_atkinson_rgb_in_place, encode_1bit_atkinson_png, is_suitable_for_1bit_bw,
    is_suitable_for_1bit_bw_rgb,
};
pub use pipeline::{
    prepare_comic_into_spool, prepare_comic_into_spool_cancellable,
    prepare_comic_with_derived_cancellable, prepare_pages, prepare_pages_into_spool,
};
pub use pipeline_stream::prepare_streamed_archive_with_derived_cancellable;
pub use smart_bw::{BwSmartTier, BwTonalProfile, analyze_bw_tonal_profile};
pub use spool::{DecodeBudget, DecodePermit, MediaBlob, MediaSpool};
pub use types::{
    CANCELLED_ERROR_MARKER, ComicPageInputs, CustomPageSession, CustomPageSource,
    DEFAULT_SPOOL_THRESHOLD, DerivedAssetRequest, ImageOptions, MAX_INFLIGHT_DECODE_BYTES,
    OriginalRecord, PrepareStats, PreparedPage, RenderedPageSource,
    build_source_to_output_page_map, check_cancelled, fit_dimensions, is_cancelled,
    remap_source_page_index, target_dimensions_for_model, target_upscale_dimensions_for_model,
};
