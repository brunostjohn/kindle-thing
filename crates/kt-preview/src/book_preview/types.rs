use kt_core::settings::{KindleModel, PdfMode};
use kt_epub::typography::{CustomCssOverrides, LiveTextAlign, TypographyConfig};
use std::path::PathBuf;

pub(super) const MAX_XML_ENTRY_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const MAX_CHAPTER_BYTES: u64 = 8 * 1024 * 1024;
pub(super) const MAX_CSS_BYTES: u64 = 1024 * 1024;
pub(super) const MAX_IMAGE_ENTRY_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const MAX_INLINE_IMAGES_PER_SECTION: usize = 16;
pub(super) const MAX_BLOCKS_PER_SECTION: usize = 450;
pub(super) const INLINE_IMAGE_MAX_EDGE: u32 = 680;
pub(super) const RASTER_PAGE_MAX_EDGE: u32 = 1100;
pub(super) const COVER_PREVIEW_MAX_EDGE: u32 = 960;

#[derive(Clone, Debug)]
pub struct BookPreviewRequest {
    /// `None` opens at the default initial section (first reading chapter when
    /// available, or section 0). `Some(idx)` lazily loads that specific section.
    pub section_index: Option<usize>,
    pub typography: TypographyConfig,
    pub apply_processing: bool,
    pub kindle_model: KindleModel,
    pub pdf_mode: PdfMode,
    pub auto_generate_covers: bool,
    pub title: String,
    pub author: String,
    pub series: String,
    pub series_index: String,
    pub custom_cover: Option<PathBuf>,
}

impl Default for BookPreviewRequest {
    fn default() -> Self {
        Self {
            section_index: None,
            typography: TypographyConfig::default(),
            apply_processing: true,
            kindle_model: KindleModel::Paperwhite12,
            pdf_mode: PdfMode::PrintReplica,
            auto_generate_covers: true,
            title: String::new(),
            author: String::new(),
            series: String::new(),
            series_index: String::new(),
            custom_cover: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookPreviewSectionSummary {
    pub index: usize,
    pub title: String,
    pub is_cover: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookPreviewSpan {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    pub underline: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BookPreviewBlock {
    Heading {
        level: u8,
        text: String,
        align: Option<LiveTextAlign>,
    },
    Paragraph {
        spans: Vec<BookPreviewSpan>,
        align: Option<LiveTextAlign>,
        is_chapter_lead: bool,
    },
    Blockquote {
        text: String,
    },
    CodeBlock {
        lines: Vec<String>,
    },
    ListItem {
        marker: String,
        spans: Vec<BookPreviewSpan>,
    },
    HorizontalRule,
    Image {
        jpeg_bytes: Vec<u8>,
        width: u32,
        height: u32,
        alt: String,
    },
    Table {
        rows: Vec<Vec<String>>,
    },
}

#[derive(Clone, Debug)]
pub enum BookPreviewContent {
    Reflow {
        chapter_title: String,
        blocks: Vec<BookPreviewBlock>,
        effective_css: CustomCssOverrides,
        publisher_sans: bool,
        applied_drop_caps: bool,
    },
    RasterPage {
        jpeg_bytes: Vec<u8>,
        caption: String,
        is_cover: bool,
        is_generated_cover: bool,
    },
}

#[derive(Clone, Debug)]
pub struct BookPreviewOutput {
    pub section_index: usize,
    pub total_sections: usize,
    pub sections: Vec<BookPreviewSectionSummary>,
    pub book_title: String,
    pub is_pdf_print_replica: bool,
    pub is_fixed_layout: bool,
    pub processing_badges: Vec<String>,
    pub content: BookPreviewContent,
}
