mod archives;
mod core;

use image::{Rgb, RgbImage};
use kt_media::images::{encode_opaque_jpeg_rgb, read_cbz_entry};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(super) fn make_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kt-splitter-{label}-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

pub(super) fn sample_jpeg(r: u8, g: u8, b: u8) -> Vec<u8> {
    encode_opaque_jpeg_rgb(&RgbImage::from_pixel(64, 96, Rgb([r, g, b])), 85).unwrap()
}

pub(super) fn read_cbz_comic_info(cbz: &Path) -> Option<String> {
    let bytes = read_cbz_entry(cbz, "ComicInfo.xml").ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

pub(super) fn make_tar_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(name, data) in entries {
        let mut hdr = [0u8; 512];
        let nb = name.as_bytes();
        hdr[..nb.len()].copy_from_slice(nb);
        hdr[100..108].copy_from_slice(b"0000644\0");
        hdr[108..116].copy_from_slice(b"0000000\0");
        hdr[116..124].copy_from_slice(b"0000000\0");
        let size_oct = format!("{:011o}\0", data.len());
        hdr[124..136].copy_from_slice(size_oct.as_bytes());
        hdr[136..148].copy_from_slice(b"00000000000\0");
        hdr[148..156].copy_from_slice(b"        ");
        hdr[156] = b'0';
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let sum: u32 = hdr.iter().map(|&b| b as u32).sum();
        let cksum = format!("{sum:06o}\0 ");
        hdr[148..156].copy_from_slice(cksum.as_bytes());
        out.extend_from_slice(&hdr);
        out.extend_from_slice(data);
        let pad = data.len().next_multiple_of(512) - data.len();
        out.extend(std::iter::repeat_n(0u8, pad));
    }
    out.extend(std::iter::repeat_n(0u8, 1024));
    out
}
