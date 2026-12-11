//! Image resampling, double-page spread transforms, webtoon slicing, margin cropping,
//! Kaleido 3 / Colorsoft rainbow-moiré FFT suppression, perceptual Oklab color science,
//! mid-radius Clarity, ICC color conversion, linear-light SIMD resizing, screentone protection,
//! auto-deskew, bleed-through cleanup, gamma/sharpen, and comic scan cleanup.

pub(crate) mod bleed;
pub(crate) mod clarity;
mod crop;
mod geometry;
pub(crate) mod icc;
pub(crate) mod kaleido_opt;
mod linear_resize;
mod luma_polish;
pub(crate) mod oklab;
mod rainbow;
mod rainbow_fft;
mod resize;
mod scan_clean;
mod scan_color;
mod scan_color_simd;
mod scan_flatten;
mod scan_geom;
mod scan_hist;
mod screentone;
#[cfg(test)]
mod tests;
mod tone;
mod upscale;

pub use bleed::{denoise_speech_bubbles_luma, remove_bleed_through_luma};

pub use clarity::{
    RgbEnhanceParams, apply_clarity_luma, apply_eink_ink_curve_luma, enhance_rgb_cpu,
    enhance_rgb_fast,
};
pub use crop::{crop_page_margins, crop_page_margins_luma};
pub use geometry::{
    apply_spread_mode, apply_spread_mode_luma, slice_webtoon_strip, slice_webtoon_strip_luma,
};
pub use icc::{apply_icc_profile_bytes_to_srgb, convert_icc_to_srgb_in_place, extract_icc_profile};
pub use kaleido_opt::{
    compute_adaptive_vibrance_scale, cross_bilateral_chroma_rgb_cpu, equiluminant_luma_pop_rgb_cpu,
};
pub use linear_resize::{
    resize_gray_linear_fast, resize_gray_slice_linear_fast, resize_rgb_linear_fast,
};
pub use luma_polish::{
    LumaPolishParams, has_screentone_activity, is_light_paper_bw_page, polish_luma_cpu,
};
pub use oklab::{
    VintagePaperCast, apply_kaleido_color_profile_rgb_cpu, apply_soft_proof_rgb,
    detect_vintage_newsprint_cast, neutralize_vintage_paper_rgb_cpu,
};
pub use rainbow::{erase_rainbow_luma, erase_rainbow_rgb};
pub use resize::{
    downsample_2x_triangle_rgb_exact, resize_gray_fast, resize_gray_slice_fast, resize_rgb_fast,
};
pub use scan_clean::{
    clean_comic_scan_luma, clean_comic_scan_rgb, clean_comic_scan_rgb_extract_luma,
};
pub use scan_geom::{
    auto_deskew_gray, auto_deskew_rgb, detect_skew_angle_luma, rotate_gray_bilinear,
    rotate_rgb_bilinear,
};
pub use scan_hist::ScanCleanReport;
pub use screentone::{prefilter_screentones_gray, prefilter_screentones_rgb};
pub use tone::{apply_gamma_luma, apply_gamma_rgb, sharpen_luma, sharpen_rgb};
pub use upscale::{
    needs_comic_upscale, upscale_comic_gray, upscale_comic_gray_with_model, upscale_comic_rgb,
    upscale_comic_rgb_with_model,
};
