use super::jpeg_inspect::into_flatten_to_rgb;
use super::page_decode::prepare_single_page_bytes;
use super::page_luma::prepare_decoded_luma_pages;
use super::page_rgb::{prepare_decoded_rgb_pages, prepare_single_page_rgb};
use super::spool::{DecodeBudget, MediaSpool};
use super::types::{ImageOptions, PassthroughSourceRef, PrepareStats, PreparedPage};
use crate::spread_stitch::{
    analyze_spread_seam_luma, analyze_spread_seam_rgb, stitch_spread_halves_luma,
    stitch_spread_halves_rgb,
};
use crate::tiles::PrecomputedPageAssets;
use anyhow::{Context, Result, bail};
use image::{
    ColorType as ImgColorType, DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage,
    metadata::Orientation,
};
use kt_core::settings::SpreadMode;
use std::{io::Cursor, path::PathBuf, sync::Mutex};

struct PendingStitchPage {
    idx: usize,
    label: PathBuf,
    img: DynamicImage,
    transformed: bool,
    source_bytes: u64,
    src_format: Option<ImageFormat>,
    orig_color: ImgColorType,
    original: Option<Vec<u8>>,
    passthrough_ref: Option<PassthroughSourceRef>,
    chapter: Option<String>,
}

/// Bounded-RAM (`<= 2` decoded pages in memory) sliding-window auto-stitcher used when
/// `ImageOptions::auto_stitch_spreads` is enabled. Never stitches page 0 (cover), never crosses
/// chapter boundaries, respects RTL vs LTR reading order, and bypasses `SpreadMode::Split` on
/// freshly stitched spreads so they remain intact wide double-page spreads in KFX.
pub(super) struct AutoStitchPipeline {
    total: usize,
    done: usize,
    src_acc: u64,
    out_acc: u64,
    pending: Option<PendingStitchPage>,
    pub(super) pages: Vec<PreparedPage>,
    pub(super) precomputed: Vec<PrecomputedPageAssets>,
    decode_buf: Vec<u8>,
}

impl AutoStitchPipeline {
    pub(super) fn new(total: usize) -> Self {
        Self {
            total,
            done: 0,
            src_acc: 0,
            out_acc: 0,
            pending: None,
            pages: Vec::with_capacity(total),
            precomputed: Vec::with_capacity(total),
            decode_buf: Vec::new(),
        }
    }

    fn emit_batch<F>(
        &mut self,
        batch: Vec<PreparedPage>,
        batch_pre: Vec<PrecomputedPageAssets>,
        source_pages_consumed: usize,
        progress: &mut F,
    ) where
        F: FnMut(PrepareStats),
    {
        for p in &batch {
            self.src_acc += p.source_bytes;
            self.out_acc += p.bytes;
        }
        self.pages.extend(batch);
        self.precomputed.extend(batch_pre);
        self.done = self
            .done
            .saturating_add(source_pages_consumed)
            .min(self.total);
        progress(PrepareStats {
            done: self.done,
            total: self.total,
            source_bytes: self.src_acc,
            output_bytes: self.out_acc,
        });
    }

    fn flush_single<F>(
        &mut self,
        page: PendingStitchPage,
        options: &ImageOptions,
        spool: Option<&Mutex<MediaSpool>>,
        progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(PrepareStats),
    {
        let (batch, batch_pre) = match page.img {
            DynamicImage::ImageLuma8(gray) if page.idx > 0 => prepare_decoded_luma_pages(
                page.idx,
                &page.label,
                gray,
                page.transformed,
                page.source_bytes,
                page.src_format,
                page.original,
                page.passthrough_ref.as_ref(),
                page.chapter,
                options,
                spool,
                &mut self.decode_buf,
            )?,
            other => {
                let rgb = into_flatten_to_rgb(other);
                prepare_decoded_rgb_pages(
                    page.idx,
                    &page.label,
                    rgb,
                    page.transformed,
                    Some(page.source_bytes),
                    page.src_format,
                    page.orig_color,
                    page.original,
                    page.passthrough_ref.as_ref(),
                    page.chapter,
                    options,
                    spool,
                    &mut self.decode_buf,
                )?
            }
        };
        self.emit_batch(batch, batch_pre, 1, progress);
        Ok(())
    }

    fn try_stitch_or_advance<F>(
        &mut self,
        second: PendingStitchPage,
        is_chapter_boundary: bool,
        options: &ImageOptions,
        spool: Option<&Mutex<MediaSpool>>,
        progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(PrepareStats),
    {
        let Some(first) = self.pending.take() else {
            self.pending = Some(second);
            return Ok(());
        };

        let rtl = options.direction.eq_ignore_ascii_case("rtl");
        let should_stitch = if is_chapter_boundary {
            false
        } else {
            match (&first.img, &second.img) {
                (DynamicImage::ImageLuma8(g1), DynamicImage::ImageLuma8(g2)) => {
                    analyze_spread_seam_luma(g1, g2, rtl).should_stitch
                }
                _ => {
                    let r1: std::borrow::Cow<'_, RgbImage> = match &first.img {
                        DynamicImage::ImageRgb8(r) => std::borrow::Cow::Borrowed(r),
                        other => std::borrow::Cow::Owned(other.to_rgb8()),
                    };
                    let r2: std::borrow::Cow<'_, RgbImage> = match &second.img {
                        DynamicImage::ImageRgb8(r) => std::borrow::Cow::Borrowed(r),
                        other => std::borrow::Cow::Owned(other.to_rgb8()),
                    };
                    analyze_spread_seam_rgb(&r1, &r2, rtl).should_stitch
                }
            }
        };

        if should_stitch {
            let mut stitch_opts = options.clone();
            // Never immediately re-split a freshly auto-stitched double-page spread!
            stitch_opts.spread_mode = SpreadMode::Keep;
            let combined_src_bytes = first.source_bytes.saturating_add(second.source_bytes);
            let combined_chapter = first.chapter.or(second.chapter);
            let (batch, batch_pre) = match (first.img, second.img) {
                (DynamicImage::ImageLuma8(g1), DynamicImage::ImageLuma8(g2)) => {
                    let stitched = stitch_spread_halves_luma(&g1, &g2, rtl);
                    prepare_decoded_luma_pages(
                        first.idx,
                        &first.label,
                        stitched,
                        true,
                        combined_src_bytes,
                        None,
                        None,
                        None,
                        combined_chapter,
                        &stitch_opts,
                        spool,
                        &mut self.decode_buf,
                    )?
                }
                (img1, img2) => {
                    let r1 = into_flatten_to_rgb(img1);
                    let r2 = into_flatten_to_rgb(img2);
                    let stitched = stitch_spread_halves_rgb(&r1, &r2, rtl);
                    prepare_decoded_rgb_pages(
                        first.idx,
                        &first.label,
                        stitched,
                        true,
                        Some(combined_src_bytes),
                        None,
                        ImgColorType::Rgb8,
                        None,
                        None,
                        combined_chapter,
                        &stitch_opts,
                        spool,
                        &mut self.decode_buf,
                    )?
                }
            };
            self.emit_batch(batch, batch_pre, 2, progress);
            Ok(())
        } else {
            self.flush_single(first, options, spool, progress)?;
            self.pending = Some(second);
            Ok(())
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_raw<F>(
        &mut self,
        idx: usize,
        label: PathBuf,
        original: Vec<u8>,
        passthrough_ref: Option<PassthroughSourceRef>,
        chapter: Option<String>,
        is_chapter_boundary: bool,
        options: &ImageOptions,
        budget: &DecodeBudget,
        spool: Option<&Mutex<MediaSpool>>,
        progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(PrepareStats),
    {
        // Page 0 is always the cover — never stitch it with page 1.
        if idx == 0 {
            let (batch, batch_pre) = prepare_single_page_bytes(
                idx,
                &label,
                original,
                passthrough_ref.as_ref(),
                chapter,
                options,
                budget,
                spool,
                &mut self.decode_buf,
            )?;
            self.emit_batch(batch, batch_pre, 1, progress);
            return Ok(());
        }

        let source_bytes = original.len() as u64;
        let reader = ImageReader::new(Cursor::new(&original))
            .with_guessed_format()
            .with_context(|| format!("Couldn't identify image format for {}", label.display()))?;
        let src_format = reader.format();
        let mut decoder = reader
            .into_decoder()
            .with_context(|| format!("Couldn't decode {}", label.display()))?;
        let (peek_w, peek_h) = decoder.dimensions();
        if peek_w == 0 || peek_h == 0 {
            bail!("Image has zero dimensions: {}", label.display());
        }
        let orig_color = decoder.color_type();
        let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
        let est = (peek_w as usize)
            .saturating_mul(peek_h as usize)
            .saturating_mul(if orig_color == ImgColorType::L8 { 3 } else { 6 });
        let _permit = budget.acquire(est);
        let mut decoded = DynamicImage::from_decoder(decoder)
            .with_context(|| format!("Couldn't load image pixels for {}", label.display()))?;
        if orientation != Orientation::NoTransforms {
            decoded.apply_orientation(orientation);
        }
        let cand = PendingStitchPage {
            idx,
            label,
            img: decoded,
            transformed: orientation != Orientation::NoTransforms,
            source_bytes,
            src_format,
            orig_color,
            original: Some(original),
            passthrough_ref,
            chapter,
        };
        self.try_stitch_or_advance(cand, is_chapter_boundary, options, spool, progress)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_rgb<F>(
        &mut self,
        idx: usize,
        label: PathBuf,
        rgb: RgbImage,
        chapter: Option<String>,
        is_chapter_boundary: bool,
        options: &ImageOptions,
        budget: &DecodeBudget,
        spool: Option<&Mutex<MediaSpool>>,
        progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(PrepareStats),
    {
        if idx == 0 {
            let (batch, batch_pre) = prepare_single_page_rgb(
                idx,
                &label,
                rgb,
                chapter,
                options,
                budget,
                spool,
                &mut self.decode_buf,
            )?;
            self.emit_batch(batch, batch_pre, 1, progress);
            return Ok(());
        }
        let (w, h) = rgb.dimensions();
        let source_bytes = (w as u64).saturating_mul(h as u64).saturating_mul(3);
        let cand = PendingStitchPage {
            idx,
            label,
            img: DynamicImage::ImageRgb8(rgb),
            transformed: false,
            source_bytes,
            src_format: None,
            orig_color: ImgColorType::Rgb8,
            original: None,
            passthrough_ref: None,
            chapter,
        };
        self.try_stitch_or_advance(cand, is_chapter_boundary, options, spool, progress)
    }

    pub(super) fn finish<F>(
        &mut self,
        options: &ImageOptions,
        spool: Option<&Mutex<MediaSpool>>,
        progress: &mut F,
    ) -> Result<()>
    where
        F: FnMut(PrepareStats),
    {
        if let Some(last) = self.pending.take() {
            self.flush_single(last, options, spool, progress)?;
        }
        Ok(())
    }
}
