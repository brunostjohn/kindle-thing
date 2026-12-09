//! Image resampling, double-page spread transforms, webtoon slicing, margin cropping,
//! Kaleido 3 / Colorsoft rainbow-moiré FFT suppression, gamma/sharpen, and comic scan cleanup.

mod crop;
mod geometry;
mod rainbow;
mod rainbow_fft;
mod resize;
mod scan_clean;
mod scan_color;
mod scan_flatten;
mod scan_hist;
#[cfg(test)]
mod tests;
mod tone;

pub use crop::{crop_page_margins, crop_page_margins_luma};
pub use geometry::{
    apply_spread_mode, apply_spread_mode_luma, slice_webtoon_strip, slice_webtoon_strip_luma,
};
pub use rainbow::{erase_rainbow_luma, erase_rainbow_rgb};
pub use resize::{
    downsample_2x_triangle_rgb_exact, resize_gray_fast, resize_gray_slice_fast, resize_rgb_fast,
};
pub use scan_clean::{
    clean_comic_scan_luma, clean_comic_scan_rgb, clean_comic_scan_rgb_extract_luma,
};
pub use scan_hist::ScanCleanReport;
pub use tone::{apply_gamma_luma, apply_gamma_rgb, sharpen_luma, sharpen_rgb};
