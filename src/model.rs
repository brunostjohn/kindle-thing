use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Inspecting,
    Queued,
    Converting,
    Ready,
    #[serde(alias = "verifying")]
    Copying,
    Complete,
    Failed,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Inspecting => "Reading files",
            Self::Queued => "Queued",
            Self::Converting => "Converting",
            Self::Ready => "Ready to copy",
            Self::Copying => "Copying",
            Self::Complete => "On Kindle",
            Self::Failed => "Failed",
        }
    }

    pub fn active(self) -> bool {
        matches!(self, Self::Inspecting | Self::Converting | Self::Copying)
    }
}

/// Per-book conversion overrides that inherit global `Settings` when `None`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct BookOverrides {
    #[serde(default)]
    pub spread_mode: Option<crate::settings::SpreadMode>,
    #[serde(default)]
    pub crop_margins: Option<bool>,
    #[serde(default)]
    pub slice_webtoons: Option<bool>,
    #[serde(default)]
    pub rainbow_eraser: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean_scans: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub one_bit_bw: Option<bool>,
    #[serde(default)]
    pub facing_pages: Option<bool>,
    #[serde(default)]
    pub webtoon_scroll: Option<bool>,
    #[serde(default)]
    pub hdv_tiles: Option<bool>,
    #[serde(default)]
    pub thumbnails: Option<bool>,
    #[serde(default)]
    pub auto_contrast: Option<bool>,
    #[serde(default)]
    pub comic_sharpen: Option<crate::settings::ComicSharpen>,
    #[serde(default)]
    pub comic_gamma_pct: Option<u16>,
    #[serde(default)]
    pub kindle_model: Option<crate::settings::KindleModel>,
    #[serde(default)]
    pub pdf_reflow: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_mode: Option<crate::settings::PdfMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_stitch_spreads: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generate_xray: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generate_wordwise: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wordwise_difficulty: Option<u8>,
}

impl BookOverrides {
    pub fn is_empty(&self) -> bool {
        self.spread_mode.is_none()
            && self.crop_margins.is_none()
            && self.slice_webtoons.is_none()
            && self.rainbow_eraser.is_none()
            && self.clean_scans.is_none()
            && self.one_bit_bw.is_none()
            && self.facing_pages.is_none()
            && self.webtoon_scroll.is_none()
            && self.hdv_tiles.is_none()
            && self.thumbnails.is_none()
            && self.auto_contrast.is_none()
            && self.comic_sharpen.is_none()
            && self.comic_gamma_pct.is_none()
            && self.kindle_model.is_none()
            && self.pdf_reflow.is_none()
            && self.pdf_mode.is_none()
            && self.auto_stitch_spreads.is_none()
            && self.generate_xray.is_none()
            && self.generate_wordwise.is_none()
            && self.wordwise_difficulty.is_none()
    }

    pub fn count(&self) -> usize {
        usize::from(self.spread_mode.is_some())
            + usize::from(self.crop_margins.is_some())
            + usize::from(self.slice_webtoons.is_some())
            + usize::from(self.rainbow_eraser.is_some())
            + usize::from(self.clean_scans.is_some())
            + usize::from(self.one_bit_bw.is_some())
            + usize::from(self.facing_pages.is_some())
            + usize::from(self.webtoon_scroll.is_some())
            + usize::from(self.hdv_tiles.is_some())
            + usize::from(self.thumbnails.is_some())
            + usize::from(self.auto_contrast.is_some())
            + usize::from(self.comic_sharpen.is_some())
            + usize::from(self.comic_gamma_pct.is_some())
            + usize::from(self.kindle_model.is_some())
            + usize::from(self.pdf_mode.is_some() || self.pdf_reflow.is_some())
            + usize::from(self.auto_stitch_spreads.is_some())
            + usize::from(self.generate_xray.is_some())
            + usize::from(self.generate_wordwise.is_some())
            + usize::from(self.wordwise_difficulty.is_some())
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Book {
    pub id: String,
    pub source: PathBuf,
    pub kind: String,
    pub title: String,
    pub author: String,
    #[serde(default)]
    pub series: String,
    #[serde(default)]
    pub series_index: String,
    #[serde(default)]
    pub isbn: String,
    #[serde(default)]
    pub asin: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub publisher: String,
    #[serde(default)]
    pub pub_date: String,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub sort_title: String,
    #[serde(default)]
    pub author_sort: String,
    pub direction: String,
    pub compress: bool,
    #[serde(default)]
    pub panel_mode: Option<crate::settings::ComicPanelMode>,
    #[serde(default)]
    pub typography_preset_id: Option<String>,
    #[serde(default)]
    pub overrides: BookOverrides,
    #[serde(default)]
    pub trim_leading_pages: usize,
    #[serde(default)]
    pub trim_trailing_pages: usize,
    #[serde(default)]
    pub pdf_detected_comic: bool,
    pub pages: usize,
    pub source_bytes: u64,
    pub output_bytes: u64,
    pub output: Option<PathBuf>,
    pub cover: Option<PathBuf>,
    #[serde(default)]
    pub custom_cover: Option<PathBuf>,
    /// When pulled from the connected Kindle for reprocessing, records the original
    /// `documents/`-relative path so sending back replaces it in-place and preserves `.sdr`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_origin_path: Option<String>,
    pub status: Status,
    pub progress: f32,
    pub message: String,
    #[serde(skip)]
    pub lookup_pending: bool,
    #[serde(skip)]
    pub author_edited: bool,
    #[serde(skip)]
    pub series_edited: bool,
    #[serde(skip)]
    pub isbn_edited: bool,
    #[serde(skip)]
    pub asin_edited: bool,
    #[serde(skip)]
    pub isbn_pending_lookup: bool,
    #[serde(skip)]
    pub manual_lookup: bool,
    #[serde(skip)]
    pub cached_source_ext: Option<String>,
}

impl Book {
    pub fn new(source: PathBuf) -> Self {
        let title = source
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .trim_end_matches(".fb2")
            .to_owned();
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            source,
            title,
            kind: String::new(),
            author: String::new(),
            series: String::new(),
            series_index: String::new(),
            isbn: String::new(),
            asin: String::new(),
            description: String::new(),
            publisher: String::new(),
            pub_date: String::new(),
            language: String::new(),
            tags: Vec::new(),
            sort_title: String::new(),
            author_sort: String::new(),
            direction: "rtl".into(),
            compress: true,
            panel_mode: None,
            typography_preset_id: None,
            overrides: BookOverrides::default(),
            trim_leading_pages: 0,
            trim_trailing_pages: 0,
            pdf_detected_comic: false,
            pages: 0,
            source_bytes: 0,
            output_bytes: 0,
            output: None,
            cover: None,
            custom_cover: None,
            device_origin_path: None,
            status: Status::Inspecting,
            progress: 0.0,
            message: "Reading book details".into(),
            lookup_pending: false,
            author_edited: false,
            series_edited: false,
            isbn_edited: false,
            asin_edited: false,
            isbn_pending_lookup: false,
            manual_lookup: false,
            cached_source_ext: None,
        }
    }

    pub fn is_ebok(&self) -> bool {
        crate::engine::metadata::normalize_asin(&self.asin).is_some()
    }

    pub fn editable(&self) -> bool {
        !self.status.active() && self.status != Status::Complete && !self.kind.is_empty()
    }

    pub fn invalidate_output_on_edit(&mut self) {
        if self.output.is_some() || matches!(self.status, Status::Ready | Status::Failed) {
            self.output = None;
            self.output_bytes = 0;
            self.progress = 0.0;
            self.status = Status::Queued;
            self.message = "Settings updated · ready to convert".into();
        }
    }

    pub fn effective_pdf_mode(
        &self,
        settings: &crate::settings::Settings,
    ) -> crate::settings::PdfMode {
        if let Some(mode) = self.overrides.pdf_mode {
            return mode;
        }
        if let Some(reflow) = self.overrides.pdf_reflow {
            return if reflow {
                crate::settings::PdfMode::Reflow
            } else {
                crate::settings::PdfMode::PrintReplica
            };
        }
        if self.pdf_detected_comic && settings.auto_detect_pdf_comics {
            return crate::settings::PdfMode::Comic;
        }
        if settings.pdf_reflow {
            crate::settings::PdfMode::Reflow
        } else {
            crate::settings::PdfMode::PrintReplica
        }
    }

    pub fn to_convert_job_for_model(
        &self,
        settings: &crate::settings::Settings,
        detected_model: Option<crate::settings::KindleModel>,
    ) -> crate::engine::books::ConvertJob {
        let effective_model = self
            .overrides
            .kindle_model
            .unwrap_or(settings.kindle_model)
            .resolve(detected_model);
        let pdf_mode = self.effective_pdf_mode(settings);
        crate::engine::books::ConvertJob {
            id: self.id.clone(),
            source: self.source.clone(),
            title: self.title.clone(),
            author: self.author.clone(),
            series: self.series.clone(),
            series_index: self.series_index.clone(),
            series_title_format: settings.series_title_format,
            isbn: self.isbn.clone(),
            asin: self.asin.clone(),
            description: self.description.clone(),
            publisher: self.publisher.clone(),
            pub_date: self.pub_date.clone(),
            language: self.language.clone(),
            tags: self.tags.clone(),
            sort_title: self.sort_title.clone(),
            author_sort: self.author_sort.clone(),
            custom_cover: self.custom_cover.clone(),
            direction: self.direction.clone(),
            compress: self.compress,
            spread_mode: self.overrides.spread_mode.unwrap_or(settings.spread_mode),
            crop_margins: self.overrides.crop_margins.unwrap_or(settings.crop_margins),
            slice_webtoons: self
                .overrides
                .slice_webtoons
                .unwrap_or(settings.slice_webtoons),
            rainbow_eraser: self
                .overrides
                .rainbow_eraser
                .unwrap_or_else(|| settings.rainbow_eraser && effective_model.is_color()),
            clean_scans: self.overrides.clean_scans.unwrap_or(settings.clean_scans),
            one_bit_bw: self.overrides.one_bit_bw.unwrap_or(settings.one_bit_bw),
            auto_stitch_spreads: self
                .overrides
                .auto_stitch_spreads
                .unwrap_or(settings.auto_stitch_spreads),
            panel_mode: self.panel_mode.unwrap_or(settings.panel_mode),
            facing_pages: self.overrides.facing_pages.unwrap_or(settings.facing_pages),
            webtoon_scroll: self
                .overrides
                .webtoon_scroll
                .unwrap_or(settings.webtoon_scroll),
            hdv_tiles: self.overrides.hdv_tiles.unwrap_or(settings.hdv_tiles),
            thumbnails: self.overrides.thumbnails.unwrap_or(settings.thumbnails),
            auto_contrast: self
                .overrides
                .auto_contrast
                .unwrap_or(settings.auto_contrast),
            comic_sharpen: self
                .overrides
                .comic_sharpen
                .unwrap_or(settings.comic_sharpen),
            comic_gamma_pct: self
                .overrides
                .comic_gamma_pct
                .unwrap_or(settings.comic_gamma_pct)
                .clamp(
                    crate::settings::MIN_COMIC_GAMMA_PCT,
                    crate::settings::MAX_COMIC_GAMMA_PCT,
                ),
            kindle_model: effective_model,
            trim_leading_pages: self.trim_leading_pages,
            trim_trailing_pages: self.trim_trailing_pages,
            pdf_reflow: pdf_mode == crate::settings::PdfMode::Reflow,
            pdf_comic: pdf_mode == crate::settings::PdfMode::Comic,
            auto_generate_covers: settings.auto_generate_covers,
            generate_xray: self
                .overrides
                .generate_xray
                .unwrap_or(settings.generate_xray),
            generate_wordwise: self
                .overrides
                .generate_wordwise
                .unwrap_or(settings.generate_wordwise),
            wordwise_difficulty: self
                .overrides
                .wordwise_difficulty
                .unwrap_or(settings.wordwise_difficulty)
                .clamp(
                    crate::settings::MIN_WORDWISE_DIFFICULTY,
                    crate::settings::MAX_WORDWISE_DIFFICULTY,
                ),
            typography: settings.typography_for_preset(self.typography_preset_id.as_deref()),
            replace_documents_path: self.device_origin_path.clone(),
        }
    }
}

pub fn human_bytes(bytes: u64) -> String {
    const GIB: u64 = 1_073_741_824;
    const MIB: u64 = 1_048_576;
    const KIB: u64 = 1_024;
    if bytes >= GIB {
        format!("{:.2} GB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        let kb = bytes as f64 / KIB as f64;
        if kb < 100.0 {
            format!("{kb:.1} KB")
        } else {
            format!("{kb:.0} KB")
        }
    } else {
        format!("{bytes} B")
    }
}

#[cfg_attr(feature = "fake-ui", allow(dead_code))]
pub fn restore_books(path: &std::path::Path) -> anyhow::Result<Vec<Book>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut books: Vec<Book> = serde_json::from_slice(&std::fs::read(path)?)?;
    for book in &mut books {
        if book.status.active() {
            book.status = Status::Failed;
            book.message = "Interrupted. Retry when you're ready.".into();
            book.progress = 0.0;
        }
    }
    Ok(books)
}

#[cfg(test)]
mod tests {
    use super::{Book, Status, human_bytes, restore_books};
    use std::path::PathBuf;

    #[test]
    fn interrupted_work_is_recoverable_but_completion_is_retained() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("queue.json");
        let mut interrupted = Book::new("/tmp/book.epub".into());
        interrupted.status = Status::Copying;
        let mut complete = Book::new("/tmp/done.epub".into());
        complete.status = Status::Complete;
        std::fs::write(&path, serde_json::to_vec(&[interrupted, complete]).unwrap()).unwrap();
        let restored = restore_books(&path).unwrap();
        assert_eq!(restored[0].status, Status::Failed);
        assert_eq!(restored[1].status, Status::Complete);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn converted_books_stay_editable_and_invalidate_stale_output_on_edit() {
        let mut book = Book::new("/tmp/comic".into());
        assert!(!book.editable()); // still inspecting / kind empty
        book.kind = "comic".into();
        book.status = Status::Ready;
        book.output = Some(PathBuf::from("/tmp/book.kfx"));
        book.output_bytes = 12345;
        assert!(book.editable());

        book.invalidate_output_on_edit();
        assert_eq!(book.status, Status::Queued);
        assert!(book.output.is_none());
        assert_eq!(book.output_bytes, 0);

        book.status = Status::Complete;
        assert!(!book.editable());
    }

    #[test]
    fn human_bytes_formats_small_and_large_sizes() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(4_096), "4.0 KB");
        assert_eq!(human_bytes(256 * 1024), "256 KB");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(human_bytes(2 * 1024 * 1024 * 1024), "2.00 GB");
    }

    #[test]
    fn pdf_mode_resolution_and_overrides_avoid_double_counting() {
        use crate::settings::{PdfMode, Settings};

        let mut settings = Settings::default();
        let mut book = Book::new(PathBuf::from("/tmp/comic.pdf"));
        assert!(book.overrides.is_empty());
        assert_eq!(book.overrides.count(), 0);
        assert_eq!(book.effective_pdf_mode(&settings), PdfMode::PrintReplica);

        // Auto-detected comic PDF obeys settings.auto_detect_pdf_comics
        book.pdf_detected_comic = true;
        assert_eq!(book.effective_pdf_mode(&settings), PdfMode::Comic);
        let job = book.to_convert_job_for_model(&settings, None);
        assert!(job.pdf_comic);
        assert!(!job.pdf_reflow);
        assert!(job.clean_scans);

        settings.auto_detect_pdf_comics = false;
        assert_eq!(book.effective_pdf_mode(&settings), PdfMode::PrintReplica);
        settings.pdf_reflow = true;
        assert_eq!(book.effective_pdf_mode(&settings), PdfMode::Reflow);

        // Legacy pdf_reflow override still works when pdf_mode is None
        book.overrides.pdf_reflow = Some(false);
        assert_eq!(book.overrides.count(), 1);
        assert_eq!(book.effective_pdf_mode(&settings), PdfMode::PrintReplica);

        // Explicit pdf_mode overrides legacy pdf_reflow and does NOT double-count
        book.overrides.pdf_mode = Some(PdfMode::Comic);
        book.overrides.clean_scans = Some(false);
        assert!(!book.overrides.is_empty());
        assert_eq!(book.overrides.count(), 2);
        assert_eq!(book.effective_pdf_mode(&settings), PdfMode::Comic);

        let overridden_job = book.to_convert_job_for_model(&settings, None);
        assert!(overridden_job.pdf_comic);
        assert!(!overridden_job.pdf_reflow);
        assert!(!overridden_job.clean_scans);

        book.overrides.clear();
        assert!(book.overrides.is_empty());
        assert_eq!(book.overrides.count(), 0);
    }

    #[test]
    fn rainbow_eraser_only_defaults_on_for_color_kindles() {
        use crate::settings::{KindleModel, Settings};

        let settings = Settings::default();
        assert!(settings.rainbow_eraser);
        let book = Book::new(PathBuf::from("/tmp/manga.cbz"));

        // B&W Paperwhite 12 must NOT run Kaleido color rainbow eraser by default.
        let bw_job = book.to_convert_job_for_model(&settings, Some(KindleModel::Paperwhite12));
        assert!(!bw_job.rainbow_eraser);

        // Colorsoft DOES enable rainbow eraser by default.
        let color_job = book.to_convert_job_for_model(&settings, Some(KindleModel::Colorsoft));
        assert!(color_job.rainbow_eraser);

        // Explicit per-book override always wins.
        let mut forced = book.clone();
        forced.overrides.rainbow_eraser = Some(true);
        let forced_job =
            forced.to_convert_job_for_model(&settings, Some(KindleModel::Paperwhite12));
        assert!(forced_job.rainbow_eraser);
    }
}
