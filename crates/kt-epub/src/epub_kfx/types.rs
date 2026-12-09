use super::css_sheet::ChapterCss;
use super::style_key::StyleKey;
use crate::epub_rich::{FontFaceSpec, FootnoteRole, RichCssProps, ShadowSpec};
use crate::kfx_extras::{IllustratedTrigger, ListStyleKind, TableMetrics};
use kt_kvg::{KvgDrawing, MathMlBlock, PathBundleBuilder};
use kt_media::images::MediaBlob;
use std::collections::BTreeSet;

// ============================================================================
// Intermediate Book Model
// ============================================================================

#[derive(Clone, Debug)]
pub(super) struct InlineSpan {
    pub(super) offset: usize,
    pub(super) len: usize,
    pub(super) style: Option<StyleKey>,
    pub(super) href: Option<String>,
    pub(super) is_note_ref: bool,
    pub(super) ruby_text: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct TextBlock {
    pub(super) eid: i64,
    pub(super) text: String,
    pub(super) style: StyleKey,
    pub(super) heading_level: Option<u8>,
    pub(super) spans: Vec<InlineSpan>,
    pub(super) footnote_role: Option<FootnoteRole>,
    pub(super) is_sidebar: bool,
    pub(super) is_caption: bool,
}

#[derive(Clone, Debug)]
pub(super) struct TableCellData {
    pub(super) cell_eid: i64,
    pub(super) is_header: bool,
    pub(super) colspan: u16,
    pub(super) rowspan: u16,
    pub(super) cell_style: StyleKey,
    pub(super) block: TextBlock,
}

#[derive(Clone, Debug)]
pub(super) struct TableRowData {
    pub(super) row_eid: i64,
    pub(super) cells: Vec<TableCellData>,
}

#[derive(Clone, Debug)]
pub(super) struct ListItemData {
    pub(super) eid: i64,
    pub(super) children: Vec<StoryItem>,
}

#[derive(Clone, Debug)]
pub(super) enum StoryItem {
    Text(TextBlock),
    Image {
        eid: i64,
        res_name: String,
        alt: String,
        style: StyleKey,
        pan_zoom: bool,
    },
    Kvg {
        eid: i64,
        drawing: KvgDrawing,
        style: StyleKey,
    },
    Math {
        eid: i64,
        seg_eid: i64,
        kvg_eid: i64,
        block: MathMlBlock,
        style: StyleKey,
    },
    Hr {
        eid: i64,
        style: StyleKey,
    },
    List {
        eid: i64,
        ordered: bool,
        depth: usize,
        list_style_kind: Option<ListStyleKind>,
        style: StyleKey,
        items: Vec<ListItemData>,
    },
    Table {
        eid: i64,
        caption: Option<Box<TextBlock>>,
        border_collapse: bool,
        metrics: TableMetrics,
        header_eid: Option<i64>,
        header_rows: Vec<TableRowData>,
        body_eid: Option<i64>,
        body_rows: Vec<TableRowData>,
        style: Box<StyleKey>,
    },
    Container {
        eid: i64,
        style: StyleKey,
        is_sidebar: bool,
        footnote_role: Option<FootnoteRole>,
        items: Vec<StoryItem>,
    },
}

impl StoryItem {
    pub(super) fn eid(&self) -> i64 {
        match self {
            StoryItem::Text(tb) => tb.eid,
            StoryItem::Image { eid, .. }
            | StoryItem::Kvg { eid, .. }
            | StoryItem::Math { eid, .. }
            | StoryItem::Hr { eid, .. }
            | StoryItem::List { eid, .. }
            | StoryItem::Table { eid, .. }
            | StoryItem::Container { eid, .. } => *eid,
        }
    }
}

pub(super) struct ChapterSection {
    pub(super) sec_name: String,
    pub(super) story_name: String,
    pub(super) template_eid: i64,
    pub(super) cover_dims: Option<(u32, u32)>,
    pub(super) items: Vec<StoryItem>,
    pub(super) used_resources: BTreeSet<String>,
    pub(super) illustrated_triggers: Vec<IllustratedTrigger>,
    pub(super) body_writing_mode_sid: Option<u32>,
}

pub(super) struct ImageAsset {
    pub(super) res_name: String,
    pub(super) raw_name: String,
    pub(super) format_sid: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) has_rst_marker: bool,
    pub(super) blob: MediaBlob,
}

#[derive(Clone, Debug)]
pub(super) struct TocEntry {
    pub(super) label: String,
    pub(super) href: String,
    pub(super) children: Vec<TocEntry>,
}

#[derive(Clone, Debug)]
pub(super) struct HeadingEntry {
    pub(super) level: u8,
    pub(super) eid: i64,
}

#[derive(Clone, Default)]
pub(super) struct BlockContext {
    pub(super) in_blockquote: bool,
    pub(super) list_depth: usize,
    pub(super) container_depth: usize,
    pub(super) inherited_align: Option<u8>,
    pub(super) inherited_italic: bool,
    pub(super) inherited_bold: bool,
    pub(super) inherited_text_color: Option<u32>,
    pub(super) inherited_text_shadow: Option<ShadowSpec>,
    pub(super) inherited_font_family: Option<String>,
    pub(super) inherited_writing_mode_sid: Option<u32>,
    pub(super) inherited_bidi_unicode_sid: Option<u32>,
    pub(super) inherited_hyphens: Option<bool>,
    pub(super) footnote_role: Option<FootnoteRole>,
    pub(super) footnote_tagged_by_ancestor: bool,
    pub(super) in_sidebar: bool,
    pub(super) sidebar_tagged_by_ancestor: bool,
    pub(super) in_figure: bool,
    pub(super) dir_sid: Option<u32>,
}

// ============================================================================
// Send Intermediate Chapter AST (enables Parallel Spine Parsing & Image Transcoding)
// ============================================================================

pub(super) struct DraftTableCaption {
    pub(super) id: Option<String>,
    pub(super) text: String,
    pub(super) style: StyleKey,
    pub(super) spans: Vec<InlineSpan>,
}

pub(super) struct DraftTableCell {
    pub(super) id: Option<String>,
    pub(super) is_header: bool,
    pub(super) colspan: u16,
    pub(super) rowspan: u16,
    pub(super) cell_style: StyleKey,
    pub(super) text: String,
    pub(super) text_style: StyleKey,
    pub(super) spans: Vec<InlineSpan>,
}

pub(super) struct DraftTableRow {
    pub(super) cells: Vec<DraftTableCell>,
}

pub(super) struct DraftListItem {
    pub(super) id: Option<String>,
    pub(super) children: Vec<DraftItem>,
}

pub(super) enum DraftItem {
    PendingId(String),
    PendingBg(String),
    Text {
        id: Option<String>,
        text: String,
        style: StyleKey,
        heading_level: Option<u8>,
        spans: Vec<InlineSpan>,
        footnote_role: Option<FootnoteRole>,
        is_sidebar: bool,
        is_caption: bool,
    },
    Image {
        id: Option<String>,
        zip_path: String,
        alt: String,
        style: StyleKey,
    },
    Kvg {
        id: Option<String>,
        drawing: KvgDrawing,
        style: StyleKey,
    },
    Math {
        id: Option<String>,
        block: MathMlBlock,
        style: StyleKey,
    },
    Hr {
        id: Option<String>,
        style: StyleKey,
    },
    List {
        id: Option<String>,
        ordered: bool,
        depth: usize,
        list_style_kind: Option<ListStyleKind>,
        rich: Option<Box<RichCssProps>>,
        items: Vec<DraftListItem>,
    },
    Table {
        id: Option<String>,
        caption: Option<Box<DraftTableCaption>>,
        border_collapse: bool,
        metrics: TableMetrics,
        rows: Vec<(bool, DraftTableRow)>, // (is_header_row, row) in exact DOM order
        style: Box<StyleKey>,
    },
    Figcaption {
        clean_cap: String,
        items: Vec<DraftItem>,
    },
    Container {
        id: Option<String>,
        style: StyleKey,
        is_sidebar: bool,
        footnote_role: Option<FootnoteRole>,
        items: Vec<DraftItem>,
    },
}

pub(super) struct DraftChapter {
    pub(super) doc_path: String,
    pub(super) items: Vec<DraftItem>,
    pub(super) referenced_images: Vec<String>,
    pub(super) local_paths: PathBundleBuilder,
    pub(super) font_specs: Vec<FontFaceSpec>,
    pub(super) plain_text_buf: String,
    pub(super) chapter_heading: Option<String>,
    pub(super) has_vertical_writing: bool,
    pub(super) has_horizontal_writing: bool,
    pub(super) body_writing_mode_sid: Option<u32>,
    pub(super) has_mathml: bool,
    pub(super) has_ruby: bool,
    pub(super) has_footnotes: bool,
}

pub(super) struct DraftWalkState<'a> {
    pub(super) doc_path: String,
    pub(super) sheet: &'a ChapterCss<'a>,
    pub(super) items: Vec<DraftItem>,
    pub(super) referenced_images: Vec<String>,
    pub(super) local_paths: PathBundleBuilder,
    pub(super) plain_text_buf: String,
    pub(super) chapter_heading: Option<String>,
    pub(super) auto_drop_caps: bool,
    pub(super) just_saw_heading: bool,
    pub(super) has_vertical_writing: bool,
    pub(super) has_horizontal_writing: bool,
    pub(super) body_writing_mode_sid: Option<u32>,
    pub(super) has_mathml: bool,
    pub(super) has_ruby: bool,
    pub(super) has_footnotes: bool,
}

impl<'a> DraftWalkState<'a> {
    pub(super) fn note_plain_text(&mut self, text: &str, heading_level: Option<u8>) {
        if heading_level.is_some() && self.chapter_heading.is_none() && !text.trim().is_empty() {
            self.chapter_heading = Some(text.trim().chars().take(80).collect());
        }
        // Keep sidecar text extraction fast & bounded (~120 KB per chapter is plenty for X-Ray/Word Wise)
        if self.plain_text_buf.len() < 120_000 {
            if !self.plain_text_buf.is_empty() {
                self.plain_text_buf.push('\n');
            }
            self.plain_text_buf.push_str(text);
        }
    }
}
