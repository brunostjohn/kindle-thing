use super::{MAX_IMAGE_DIM, MAX_IMAGE_PIXELS};
use crate::pdf_lowlevel::{
    MAX_IMAGE_STREAM_BYTES, PdfFileIndex, PdfFilterKind, PdfFilterSpec, PdfObjectSource,
    PdfPageNodeInfo, PdfParsedObject, PdfSliceIndex, StreamSource, apply_filters_to_buffer,
    read_stream_bytes,
};
use anyhow::{Result, bail};
use image::RgbImage;
use std::{fs::File, sync::Arc};

#[derive(Clone, Debug, Default)]
pub struct PdfComicAnalysis {
    pub is_comic: bool,
    pub page_count: usize,
    pub sampled_pages: usize,
    pub image_dominant_pages: usize,
    pub median_text_chars: usize,
    pub has_color_images: bool,
    pub all_one_bit_scans: bool,
}

/// Direct extraction result for a comic PDF page: either untouched single-image JPEG bytes
/// (zero-reencode `/DCTDecode` passthrough) or a decoded RGB bitmap ready for filtering/resizing
/// without an intermediate JPEG encode -> decode roundtrip.
pub enum PdfPageOutput {
    RawJpeg(Vec<u8>),
    Rgb(RgbImage),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PdfRect {
    pub(super) x0: f64,
    pub(super) y0: f64,
    pub(super) x1: f64,
    pub(super) y1: f64,
}

impl PdfRect {
    pub(super) fn from_arr(a: [f64; 4]) -> Self {
        Self {
            x0: a[0].min(a[2]),
            y0: a[1].min(a[3]),
            x1: a[0].max(a[2]),
            y1: a[1].max(a[3]),
        }
    }

    pub(super) fn width(self) -> f64 {
        (self.x1 - self.x0).max(0.0)
    }

    pub(super) fn height(self) -> f64 {
        (self.y1 - self.y0).max(0.0)
    }

    pub(super) fn area(self) -> f64 {
        self.width() * self.height()
    }

    pub(super) fn clip_to(self, other: Self) -> Self {
        let x0 = self.x0.max(other.x0);
        let y0 = self.y0.max(other.y0);
        let x1 = self.x1.min(other.x1).max(x0);
        let y1 = self.y1.min(other.y1).max(y0);
        Self { x0, y0, x1, y1 }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Matrix {
    pub(super) a: f64,
    pub(super) b: f64,
    pub(super) c: f64,
    pub(super) d: f64,
    pub(super) e: f64,
    pub(super) f: f64,
}

impl Matrix {
    pub(super) const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    pub(super) fn is_finite(self) -> bool {
        self.a.is_finite()
            && self.b.is_finite()
            && self.c.is_finite()
            && self.d.is_finite()
            && self.e.is_finite()
            && self.f.is_finite()
    }

    /// PDF affine matrix concatenation: `self * rhs` (row-vector convention: `[x y 1] * self * rhs`).
    pub(super) fn concat(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.b * rhs.c,
            b: self.a * rhs.b + self.b * rhs.d,
            c: self.c * rhs.a + self.d * rhs.c,
            d: self.c * rhs.b + self.d * rhs.d,
            e: self.e * rhs.a + self.f * rhs.c + rhs.e,
            f: self.e * rhs.b + self.f * rhs.d + rhs.f,
        }
    }

    pub(super) fn apply(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    pub(super) fn det_abs(self) -> f64 {
        (self.a * self.d - self.b * self.c).abs()
    }

    pub(super) fn axis_orientation(self) -> Option<AxisOrientation> {
        if !self.is_finite() {
            return None;
        }
        let scale = self
            .a
            .abs()
            .max(self.b.abs())
            .max(self.c.abs())
            .max(self.d.abs());
        if scale <= 1e-6 {
            return None;
        }
        let eps = scale * 1e-3;
        if self.b.abs() <= eps && self.c.abs() <= eps && self.a.abs() > eps && self.d.abs() > eps {
            return Some(match (self.a > 0.0, self.d > 0.0) {
                (true, true) => AxisOrientation {
                    rot_cw: 0,
                    flip_h: false,
                    flip_v: false,
                },
                (false, false) => AxisOrientation {
                    rot_cw: 180,
                    flip_h: false,
                    flip_v: false,
                },
                (false, true) => AxisOrientation {
                    rot_cw: 0,
                    flip_h: true,
                    flip_v: false,
                },
                (true, false) => AxisOrientation {
                    rot_cw: 0,
                    flip_h: false,
                    flip_v: true,
                },
            });
        }
        if self.a.abs() <= eps && self.d.abs() <= eps && self.b.abs() > eps && self.c.abs() > eps {
            return Some(match (self.b < 0.0, self.c > 0.0) {
                (true, true) => AxisOrientation {
                    rot_cw: 90,
                    flip_h: false,
                    flip_v: false,
                },
                (false, false) => AxisOrientation {
                    rot_cw: 270,
                    flip_h: false,
                    flip_v: false,
                },
                (true, false) => AxisOrientation {
                    rot_cw: 90,
                    flip_h: true,
                    flip_v: false,
                },
                (false, true) => AxisOrientation {
                    rot_cw: 270,
                    flip_h: true,
                    flip_v: false,
                },
            });
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct AxisOrientation {
    pub(super) rot_cw: u16,
    pub(super) flip_h: bool,
    pub(super) flip_v: bool,
}

impl AxisOrientation {
    pub(super) fn is_identity(self) -> bool {
        self.rot_cw == 0 && !self.flip_h && !self.flip_v
    }

    pub(super) fn swaps_axes(self) -> bool {
        self.rot_cw == 90 || self.rot_cw == 270
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BaseColorSpace {
    Gray,
    Rgb,
    Cmyk,
}

#[derive(Clone, Debug)]
pub(super) enum IndexedPaletteSource {
    Inline(Vec<u8>),
    Stream {
        range: (u64, u64),
        filters: Vec<PdfFilterSpec>,
    },
}

#[derive(Clone, Debug)]
pub(super) enum PdfColorSpace {
    DeviceGray,
    DeviceRgb,
    DeviceCmyk,
    Indexed {
        base: BaseColorSpace,
        hival: u8,
        lookup: IndexedPaletteSource,
    },
    Other {
        is_color: bool,
    },
}

impl PdfColorSpace {
    pub(super) fn is_color(&self) -> bool {
        match self {
            Self::DeviceGray => false,
            Self::DeviceRgb | Self::DeviceCmyk => true,
            Self::Indexed { base, .. } => *base != BaseColorSpace::Gray,
            Self::Other { is_color } => *is_color,
        }
    }

    pub(super) fn is_dct_passthrough_safe(&self) -> bool {
        matches!(self, Self::DeviceGray | Self::DeviceRgb)
    }

    pub(super) fn is_pure_rust_raw_decodable(&self) -> bool {
        matches!(
            self,
            Self::DeviceGray | Self::DeviceRgb | Self::DeviceCmyk | Self::Indexed { .. }
        )
    }

    pub(super) fn components(&self) -> usize {
        match self {
            Self::DeviceGray | Self::Indexed { .. } => 1,
            Self::DeviceRgb => 3,
            Self::DeviceCmyk => 4,
            Self::Other { .. } => 0,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct DrawnImage {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) bpc: u8,
    pub(super) color_space: PdfColorSpace,
    pub(super) filters: Vec<PdfFilterSpec>,
    pub(super) has_smask: bool,
    pub(super) has_mask: bool,
    pub(super) is_image_mask: bool,
    pub(super) has_custom_decode: bool,
    pub(super) stream_range: Option<(u64, u64)>,
    pub(super) unclipped_rect: PdfRect,
    pub(super) clipped_rect: PdfRect,
    pub(super) coverage: f64,
    pub(super) axis_orient: Option<AxisOrientation>,
}

impl DrawnImage {
    pub(super) fn is_one_bit(&self) -> bool {
        self.bpc == 1
            || self.is_image_mask
            || self
                .filters
                .iter()
                .any(|f| f.kind == PdfFilterKind::OneBitCodec)
    }

    pub(super) fn is_pure_rust_decodable(&self) -> bool {
        if self.has_smask
            || self.has_mask
            || self.is_image_mask
            || self.has_custom_decode
            || self.axis_orient.is_none()
            || self.width == 0
            || self.height == 0
            || self.width > MAX_IMAGE_DIM
            || self.height > MAX_IMAGE_DIM
        {
            return false;
        }
        let Some((_off, len)) = self.stream_range else {
            return false;
        };
        if len == 0 || len as usize > MAX_IMAGE_STREAM_BYTES {
            return false;
        }
        let Some(pixels) = u64::from(self.width).checked_mul(u64::from(self.height)) else {
            return false;
        };
        if pixels > MAX_IMAGE_PIXELS {
            return false;
        }
        if let Some(last) = self.filters.last()
            && last.kind == PdfFilterKind::DctDecode
        {
            let transport_ok = self.filters[..self.filters.len() - 1].iter().all(|f| {
                matches!(
                    f.kind,
                    PdfFilterKind::FlateDecode
                        | PdfFilterKind::AsciiHexDecode
                        | PdfFilterKind::Ascii85Decode
                        | PdfFilterKind::RunLengthDecode
                )
            });
            return transport_ok && self.color_space.is_dct_passthrough_safe();
        }
        let all_supported = self.filters.iter().all(|f| {
            matches!(
                f.kind,
                PdfFilterKind::FlateDecode
                    | PdfFilterKind::AsciiHexDecode
                    | PdfFilterKind::Ascii85Decode
                    | PdfFilterKind::RunLengthDecode
            )
        });
        if !all_supported || !self.color_space.is_pure_rust_raw_decodable() {
            return false;
        }
        match self.color_space {
            PdfColorSpace::Indexed { .. } => matches!(self.bpc, 1 | 2 | 4 | 8),
            PdfColorSpace::DeviceGray | PdfColorSpace::DeviceRgb | PdfColorSpace::DeviceCmyk => {
                matches!(self.bpc, 1 | 2 | 4 | 8 | 16)
            }
            PdfColorSpace::Other { .. } => false,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct IndexedComicPage {
    pub(super) page_box: PdfRect,
    pub(super) rotation: i32,
    pub(super) drawn_images: Vec<DrawnImage>,
    pub(super) total_image_coverage: f64,
    pub(super) visible_text_chars: usize,
    pub(super) ocr_text_chars: usize,
    pub(super) vector_paint_ops: usize,
    pub(super) has_inline_image: bool,
}

#[derive(Clone, Debug)]
pub(super) struct PageNodeEntry {
    pub(super) obj_num: u32,
    pub(super) page_box: PdfRect,
    pub(super) rotation: i32,
    pub(super) resources_raw: Option<Arc<str>>,
}

impl From<&PdfPageNodeInfo> for PageNodeEntry {
    fn from(info: &PdfPageNodeInfo) -> Self {
        Self {
            obj_num: info.obj_num,
            page_box: PdfRect::from_arr(info.page_box),
            rotation: info.rotation,
            resources_raw: info.resources_raw.clone(),
        }
    }
}

pub(super) enum ComicIndexSource<'a, 'b> {
    FileIndex {
        index: &'a PdfFileIndex,
        file: Option<&'a mut File>,
    },
    SliceIndex {
        index: &'a mut PdfSliceIndex<'b>,
        data: &'b [u8],
    },
}

impl ComicIndexSource<'_, '_> {
    fn read_stream_bytes(&mut self, range: (u64, u64), max_bytes: usize) -> Result<Vec<u8>> {
        match self {
            Self::FileIndex { index, file } => {
                if let Some(raw) = index.raw_bytes_slice() {
                    let mut src = StreamSource::Slice(raw);
                    read_stream_bytes(&mut src, range, max_bytes)
                } else if let Some(f) = file.as_deref_mut() {
                    let mut src = StreamSource::File(f);
                    read_stream_bytes(&mut src, range, max_bytes)
                } else {
                    bail!("No file handle available for seeking PDF stream read")
                }
            }
            Self::SliceIndex { data, .. } => {
                let mut src = StreamSource::Slice(data);
                read_stream_bytes(&mut src, range, max_bytes)
            }
        }
    }

    pub(super) fn decode_stream_with_filters(
        &mut self,
        range: (u64, u64),
        filters: &[PdfFilterSpec],
        max_out_bytes: usize,
    ) -> Result<Vec<u8>> {
        let buf = self.read_stream_bytes(range, MAX_IMAGE_STREAM_BYTES)?;
        apply_filters_to_buffer(buf, filters, None, max_out_bytes)
    }
}

impl PdfObjectSource for ComicIndexSource<'_, '_> {
    fn is_encrypted(&self) -> bool {
        match self {
            Self::FileIndex { index, .. } => index.is_encrypted(),
            Self::SliceIndex { index, .. } => index.is_encrypted(),
        }
    }

    fn root_obj(&self) -> Option<u32> {
        match self {
            Self::FileIndex { index, .. } => index.root_obj(),
            Self::SliceIndex { index, .. } => index.root_obj(),
        }
    }

    fn info_obj(&self) -> Option<u32> {
        match self {
            Self::FileIndex { index, .. } => index.info_obj(),
            Self::SliceIndex { index, .. } => index.info_obj(),
        }
    }

    fn get_object(&mut self, obj_num: u32) -> Option<Arc<PdfParsedObject>> {
        match self {
            Self::FileIndex { index, file } => {
                index.get_object_with_file(obj_num, file.as_deref_mut())
            }
            Self::SliceIndex { index, .. } => index.get_object(obj_num),
        }
    }

    fn all_object_nums(&self) -> Vec<u32> {
        match self {
            Self::FileIndex { index, .. } => index.all_object_nums(),
            Self::SliceIndex { index, .. } => index.all_object_nums(),
        }
    }
}
