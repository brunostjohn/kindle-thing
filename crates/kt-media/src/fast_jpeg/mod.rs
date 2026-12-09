//! Pure-Rust, zero-`unsafe`, SIMD-friendly JPEG encoder and exact `zune-jpeg` PSNR oracle
//! that is **100% bit-for-bit identical** to `jpeg-encoder 0.7` + `zune-jpeg 0.5`.

mod adaptive_dqt;
mod fdct;
mod huffman;
mod idct;
mod luma_encode;
mod luma_psnr;
mod luma_quality;
mod luma_smart;
mod luma_tile;
mod rgb;
mod rgb_simd;
mod rgb_smart;
mod rgb_smart_444;
mod rgb_smart_api;
mod sharp_yuv;
mod tables;
#[cfg(test)]
mod tests;
mod trellis;
mod trellis_block;

pub use luma_encode::{
    encode_adaptive_luma_jpeg_fast, encode_luma_jpeg_fast, encode_luma_jpeg_with_guard_fast,
};
pub use luma_smart::{encode_smart_luma_jpeg_fast, encode_smart_luma_jpeg_with_profile};
pub use luma_tile::{encode_smart_luma_tile_jpeg, encode_smart_luma_tile_jpeg_strided};
pub use rgb::{
    encode_rgb_jpeg_420_with_psnr_bound, encode_rgb_jpeg_444_with_psnr_bound, encode_rgb_jpeg_fast,
    encode_rgb_jpeg_strided_fast,
};
pub use rgb_simd::chroma_420_subsampling_too_lossy;
pub use rgb_smart_api::{
    encode_smart_rgb_jpeg_444, encode_smart_rgb_jpeg_strided, encode_smart_rgb_jpeg_with_guard,
    encode_smart_rgb_jpeg_with_profile,
};
pub use tables::{QTable, luma_qtable};
