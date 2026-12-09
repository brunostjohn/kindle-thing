//! Quantization tables, zigzag scan order, and Annex K default Huffman table constants.

use std::sync::OnceLock;

/// Standard Annex K luminance quantization table (natural 8×8 order).
const ANNEX_K_LUMA: [u16; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];

/// Standard Annex K chrominance quantization table (natural 8×8 order).
const ANNEX_K_CHROMA: [u16; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

/// Psychovisual Comic / E-Ink luminance quantization table (natural 8×8 order).
/// Preserves low-frequency horizontal/vertical stroke precision while attenuating invisible
/// high-frequency diagonal dust smoothly (MozJPEG MSSSIM/Robidoux-inspired).
const PSYCHOVISUAL_LUMA: [u16; 64] = [
    14, 12, 12, 17, 26, 42, 62, 88, 12, 13, 16, 22, 32, 54, 68, 82, 12, 16, 20, 28, 44, 64, 88,
    118, 17, 22, 28, 38, 56, 84, 108, 144, 26, 32, 44, 56, 76, 108, 136, 176, 42, 54, 64, 84, 108,
    136, 172, 216, 62, 68, 88, 108, 136, 172, 210, 240, 88, 82, 118, 144, 176, 216, 240, 255,
];

/// Psychovisual chrominance quantization table (MozJPEG MSSSIM/Robidoux-inspired, natural 8×8).
const PSYCHOVISUAL_CHROMA: [u16; 64] = [
    18, 20, 26, 48, 99, 99, 99, 99, 20, 24, 30, 68, 99, 99, 99, 99, 26, 30, 58, 99, 99, 99, 99, 99,
    48, 68, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

/// Firmware-validated Kaleido 3 CFA luminance quantization table (natural 8×8).
/// Identical to `PSYCHOVISUAL_LUMA` across DC, low/mid 4×4, and pure H/V axes (`r == 0 || c == 0`)
/// so 300 PPI black ink & lettering stays razor-sharp, while attenuating high-frequency diagonal
/// dust (`r+c >= 6 && r >= 2 && c >= 2`) that falls below Kaleido 3's 150 PPI CFA + 4-bit dither.
const KALEIDO_LUMA: [u16; 64] = [
    14, 12, 12, 17, 26, 42, 62, 88, 12, 13, 16, 22, 32, 54, 68, 82, 12, 16, 20, 28, 48, 76, 108,
    144, 17, 22, 28, 42, 68, 102, 136, 176, 26, 32, 48, 68, 96, 136, 172, 210, 42, 54, 76, 102,
    136, 172, 210, 240, 62, 68, 108, 136, 172, 210, 240, 255, 88, 82, 144, 176, 210, 240, 255, 255,
];

/// Firmware-validated Kaleido 3 CFA chrominance quantization table (natural 8×8).
/// Preserves DC and fundamental `[0,1]/[1,0]` chroma cleanly so solid fills never shift hue under
/// Kindle `clut2_vivid.bin` (while speech bubbles are already locked exact `0` by Neutral-MCU Gate),
/// and crushes high-frequency chroma (`u+v >= 3`) above Kaleido 3's 150 PPI diagonal CFA Nyquist.
const KALEIDO_CHROMA: [u16; 64] = [
    18, 22, 32, 56, 128, 176, 220, 250, 22, 28, 42, 76, 148, 196, 236, 255, 32, 42, 74, 124, 180,
    224, 250, 255, 56, 76, 124, 176, 220, 248, 255, 255, 128, 148, 180, 220, 250, 255, 255, 255,
    176, 196, 224, 248, 255, 255, 255, 255, 220, 236, 250, 255, 255, 255, 255, 255, 250, 255, 255,
    255, 255, 255, 255, 255,
];

/// ITU-T T.81 Figure A.6 zig-zag scan order (maps zigzag index -> natural 8×8 index).
pub(super) const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Inverse of [`ZIGZAG`] (maps natural 8×8 index -> zigzag index `0..64`).
#[cfg(target_arch = "aarch64")]
pub(super) const NAT_TO_ZIGZAG: [u8; 64] = {
    let mut inv = [0u8; 64];
    let mut zi = 0usize;
    while zi < 64 {
        inv[ZIGZAG[zi] as usize] = zi as u8;
        zi += 1;
    }
    inv
};

// Default Annex K.3 Huffman tables matching `jpeg-encoder 0.7`.
pub(super) const DEFAULT_LUMA_DC_LENGTHS: [u8; 16] = [
    0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];
pub(super) const DEFAULT_LUMA_DC_VALUES: [u8; 12] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B,
];
pub(super) const DEFAULT_CHROMA_DC_LENGTHS: [u8; 16] = [
    0x00, 0x03, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
];
pub(super) const DEFAULT_CHROMA_DC_VALUES: [u8; 12] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B,
];
pub(super) const DEFAULT_LUMA_AC_LENGTHS: [u8; 16] = [
    0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05, 0x05, 0x04, 0x04, 0x00, 0x00, 0x01, 0x7D,
];
pub(super) const DEFAULT_LUMA_AC_VALUES: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7,
    0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5,
    0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2,
    0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];
pub(super) const DEFAULT_CHROMA_AC_LENGTHS: [u8; 16] = [
    0x00, 0x02, 0x01, 0x02, 0x04, 0x04, 0x03, 0x04, 0x07, 0x05, 0x04, 0x04, 0x00, 0x01, 0x02, 0x77,
];
pub(super) const DEFAULT_CHROMA_AC_VALUES: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0,
    0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26,
    0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5,
    0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3,
    0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA,
    0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];

const QUANT_SHIFT: u32 = 15;

#[derive(Clone, Copy)]
pub struct QTable {
    /// Raw 8-bit quantization step in natural 8×8 order (also written to DQT in zigzag order).
    pub raw: [u8; 64],
    /// Exact `jpeg-encoder 0.7` integer reciprocals (natural 8×8 order).
    pub recip: [i32; 64],
    /// Exact `jpeg-encoder 0.7` rounding corrections (natural 8×8 order).
    pub corr: [i32; 64],
    /// Precomputed `1.0 / (raw[i] * 8.0)` in natural 8×8 order for zero-division trellis DP.
    pub inv_step8: [f32; 64],
}

fn compute_reciprocal(divisor: u32) -> (i32, i32) {
    if divisor <= 1 {
        return (1, 0);
    }
    let mut recip = (1u32 << QUANT_SHIFT) / divisor;
    let frac = (1u32 << QUANT_SHIFT) % divisor;
    let mut corr = divisor / 2;
    if frac != 0 {
        if frac <= corr {
            corr += 1;
        } else {
            recip += 1;
        }
    }
    (recip as i32, corr as i32)
}

fn build_qtable(base: &[u16; 64], quality: u8) -> QTable {
    let q = quality.clamp(1, 100) as u32;
    let scale = if q < 50 { 5000 / q } else { 200 - q * 2 };
    let mut raw = [1u8; 64];
    let mut recip = [0i32; 64];
    let mut corr = [0i32; 64];
    let mut inv_step8 = [0.0f32; 64];
    for i in 0..64 {
        let v = ((base[i] as u32 * scale + 50) / 100).clamp(1, 255);
        raw[i] = v as u8;
        let (r, c) = compute_reciprocal(v << 3);
        recip[i] = r;
        corr[i] = c;
        inv_step8[i] = 1.0 / ((v << 3) as f32);
    }
    QTable {
        raw,
        recip,
        corr,
        inv_step8,
    }
}

pub fn luma_qtable(quality: u8) -> &'static QTable {
    static TABLES: OnceLock<Box<[QTable; 101]>> = OnceLock::new();
    let all = TABLES.get_or_init(|| {
        let mut v = Vec::with_capacity(101);
        for q in 0..=100u8 {
            v.push(build_qtable(&ANNEX_K_LUMA, q));
        }
        v.into_boxed_slice().try_into().ok().unwrap()
    });
    &all[quality.clamp(1, 100) as usize]
}

pub(super) fn chroma_qtable(quality: u8) -> &'static QTable {
    static TABLES: OnceLock<Box<[QTable; 101]>> = OnceLock::new();
    let all = TABLES.get_or_init(|| {
        let mut v = Vec::with_capacity(101);
        for q in 0..=100u8 {
            v.push(build_qtable(&ANNEX_K_CHROMA, q));
        }
        v.into_boxed_slice().try_into().ok().unwrap()
    });
    &all[quality.clamp(1, 100) as usize]
}

pub(super) fn psycho_luma_qtable(quality: u8) -> &'static QTable {
    static TABLES: OnceLock<Box<[QTable; 101]>> = OnceLock::new();
    let all = TABLES.get_or_init(|| {
        let mut v = Vec::with_capacity(101);
        for q in 0..=100u8 {
            v.push(build_qtable(&PSYCHOVISUAL_LUMA, q));
        }
        v.into_boxed_slice().try_into().ok().unwrap()
    });
    &all[quality.clamp(1, 100) as usize]
}

pub(super) fn build_qtable_from_raw(raw_in: [u8; 64]) -> QTable {
    let mut raw = [1u8; 64];
    let mut recip = [0i32; 64];
    let mut corr = [0i32; 64];
    let mut inv_step8 = [0.0f32; 64];
    for i in 0..64 {
        let v = u32::from(raw_in[i].max(1));
        raw[i] = v as u8;
        let (r, c) = compute_reciprocal(v << 3);
        recip[i] = r;
        corr[i] = c;
        inv_step8[i] = 1.0 / ((v << 3) as f32);
    }
    QTable {
        raw,
        recip,
        corr,
        inv_step8,
    }
}

pub(super) fn psycho_chroma_qtable(quality: u8) -> &'static QTable {
    static TABLES: OnceLock<Box<[QTable; 101]>> = OnceLock::new();
    let all = TABLES.get_or_init(|| {
        let mut v = Vec::with_capacity(101);
        for q in 0..=100u8 {
            v.push(build_qtable(&PSYCHOVISUAL_CHROMA, q));
        }
        v.into_boxed_slice().try_into().ok().unwrap()
    });
    &all[quality.clamp(1, 100) as usize]
}

pub(super) fn kaleido_luma_qtable(quality: u8) -> &'static QTable {
    static TABLES: OnceLock<Box<[QTable; 101]>> = OnceLock::new();
    let all = TABLES.get_or_init(|| {
        let mut v = Vec::with_capacity(101);
        for q in 0..=100u8 {
            v.push(build_qtable(&KALEIDO_LUMA, q));
        }
        v.into_boxed_slice().try_into().ok().unwrap()
    });
    &all[quality.clamp(1, 100) as usize]
}

pub(super) fn kaleido_chroma_qtable(quality: u8) -> &'static QTable {
    static TABLES: OnceLock<Box<[QTable; 101]>> = OnceLock::new();
    let all = TABLES.get_or_init(|| {
        let mut v = Vec::with_capacity(101);
        for q in 0..=100u8 {
            v.push(build_qtable(&KALEIDO_CHROMA, q));
        }
        v.into_boxed_slice().try_into().ok().unwrap()
    });
    &all[quality.clamp(1, 100) as usize]
}

#[inline(always)]
pub(super) fn quantize_coeff(val: i32, recip: i32, corr: i32) -> i16 {
    let abs_v = val.abs();
    let prod = ((abs_v + corr) * recip) >> QUANT_SHIFT;
    let sign_mask = val >> 31;
    ((prod ^ sign_mask) - sign_mask) as i16
}

#[inline]
pub(super) fn quantize_zigzag_tracked(
    fdct_nat: &[i16; 64],
    qt: &QTable,
    out_zz: &mut [i16; 64],
) -> u8 {
    out_zz[0] = quantize_coeff(i32::from(fdct_nat[0]), qt.recip[0], qt.corr[0]);
    let mut last_nz = 0u8;
    for zi in 1..64usize {
        let idx = ZIGZAG[zi] as usize;
        let qv = quantize_coeff(i32::from(fdct_nat[idx]), qt.recip[idx], qt.corr[idx]);
        out_zz[zi] = qv;
        if qv != 0 {
            last_nz = zi as u8;
        }
    }
    last_nz
}
