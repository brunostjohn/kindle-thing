//! Pure-Rust, zero-`unsafe`, SIMD-friendly JPEG encoder and exact `zune-jpeg` PSNR oracle
//! that is **100% bit-for-bit identical** to `jpeg-encoder 0.7` + `zune-jpeg 0.5`.

mod fdct;
mod huffman;
mod idct;
mod luma_encode;
mod luma_psnr;
mod rgb;
mod tables;
#[cfg(test)]
mod tests;

pub use luma_encode::{
    encode_adaptive_luma_jpeg_fast, encode_luma_jpeg_fast, encode_luma_jpeg_with_guard_fast,
};
pub use rgb::encode_rgb_jpeg_fast;
pub use tables::{QTable, luma_qtable};
