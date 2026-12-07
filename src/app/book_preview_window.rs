use super::KindleThing;
use super::components::{
    CachedWindowTitleBar, SegmentedGroup, decode_render_image_from_bytes, measure_text_px,
    measure_tracked_word_px, preview_serif_family, rgb_to_hsla,
};
use crate::{
    appearance,
    engine::{
        book_preview::{
            BookPreviewBlock, BookPreviewContent, BookPreviewOutput, BookPreviewSectionSummary,
            BookPreviewSpan,
        },
        typography::{
            CustomCssOverrides, LivePalette, LiveTextAlign, PreviewTheme, PreviewViewport,
            ReadingPreset, TypographyConfig, mix_rgb, split_drop_cap_char,
        },
    },
    settings::{KindleModel, PdfMode, SavedTypographyPreset},
};
use gpui_kit::{
    assets::IconName as I,
    component::{
        ActiveTheme as _, Disableable as _, IndexPath, Sizable as _,
        button::{Button, ButtonVariants as _},
        select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState},
        switch::Switch,
    },
    prelude::FluentBuilder,
    *,
};
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    rc::Rc,
    sync::Arc,
};

const DEFAULT_FONT_SCALE_PCT: u16 = 100;
const MIN_FONT_SCALE_PCT: u16 = 75;
const MAX_FONT_SCALE_PCT: u16 = 150;
const FONT_SCALE_STEP: u16 = 10;

fn format_book_preview_title(book_title: &str) -> String {
    let trimmed = book_title.trim();
    if trimmed.is_empty() {
        "Book · Preview".to_owned()
    } else {
        format!("{trimmed} · Preview")
    }
}

fn viewport_for_kindle_model(model: KindleModel) -> PreviewViewport {
    match model {
        KindleModel::Scribe | KindleModel::ScribeColorsoft => PreviewViewport::Scribe,
        KindleModel::Basic => PreviewViewport::Basic,
        KindleModel::Auto
        | KindleModel::Paperwhite11
        | KindleModel::Paperwhite12
        | KindleModel::Colorsoft
        | KindleModel::Oasis => PreviewViewport::Paperwhite,
    }
}

#[derive(Clone, Debug)]
struct ChapterSelectItem {
    index: usize,
    title: String,
    is_cover: bool,
}

impl SelectItem for ChapterSelectItem {
    type Value = usize;

    fn title(&self) -> SharedString {
        SharedString::from(self.title.clone())
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(self.title.clone()),
            )
            .when(self.is_cover, |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(muted)
                        .child("Cover"),
                )
            })
    }

    fn matches(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        q.is_empty() || self.title.to_ascii_lowercase().contains(&q)
    }

    fn value(&self) -> &Self::Value {
        &self.index
    }
}

#[derive(Clone, Debug)]
struct PresetSelectItem {
    id: Option<String>,
    label: String,
    summary: String,
}

impl SelectItem for PresetSelectItem {
    type Value = Option<String>;

    fn title(&self) -> SharedString {
        SharedString::from(self.label.clone())
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_0p5()
            .py_0p5()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .truncate()
                    .child(self.label.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .truncate()
                    .child(self.summary.clone()),
            )
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

fn build_preset_select_items(presets: &[SavedTypographyPreset]) -> Vec<PresetSelectItem> {
    let mut items = Vec::with_capacity(presets.len() + 1);
    items.push(PresetSelectItem {
        id: None,
        label: "Publisher defaults".to_owned(),
        summary: "Keep original book styling".to_owned(),
    });
    for p in presets {
        items.push(PresetSelectItem {
            id: Some(p.id.clone()),
            label: p.name.clone(),
            summary: p.summary(),
        });
    }
    items
}

#[derive(Clone, Debug)]
pub struct BookPreviewInit {
    pub book_id: String,
    pub book_title: String,
    pub is_pdf: bool,
    pub pdf_mode: PdfMode,
    pub kindle_model: KindleModel,
    pub typography: TypographyConfig,
    pub active_preset_id: Option<String>,
    pub presets: Vec<SavedTypographyPreset>,
    pub editable: bool,
    pub render_signature: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PaginationKey {
    request_gen: u64,
    section_index: usize,
    viewport: PreviewViewport,
    font_scale_pct: u16,
    apply_processing: bool,
    typography_fp: String,
    css_hash: u64,
}

#[derive(Clone, Debug)]
struct StyledWord {
    text: String,
    bold: bool,
    italic: bool,
    code: bool,
    strike: bool,
    underline: bool,
}

#[derive(Clone, Debug)]
struct StyledLine {
    words: Vec<StyledWord>,
    is_last: bool,
}

#[derive(Clone, Debug)]
enum PageItem {
    Heading {
        lines: Vec<String>,
        font_px: f32,
        line_h: f32,
        align: LiveTextAlign,
        show_rule: bool,
        height_px: f32,
    },
    DropCapLead {
        drop_char: char,
        drop_w: f32,
        drop_h: f32,
        top_lines: Vec<StyledLine>,
        narrow_w: f32,
        align: LiveTextAlign,
        height_px: f32,
    },
    BodyLine {
        line: StyledLine,
        avail_w: f32,
        indent_px: f32,
        align: LiveTextAlign,
        is_para_end: bool,
        para_gap_px: f32,
        height_px: f32,
    },
    BlockquoteLine {
        text: String,
        is_first: bool,
        is_last: bool,
        height_px: f32,
    },
    CodeBlock {
        lines: Vec<String>,
        code_px: f32,
        code_lh: f32,
        height_px: f32,
    },
    ListItemLine {
        marker: Option<String>,
        line: StyledLine,
        height_px: f32,
    },
    HorizontalRule {
        height_px: f32,
    },
    Image {
        block_idx: usize,
        render_w: f32,
        render_h: f32,
        alt: String,
        height_px: f32,
    },
    Table {
        rows: Vec<Vec<String>>,
        height_px: f32,
    },
}

impl PageItem {
    fn height_px(&self) -> f32 {
        match self {
            Self::Heading { height_px, .. }
            | Self::DropCapLead { height_px, .. }
            | Self::BodyLine { height_px, .. }
            | Self::BlockquoteLine { height_px, .. }
            | Self::CodeBlock { height_px, .. }
            | Self::ListItemLine { height_px, .. }
            | Self::HorizontalRule { height_px }
            | Self::Image { height_px, .. }
            | Self::Table { height_px, .. } => *height_px,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct PaginatedPage {
    items: Vec<PageItem>,
}

struct ReflowMetrics {
    screen_w: f32,
    screen_h: f32,
    pad_left: f32,
    pad_right: f32,
    content_w: f32,
    body_px: f32,
    line_step_px: f32,
    para_gap_px: f32,
    indent_px: f32,
    text_align: LiveTextAlign,
    tracking_px: f32,
    code_px: f32,
    code_lh: f32,
    header_h: f32,
    footer_h: f32,
    body_avail_h: f32,
    body_family: SharedString,
    mono_family: SharedString,
}

pub struct BookPreviewWindow {
    parent: WeakEntity<KindleThing>,
    pub book_id: String,
    book_title: String,
    is_pdf: bool,
    pdf_mode: PdfMode,
    kindle_model: KindleModel,
    typography: TypographyConfig,
    active_preset_id: Option<String>,
    presets: Vec<SavedTypographyPreset>,
    editable: bool,
    render_signature: u64,

    apply_processing: bool,
    viewport: PreviewViewport,
    preview_theme: PreviewTheme,
    font_scale_pct: u16,

    section_index: usize,
    total_sections: usize,
    sections: Vec<BookPreviewSectionSummary>,
    page_in_section: usize,
    pending_open_at_last_page: bool,
    loaded_output: Option<BookPreviewOutput>,

    paginated_key: Option<PaginationKey>,
    paginated_pages: Vec<PaginatedPage>,

    loading: bool,
    request_gen: u64,
    decode_gen: u64,
    raster_image: Option<Arc<RenderImage>>,
    inline_images: HashMap<usize, Arc<RenderImage>>,
    decoded_inline_key: Option<(usize, usize, u64)>,
    status_hint: Option<String>,

    chapter_select: Entity<SelectState<SearchableVec<ChapterSelectItem>>>,
    preset_select: Entity<SelectState<SearchableVec<PresetSelectItem>>>,
    syncing_selects: bool,

    last_window_title: String,
    title_bar_view: Entity<CachedWindowTitleBar>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl BookPreviewWindow {
    pub fn new(
        parent: WeakEntity<KindleThing>,
        init: BookPreviewInit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        appearance::apply_system(window, cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let initial_title = format_book_preview_title(&init.book_title);

        let weak_close_bar = cx.entity().downgrade();
        let title_bar_view = cx.new(|_| {
            CachedWindowTitleBar::new(
                initial_title.clone(),
                Some(Rc::new(move |window, cx| {
                    let _ = weak_close_bar.update(cx, |this, cx| {
                        this.clear_resources(cx);
                        this.notify_parent_closed(cx);
                    });
                    window.remove_window();
                })),
            )
        });

        let chapter_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(Vec::<ChapterSelectItem>::new()),
                None,
                window,
                cx,
            )
            .searchable(true)
        });

        let preset_items = build_preset_select_items(&init.presets);
        let initial_preset_ix = preset_items
            .iter()
            .position(|item| item.id == init.active_preset_id)
            .map(|row| IndexPath::default().row(row));
        let preset_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(preset_items),
                initial_preset_ix,
                window,
                cx,
            )
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(
            cx.subscribe_in(&chapter_select, window, |this, _, event, _, cx| {
                if this.syncing_selects {
                    return;
                }
                if let SelectEvent::Confirm(Some(section_idx)) = event {
                    let idx = *section_idx;
                    if idx != this.section_index || this.page_in_section != 0 {
                        this.pending_open_at_last_page = false;
                        this.request_section(Some(idx), this.apply_processing, cx);
                    }
                }
            }),
        );
        subscriptions.push(
            cx.subscribe_in(&preset_select, window, |this, _, event, _, cx| {
                if this.syncing_selects || !this.editable {
                    return;
                }
                if let SelectEvent::Confirm(Some(preset_id)) = event {
                    let chosen = preset_id.clone();
                    let book_id = this.book_id.clone();
                    let _ = this.parent.update(cx, |app, cx| {
                        app.assign_book_typography_preset(&book_id, chosen, cx);
                    });
                }
            }),
        );

        let weak = cx.entity().downgrade();
        subscriptions.push(window.observe_window_appearance(move |window, cx| {
            let _ = weak.update(cx, |this, cx| {
                appearance::apply_system(window, cx);
                this.title_bar_view.update(cx, |_, cx| cx.notify());
                cx.notify();
            });
        }));

        let weak_close = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_, cx| {
            let _ = weak_close.update(cx, |this, cx| {
                this.clear_resources(cx);
                this.notify_parent_closed(cx);
            });
            true
        });

        let viewport = viewport_for_kindle_model(init.kindle_model);

        Self {
            parent,
            book_id: init.book_id,
            book_title: init.book_title,
            is_pdf: init.is_pdf,
            pdf_mode: init.pdf_mode,
            kindle_model: init.kindle_model,
            typography: init.typography,
            active_preset_id: init.active_preset_id,
            presets: init.presets,
            editable: init.editable,
            render_signature: init.render_signature,

            apply_processing: true,
            viewport,
            preview_theme: PreviewTheme::EInkLight,
            font_scale_pct: DEFAULT_FONT_SCALE_PCT,

            section_index: 0,
            total_sections: 1,
            sections: Vec::new(),
            page_in_section: 0,
            pending_open_at_last_page: false,
            loaded_output: None,

            paginated_key: None,
            paginated_pages: Vec::new(),

            loading: false,
            request_gen: 0,
            decode_gen: 0,
            raster_image: None,
            inline_images: HashMap::new(),
            decoded_inline_key: None,
            status_hint: None,

            chapter_select,
            preset_select,
            syncing_selects: false,

            last_window_title: initial_title,
            title_bar_view,
            focus,
            _subscriptions: subscriptions,
        }
    }

    pub fn clear_resources(&mut self, cx: &mut Context<Self>) {
        self.request_gen = self.request_gen.wrapping_add(1);
        self.decode_gen = self.decode_gen.wrapping_add(1);
        if let Some(prev) = self.raster_image.take() {
            cx.drop_image(prev, None);
        }
        self.clear_inline_images(cx);
    }

    fn clear_inline_images(&mut self, cx: &mut Context<Self>) {
        for (_, img) in self.inline_images.drain() {
            cx.drop_image(img, None);
        }
        self.decoded_inline_key = None;
    }

    fn notify_parent_closed(&self, cx: &mut Context<Self>) {
        let _ = self.parent.update(cx, |app, _| {
            app.on_book_preview_window_closed();
        });
    }

    pub fn begin_request(&mut self, cx: &mut Context<Self>) -> u64 {
        self.request_gen = self.request_gen.wrapping_add(1);
        self.loading = true;
        cx.notify();
        self.request_gen
    }

    fn sync_window_title(&mut self, title: &str, window: &mut Window, cx: &mut Context<Self>) {
        let next = format_book_preview_title(title);
        if self.last_window_title != next {
            self.last_window_title = next.clone();
            self.title_bar_view
                .update(cx, |bar, cx| bar.set_title(next.clone(), cx));
            window.set_window_title(&next);
        }
    }

    fn sync_preset_select(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = build_preset_select_items(&self.presets);
        let active_id = self.active_preset_id.clone();
        self.syncing_selects = true;
        self.preset_select.update(cx, |sel, cx| {
            sel.set_items(SearchableVec::new(items), window, cx);
            sel.set_selected_value(&active_id, window, cx);
        });
        self.syncing_selects = false;
    }

    fn sync_chapter_select(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items: Vec<ChapterSelectItem> = self
            .sections
            .iter()
            .map(|s| ChapterSelectItem {
                index: s.index,
                title: s.title.clone(),
                is_cover: s.is_cover,
            })
            .collect();
        let active_idx = self.section_index;
        self.syncing_selects = true;
        self.chapter_select.update(cx, |sel, cx| {
            sel.set_items(SearchableVec::new(items), window, cx);
            sel.set_selected_value(&active_idx, window, cx);
        });
        self.syncing_selects = false;
    }

    pub fn load_book(
        &mut self,
        init: BookPreviewInit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (u64, Option<usize>, bool) {
        let changed = self.book_id != init.book_id;
        self.book_id = init.book_id;
        self.book_title = init.book_title;
        self.is_pdf = init.is_pdf;
        self.pdf_mode = init.pdf_mode;
        self.kindle_model = init.kindle_model;
        self.typography = init.typography;
        self.active_preset_id = init.active_preset_id;
        self.presets = init.presets;
        self.editable = init.editable;
        self.render_signature = init.render_signature;
        self.sync_window_title(&self.book_title.clone(), window, cx);
        self.sync_preset_select(window, cx);

        let target_section = if changed {
            self.viewport = viewport_for_kindle_model(self.kindle_model);
            self.section_index = 0;
            self.total_sections = 1;
            self.sections.clear();
            self.page_in_section = 0;
            self.pending_open_at_last_page = false;
            self.loaded_output = None;
            self.paginated_key = None;
            self.paginated_pages.clear();
            self.status_hint = None;
            self.decode_gen = self.decode_gen.wrapping_add(1);
            if let Some(prev) = self.raster_image.take() {
                cx.drop_image(prev, None);
            }
            self.clear_inline_images(cx);
            None
        } else {
            Some(self.section_index)
        };
        let req_id = self.begin_request(cx);
        (req_id, target_section, self.apply_processing)
    }

    pub fn sync_book_state(
        &mut self,
        init: BookPreviewInit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.book_id != init.book_id {
            return;
        }
        let render_changed = self.render_signature != init.render_signature;
        let presets_changed =
            self.presets != init.presets || self.active_preset_id != init.active_preset_id;
        let pdf_mode_changed = self.pdf_mode != init.pdf_mode;

        self.book_title = init.book_title;
        self.is_pdf = init.is_pdf;
        self.pdf_mode = init.pdf_mode;
        self.kindle_model = init.kindle_model;
        self.typography = init.typography;
        self.active_preset_id = init.active_preset_id;
        self.presets = init.presets;
        self.editable = init.editable;
        self.render_signature = init.render_signature;

        self.sync_window_title(&self.book_title.clone(), window, cx);
        if presets_changed {
            self.sync_preset_select(window, cx);
        }
        if render_changed {
            let section_opt = if pdf_mode_changed {
                self.page_in_section = 0;
                None
            } else {
                Some(self.section_index)
            };
            self.request_section(section_opt, self.apply_processing, cx);
        } else {
            cx.notify();
        }
    }

    pub fn apply_preview_ready(
        &mut self,
        book_id: &str,
        request_id: u64,
        output: BookPreviewOutput,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.book_id != book_id || request_id != self.request_gen {
            return;
        }
        self.status_hint = None;
        self.section_index = output.section_index;
        self.total_sections = output.total_sections.max(1);
        let sections_changed = self.sections != output.sections;
        self.sections = output.sections.clone();
        if sections_changed
            || self.chapter_select.read(cx).selected_value() != Some(&self.section_index)
        {
            self.sync_chapter_select(window, cx);
        }

        // Invalidate previous chapter's pagination & inline image textures
        self.paginated_key = None;
        self.paginated_pages.clear();
        self.clear_inline_images(cx);

        match &output.content {
            BookPreviewContent::RasterPage { jpeg_bytes, .. } => {
                self.page_in_section = 0;
                self.pending_open_at_last_page = false;
                let bytes = jpeg_bytes.clone();
                self.loaded_output = Some(output);
                self.decode_gen = self.decode_gen.wrapping_add(1);
                let generation = self.decode_gen;
                cx.spawn(async move |this, cx| {
                    let decoded = cx
                        .background_executor()
                        .spawn(async move { decode_render_image_from_bytes(&bytes) })
                        .await;
                    let _ = this.update(cx, |win, cx| {
                        if win.decode_gen != generation {
                            if let Some(img) = decoded {
                                cx.drop_image(img, None);
                            }
                            return;
                        }
                        win.loading = false;
                        if let Some(next_image) = decoded {
                            if let Some(prev) = win.raster_image.replace(next_image) {
                                cx.drop_image(prev, None);
                            }
                        } else {
                            win.status_hint = Some("Couldn't decode preview image.".to_owned());
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            BookPreviewContent::Reflow { .. } => {
                if let Some(prev) = self.raster_image.take() {
                    cx.drop_image(prev, None);
                }
                if !self.pending_open_at_last_page {
                    self.page_in_section = 0;
                }
                self.loaded_output = Some(output);
                self.loading = false;
                cx.notify();
            }
        }
    }

    pub fn apply_preview_error(
        &mut self,
        book_id: &str,
        request_id: u64,
        message: String,
        cx: &mut Context<Self>,
    ) {
        if self.book_id != book_id || request_id != self.request_gen {
            return;
        }
        self.loading = false;
        self.pending_open_at_last_page = false;
        self.status_hint = Some(message);
        cx.notify();
    }

    pub fn set_loading_failed(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            self.loading = false;
            cx.notify();
        }
    }

    fn request_section(
        &mut self,
        section_index: Option<usize>,
        apply_processing: bool,
        cx: &mut Context<Self>,
    ) {
        self.apply_processing = apply_processing;
        if let Some(idx) = section_index {
            self.section_index = idx.min(self.total_sections.saturating_sub(1));
        }
        self.status_hint = None;
        let request_id = self.begin_request(cx);
        let book_id = self.book_id.clone();
        let sent = self
            .parent
            .update(cx, |app, cx| {
                app.request_book_preview_for_book(
                    &book_id,
                    request_id,
                    section_index,
                    apply_processing,
                    cx,
                )
            })
            .unwrap_or(false);
        if !sent {
            self.loading = false;
            self.status_hint = Some("Preview engine is unavailable.".to_owned());
        }
        cx.notify();
    }

    fn go_prev_page(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        if self.page_in_section > 0 {
            self.page_in_section -= 1;
            cx.notify();
        } else if self.section_index > 0 {
            let prev_section = self.section_index - 1;
            self.pending_open_at_last_page = true;
            self.request_section(Some(prev_section), self.apply_processing, cx);
        }
    }

    fn go_next_page(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        let is_reflow = matches!(
            self.loaded_output.as_ref().map(|o| &o.content),
            Some(BookPreviewContent::Reflow { .. })
        );
        let pages_in_section = if is_reflow {
            self.paginated_pages.len().max(1)
        } else {
            1
        };
        if self.page_in_section + 1 < pages_in_section {
            self.page_in_section += 1;
            cx.notify();
        } else if self.section_index + 1 < self.total_sections {
            let next_section = self.section_index + 1;
            self.pending_open_at_last_page = false;
            self.request_section(Some(next_section), self.apply_processing, cx);
        }
    }

    fn go_prev_section(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.section_index == 0 {
            return;
        }
        self.pending_open_at_last_page = false;
        self.request_section(Some(self.section_index - 1), self.apply_processing, cx);
    }

    fn go_next_section(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.section_index + 1 >= self.total_sections {
            return;
        }
        self.pending_open_at_last_page = false;
        self.request_section(Some(self.section_index + 1), self.apply_processing, cx);
    }

    fn compute_reflow_metrics(
        &self,
        effective_css: &CustomCssOverrides,
        publisher_sans: bool,
        cx: &App,
    ) -> ReflowMetrics {
        let config = if self.apply_processing {
            &self.typography
        } else {
            &TypographyConfig::default()
        };

        let (screen_w, screen_h, base_pad_x, base_font_px) = match self.viewport {
            PreviewViewport::Paperwhite => (408.0f32, 544.0f32, 28.0f32, 13.8f32),
            PreviewViewport::Scribe => (432.0f32, 576.0f32, 32.0f32, 13.4f32),
            PreviewViewport::Basic => (368.0f32, 496.0f32, 24.0f32, 13.2f32),
        };

        let body_family: SharedString = if self.apply_processing {
            match config.preset {
                ReadingPreset::Modern | ReadingPreset::Accessible => cx.theme().font_family.clone(),
                ReadingPreset::Publisher => {
                    if publisher_sans {
                        cx.theme().font_family.clone()
                    } else {
                        preview_serif_family()
                    }
                }
                ReadingPreset::Novel | ReadingPreset::Compact | ReadingPreset::Technical => {
                    preview_serif_family()
                }
            }
        } else if publisher_sans {
            cx.theme().font_family.clone()
        } else {
            preview_serif_family()
        };
        let mono_family = cx.theme().mono_font_family.clone();

        let font_scale = self
            .font_scale_pct
            .clamp(MIN_FONT_SCALE_PCT, MAX_FONT_SCALE_PCT) as f32
            / 100.0;
        let compact_mult = if self.apply_processing && config.preset == ReadingPreset::Compact {
            0.92f32
        } else {
            1.0f32
        };
        let css_font_mult = effective_css.font_size_mult.unwrap_or(1.0);
        let body_px = (base_font_px * font_scale * compact_mult * css_font_mult).clamp(10.0, 22.0);
        let em_px = body_px;

        let ml_extra = effective_css
            .margin_left
            .map_or(0.0, |l| l.to_px(em_px, screen_w))
            .clamp(-base_pad_x * 0.5, screen_w * 0.20);
        let mr_extra = effective_css
            .margin_right
            .map_or(0.0, |l| l.to_px(em_px, screen_w))
            .clamp(-base_pad_x * 0.5, screen_w * 0.20);
        let pad_left = (base_pad_x + ml_extra).clamp(12.0, screen_w * 0.30);
        let pad_right = (base_pad_x + mr_extra).clamp(12.0, screen_w * 0.30);
        let content_w = (screen_w - pad_left - pad_right).max(160.0);

        let line_height_ratio = effective_css.line_height.unwrap_or_else(|| {
            config
                .effective_line_height_pct()
                .map_or(1.45, |pct| pct as f32 / 100.0)
        });
        let line_step_px = (body_px * line_height_ratio).max(body_px * 1.18);

        let para_gap_px = if let Some(len) = effective_css.margin_bottom {
            len.to_px(em_px, content_w).clamp(0.0, em_px * 2.2)
        } else {
            let eff_ps = if !self.apply_processing
                || config.is_noop()
                || (config.preset == ReadingPreset::Publisher && config.paragraph_spacing_pct == 0)
            {
                30u16
            } else {
                config.effective_paragraph_spacing_pct()
            };
            (eff_ps as f32 / 100.0) * em_px
        };

        let indent_px = if let Some(len) = effective_css.text_indent {
            len.to_px(em_px, content_w).clamp(0.0, content_w * 0.26)
        } else {
            let eff_pi = if !self.apply_processing
                || config.is_noop()
                || (config.preset == ReadingPreset::Publisher && config.paragraph_indent_pct == 0)
            {
                100u16
            } else {
                config.effective_paragraph_indent_pct()
            };
            ((eff_pi as f32 / 100.0) * em_px).clamp(0.0, content_w * 0.26)
        };

        let text_align = effective_css
            .text_align
            .unwrap_or(match config.justify_text {
                Some(true) | None => LiveTextAlign::Justify,
                Some(false) => LiveTextAlign::Left,
            });

        let tracking_em = effective_css
            .letter_spacing_em
            .unwrap_or(config.effective_letter_spacing_milli_em() as f32 / 1000.0);
        let tracking_px = (tracking_em * em_px).clamp(0.0, 2.5);

        let code_scale_mult = config.effective_code_scale_pct() as f32 / 100.0;
        let css_code_mult = effective_css.code_font_size_mult.unwrap_or(1.0);
        let code_px = (body_px * code_scale_mult * css_code_mult * 0.86).clamp(9.0, 17.0);
        let code_lh = (code_px * 1.38).max(12.0);

        let header_h = 26.0f32;
        let footer_h = 24.0f32;
        let body_avail_h = (screen_h - header_h - footer_h - 14.0).max(160.0);

        ReflowMetrics {
            screen_w,
            screen_h,
            pad_left,
            pad_right,
            content_w,
            body_px,
            line_step_px,
            para_gap_px,
            indent_px,
            text_align,
            tracking_px,
            code_px,
            code_lh,
            header_h,
            footer_h,
            body_avail_h,
            body_family,
            mono_family,
        }
    }

    fn ensure_paginated(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(output) = self.loaded_output.as_ref() else {
            return;
        };
        let BookPreviewContent::Reflow {
            chapter_title,
            blocks,
            effective_css,
            publisher_sans,
            applied_drop_caps,
        } = &output.content
        else {
            return;
        };

        let mut css_hasher = std::collections::hash_map::DefaultHasher::new();
        format!("{effective_css:?}").hash(&mut css_hasher);
        let key = PaginationKey {
            request_gen: self.request_gen,
            section_index: output.section_index,
            viewport: self.viewport,
            font_scale_pct: self.font_scale_pct,
            apply_processing: self.apply_processing,
            typography_fp: if self.apply_processing {
                self.typography.fingerprint()
            } else {
                String::new()
            },
            css_hash: css_hasher.finish(),
        };

        if self.paginated_key.as_ref() != Some(&key) {
            let metrics = self.compute_reflow_metrics(effective_css, *publisher_sans, cx);
            let pages = paginate_chapter_blocks(
                chapter_title,
                blocks,
                effective_css,
                self.apply_processing && *applied_drop_caps,
                if self.apply_processing {
                    self.typography.preset
                } else {
                    ReadingPreset::Publisher
                },
                &metrics,
                window,
            );
            self.paginated_pages = pages;
            self.paginated_key = Some(key);
            if self.pending_open_at_last_page {
                self.pending_open_at_last_page = false;
                self.page_in_section = self.paginated_pages.len().saturating_sub(1);
            } else {
                self.page_in_section = self
                    .page_in_section
                    .min(self.paginated_pages.len().saturating_sub(1));
            }
            self.decoded_inline_key = None;
        }

        // Lazily decode ONLY inline images that appear on the currently visible page!
        self.ensure_inline_images_for_current_page(cx);
    }

    fn ensure_inline_images_for_current_page(&mut self, cx: &mut Context<Self>) {
        let page_key = (self.section_index, self.page_in_section, self.request_gen);
        if self.decoded_inline_key == Some(page_key) {
            return;
        }
        self.decoded_inline_key = Some(page_key);

        let needed_indices: Vec<usize> = self
            .paginated_pages
            .get(self.page_in_section)
            .map(|page| {
                page.items
                    .iter()
                    .filter_map(|item| match item {
                        PageItem::Image { block_idx, .. } => Some(*block_idx),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();

        // Drop textures not on the current page so GPU memory stays minimal
        let stale_keys: Vec<usize> = self
            .inline_images
            .keys()
            .copied()
            .filter(|k| !needed_indices.contains(k))
            .collect();
        for k in stale_keys {
            if let Some(img) = self.inline_images.remove(&k) {
                cx.drop_image(img, None);
            }
        }

        let Some(BookPreviewContent::Reflow { blocks, .. }) =
            self.loaded_output.as_ref().map(|o| &o.content)
        else {
            return;
        };

        let to_decode: Vec<(usize, Vec<u8>)> = needed_indices
            .into_iter()
            .filter(|idx| !self.inline_images.contains_key(idx))
            .filter_map(|idx| match blocks.get(idx) {
                Some(BookPreviewBlock::Image { jpeg_bytes, .. }) => Some((idx, jpeg_bytes.clone())),
                _ => None,
            })
            .collect();

        if to_decode.is_empty() {
            return;
        }

        self.decode_gen = self.decode_gen.wrapping_add(1);
        let generation = self.decode_gen;
        cx.spawn(async move |this, cx| {
            let decoded: Vec<(usize, Option<Arc<RenderImage>>)> = cx
                .background_executor()
                .spawn(async move {
                    to_decode
                        .into_iter()
                        .map(|(idx, bytes)| (idx, decode_render_image_from_bytes(&bytes)))
                        .collect()
                })
                .await;
            let _ = this.update(cx, |win, cx| {
                if win.decode_gen != generation {
                    for (_, img) in decoded {
                        if let Some(img) = img {
                            cx.drop_image(img, None);
                        }
                    }
                    return;
                }
                for (idx, img) in decoded {
                    if let Some(img) = img
                        && let Some(prev) = win.inline_images.insert(idx, img)
                    {
                        cx.drop_image(prev, None);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_nav_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.theme().colors;
        let loading = self.loading;
        let apply_processing = self.apply_processing;
        let section_index = self.section_index;
        let total_sections = self.total_sections.max(1);
        let pages_in_section = self.paginated_pages.len().max(1);
        let is_reflow = matches!(
            self.loaded_output.as_ref().map(|o| &o.content),
            Some(BookPreviewContent::Reflow { .. })
        );

        let prev_disabled = loading || (self.page_in_section == 0 && section_index == 0);
        let next_disabled = loading
            || ((if is_reflow {
                self.page_in_section + 1 >= pages_in_section
            } else {
                true
            }) && section_index + 1 >= total_sections);

        let indicator_label = match self.loaded_output.as_ref().map(|o| &o.content) {
            Some(BookPreviewContent::RasterPage { caption, .. }) => caption.clone(),
            Some(BookPreviewContent::Reflow { .. }) => {
                let p = self.page_in_section + 1;
                if total_sections > 1 {
                    let cover_offset =
                        usize::from(self.sections.first().is_some_and(|s| s.is_cover));
                    let ch_num = section_index.saturating_sub(cover_offset) + 1;
                    let ch_total = total_sections.saturating_sub(cover_offset).max(1);
                    format!("Page {p} of {pages_in_section} · Ch. {ch_num}/{ch_total}")
                } else {
                    format!("Page {p} of {pages_in_section}")
                }
            }
            None => "Loading…".to_owned(),
        };

        div()
            .px_5()
            .py_2p5()
            .flex_shrink_0()
            .border_b_1()
            .border_color(colors.border)
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("book-preview-prev")
                            .outline()
                            .small()
                            .icon(I::ChevronLeft)
                            .label("Prev")
                            .disabled(prev_disabled)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.go_prev_page(cx);
                            })),
                    )
                    .child(
                        div()
                            .px_2p5()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child(indicator_label),
                    )
                    .child(
                        Button::new("book-preview-next")
                            .outline()
                            .small()
                            .icon(I::ChevronRight)
                            .label("Next")
                            .disabled(next_disabled)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.go_next_page(cx);
                            })),
                    )
                    .when(self.sections.len() > 1, |row| {
                        row.child(
                            div().ml_2().w(px(210.)).child(
                                Select::new(&self.chapter_select)
                                    .placeholder("Jump to chapter…")
                                    .search_placeholder("Search chapters…")
                                    .menu_width(px(280.))
                                    .accessibility_label("Chapter"),
                            ),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child("Processed"),
                    )
                    .child(
                        Switch::new("book-preview-processing")
                            .small()
                            .checked(apply_processing)
                            .color(colors.primary)
                            .accessibility_label("Apply book conversion processing")
                            .on_change(cx.listener(|this, _, _, cx| {
                                let next = !this.apply_processing;
                                this.pending_open_at_last_page = false;
                                this.request_section(Some(this.section_index), next, cx);
                            })),
                    ),
            )
    }

    fn render_tools_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.theme().colors;
        let editable = self.editable;
        let is_pdf = self.is_pdf;
        let pdf_mode = self.pdf_mode;
        let is_print_replica = self
            .loaded_output
            .as_ref()
            .is_some_and(|o| o.is_pdf_print_replica || o.is_fixed_layout)
            || (is_pdf && pdf_mode == PdfMode::PrintReplica);
        let is_reflow = matches!(
            self.loaded_output.as_ref().map(|o| &o.content),
            Some(BookPreviewContent::Reflow { .. })
        );
        let viewport = self.viewport;
        let preview_theme = self.preview_theme;
        let font_scale_pct = self.font_scale_pct;

        let viewport_pills: Vec<_> = PreviewViewport::all()
            .iter()
            .copied()
            .map(|vp| {
                let selected = viewport == vp;
                div()
                    .id(SharedString::from(format!(
                        "book-preview-vp-{}",
                        vp.label()
                    )))
                    .h(px(22.))
                    .px_2()
                    .rounded(px(5.))
                    .flex()
                    .items_center()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .when(selected, |el| {
                        el.bg(colors.background).text_color(colors.foreground)
                    })
                    .when(!selected, |el| {
                        el.text_color(colors.muted_foreground)
                            .hover(move |s| s.text_color(colors.foreground))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.viewport != vp {
                            this.viewport = vp;
                            cx.notify();
                        }
                    }))
                    .child(vp.label())
            })
            .collect();

        let theme_pills: Vec<_> = PreviewTheme::all()
            .iter()
            .copied()
            .map(|th| {
                let selected = preview_theme == th;
                let short = match th {
                    PreviewTheme::EInkLight => "Light",
                    PreviewTheme::EInkWarm => "Warm",
                    PreviewTheme::EInkDark => "Dark",
                };
                div()
                    .id(SharedString::from(format!("book-preview-theme-{short}")))
                    .h(px(22.))
                    .px_2()
                    .rounded(px(5.))
                    .flex()
                    .items_center()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .when(selected, |el| {
                        el.bg(colors.background).text_color(colors.foreground)
                    })
                    .when(!selected, |el| {
                        el.text_color(colors.muted_foreground)
                            .hover(move |s| s.text_color(colors.foreground))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.preview_theme != th {
                            this.preview_theme = th;
                            cx.notify();
                        }
                    }))
                    .child(short)
            })
            .collect();

        let pdf_mode_pills: Vec<_> = [
            ("Print Replica", PdfMode::PrintReplica),
            ("Reflow", PdfMode::Reflow),
        ]
        .into_iter()
        .map(|(label, mode)| {
            let selected = pdf_mode == mode;
            div()
                .id(SharedString::from(format!("book-preview-pdf-{label}")))
                .h(px(22.))
                .px_2()
                .rounded(px(5.))
                .flex()
                .items_center()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .when(editable, |el| el.cursor_pointer())
                .when(!editable, |el| el.opacity(0.6))
                .when(selected, |el| {
                    el.bg(colors.background).text_color(colors.foreground)
                })
                .when(!selected, |el| {
                    el.text_color(colors.muted_foreground).when(editable, |h| {
                        h.hover(move |s| s.text_color(colors.foreground))
                    })
                })
                .when(editable, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        if this.pdf_mode == mode {
                            return;
                        }
                        let book_id = this.book_id.clone();
                        let _ = this.parent.update(cx, |app, cx| {
                            app.set_book_pdf_mode(&book_id, Some(mode), cx);
                        });
                    }))
                })
                .child(label)
        })
        .collect();

        div()
            .px_5()
            .py_2()
            .flex_shrink_0()
            .bg(colors.secondary)
            .border_b_1()
            .border_color(colors.border)
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .when(is_pdf, |row| {
                        row.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(colors.muted_foreground)
                                        .child("PDF"),
                                )
                                .child(SegmentedGroup::new(pdf_mode_pills)),
                        )
                    })
                    .when(!is_print_replica, |row| {
                        let edit_preset_id = self.active_preset_id.clone();
                        let book_id_for_preset = self.book_id.clone();
                        row.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div().w(px(178.)).child(
                                        Select::new(&self.preset_select)
                                            .menu_width(px(240.))
                                            .disabled(!editable)
                                            .accessibility_label("Reading preset"),
                                    ),
                                )
                                .when(editable, |g| {
                                    g.child(
                                        Button::new("book-preview-edit-preset")
                                            .outline()
                                            .small()
                                            .icon(I::SlidersHorizontal)
                                            .tooltip(if edit_preset_id.is_some() {
                                                "Edit active reading preset"
                                            } else {
                                                "Create a reading preset for this book"
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let bid = book_id_for_preset.clone();
                                                let _ = this.parent.update(cx, |app, cx| {
                                                    app.open_live_typography_preview_for_book(
                                                        &bid, cx,
                                                    );
                                                });
                                            })),
                                    )
                                }),
                        )
                    })
                    .child(SegmentedGroup::new(viewport_pills)),
            )
            .when(is_reflow, |bar| {
                bar.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .child(SegmentedGroup::new(theme_pills))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    Button::new("book-preview-font-dec")
                                        .outline()
                                        .small()
                                        .icon(I::Minus)
                                        .tooltip("Smaller text (-10%)")
                                        .disabled(font_scale_pct <= MIN_FONT_SCALE_PCT)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.font_scale_pct = this
                                                .font_scale_pct
                                                .saturating_sub(FONT_SCALE_STEP)
                                                .max(MIN_FONT_SCALE_PCT);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("book-preview-font-reset")
                                        .ghost()
                                        .small()
                                        .compact()
                                        .min_w(px(42.))
                                        .label(format!("{font_scale_pct}%"))
                                        .tooltip("Reset text size to 100%")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.font_scale_pct = DEFAULT_FONT_SCALE_PCT;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("book-preview-font-inc")
                                        .outline()
                                        .small()
                                        .icon(I::Plus)
                                        .tooltip("Larger text (+10%)")
                                        .disabled(font_scale_pct >= MAX_FONT_SCALE_PCT)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.font_scale_pct = this
                                                .font_scale_pct
                                                .saturating_add(FONT_SCALE_STEP)
                                                .min(MAX_FONT_SCALE_PCT);
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
    }

    fn render_device_screen(&self, cx: &Context<Self>) -> AnyElement {
        let Some(output) = self.loaded_output.as_ref() else {
            return div()
                .w(px(408.))
                .h(px(544.))
                .bg(rgb_to_hsla(
                    LivePalette::from_theme(self.preview_theme).paper,
                ))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb_to_hsla(
                            LivePalette::from_theme(self.preview_theme).muted,
                        ))
                        .child("Opening book…"),
                )
                .into_any_element();
        };

        match &output.content {
            BookPreviewContent::RasterPage {
                caption, is_cover, ..
            } => {
                let (screen_w, screen_h) = match self.viewport {
                    PreviewViewport::Paperwhite => (408.0f32, 544.0f32),
                    PreviewViewport::Scribe => (432.0f32, 576.0f32),
                    PreviewViewport::Basic => (368.0f32, 496.0f32),
                };
                let bg_paper = if *is_cover {
                    rgb(0x141517).into()
                } else {
                    rgb_to_hsla(LivePalette::from_theme(PreviewTheme::EInkLight).paper)
                };
                div()
                    .w(px(screen_w))
                    .h(px(screen_h))
                    .bg(bg_paper)
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when_some(self.raster_image.clone(), |el, image| {
                        el.child(img(image).size_full().object_fit(ObjectFit::Contain))
                    })
                    .when(self.raster_image.is_none(), |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x9A9D9E))
                                .child(format!("Rendering {caption}…")),
                        )
                    })
                    .into_any_element()
            }
            BookPreviewContent::Reflow {
                chapter_title,
                effective_css,
                publisher_sans,
                ..
            } => self.render_reflow_screen(
                &output.book_title,
                chapter_title,
                effective_css,
                *publisher_sans,
                cx,
            ),
        }
    }

    fn render_reflow_screen(
        &self,
        book_title: &str,
        chapter_title: &str,
        effective_css: &CustomCssOverrides,
        publisher_sans: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let metrics = self.compute_reflow_metrics(effective_css, publisher_sans, cx);
        let mut palette = LivePalette::from_theme(self.preview_theme);
        if let Some(bg) = effective_css.body_bg {
            palette.paper = bg;
        }
        if let Some(c) = effective_css.body_color {
            palette.ink = c;
            palette.heading_ink = c;
            palette.code_ink = c;
        }
        if let Some(c) = effective_css.para_color {
            palette.ink = c;
        }
        if effective_css.body_bg.is_some() || effective_css.body_color.is_some() {
            palette.muted = mix_rgb(palette.ink, palette.paper, 0.56);
            palette.border = mix_rgb(palette.ink, palette.paper, 0.18);
            if effective_css.body_bg.is_some() {
                palette.code_bg = mix_rgb(palette.ink, palette.paper, 0.06);
            }
        }
        if let Some(c) = effective_css.heading_color {
            palette.heading_ink = c;
        }
        if let Some(c) = effective_css.para_bg {
            palette.para_bg = Some(c);
        }
        if let Some(c) = effective_css.code_bg {
            palette.code_bg = c;
        }
        if let Some(c) = effective_css.code_color {
            palette.code_ink = c;
        }

        let paper_color = rgb_to_hsla(palette.paper);
        let ink_color = rgb_to_hsla(palette.ink);
        let muted_color = rgb_to_hsla(palette.muted);
        let code_bg_color = rgb_to_hsla(palette.code_bg);
        let border_color = rgb_to_hsla(palette.border);
        let heading_color = rgb_to_hsla(palette.heading_ink);
        let code_ink_color = rgb_to_hsla(palette.code_ink);
        let chrome_rule_color = rgb_to_hsla(mix_rgb(palette.border, palette.paper, 0.65));

        let page = self
            .paginated_pages
            .get(self.page_in_section)
            .cloned()
            .unwrap_or_default();
        let total_pages_in_sec = self.paginated_pages.len().max(1);

        let mut body_children: Vec<AnyElement> = Vec::with_capacity(page.items.len());
        let is_technical =
            self.apply_processing && self.typography.preset == ReadingPreset::Technical;

        for item in &page.items {
            match item {
                PageItem::Heading {
                    lines,
                    font_px,
                    line_h,
                    align,
                    show_rule,
                    ..
                } => {
                    let mut col = div().w_full().flex().flex_col();
                    for text in lines {
                        col = col.child(
                            div()
                                .w_full()
                                .font_family(metrics.body_family.clone())
                                .text_size(px(*font_px))
                                .line_height(px(*line_h))
                                .font_weight(FontWeight::BOLD)
                                .text_color(heading_color)
                                .when(*align == LiveTextAlign::Center, |el| el.text_center())
                                .when(*align == LiveTextAlign::Right, |el| el.text_right())
                                .child(text.clone()),
                        );
                    }
                    if *show_rule {
                        col = col.child(
                            div()
                                .w_full()
                                .mt(px(4.))
                                .mb(px(8.))
                                .flex()
                                .when(*align == LiveTextAlign::Center, |el| el.justify_center())
                                .when(*align == LiveTextAlign::Right, |el| el.justify_end())
                                .child(div().w(px(36.)).h(px(1.)).bg(border_color)),
                        );
                    } else {
                        col = col.mb(px(6.));
                    }
                    body_children.push(col.into_any_element());
                }
                PageItem::DropCapLead {
                    drop_char,
                    drop_w,
                    drop_h,
                    top_lines,
                    narrow_w,
                    align,
                    ..
                } => {
                    let dc_bg = rgb_to_hsla(mix_rgb(palette.code_bg, palette.paper, 0.55));
                    let dc_font_px = (*drop_h * 0.78).clamp(24.0, 52.0);
                    let row = div()
                        .w_full()
                        .flex()
                        .items_start()
                        .gap(px(8.))
                        .child(
                            div()
                                .w(px(*drop_w))
                                .h(px(*drop_h))
                                .flex_shrink_0()
                                .rounded(px(3.))
                                .border_1()
                                .border_color(border_color)
                                .bg(dc_bg)
                                .flex()
                                .items_center()
                                .justify_center()
                                .font_family(metrics.body_family.clone())
                                .font_weight(FontWeight::BOLD)
                                .text_size(px(dc_font_px))
                                .line_height(px(*drop_h))
                                .text_color(ink_color)
                                .child(drop_char.to_uppercase().to_string()),
                        )
                        .child(div().flex_1().min_w_0().flex().flex_col().children(
                            top_lines.iter().map(|line| {
                                render_styled_line(
                                    line,
                                    *narrow_w,
                                    0.0,
                                    *align,
                                    &metrics,
                                    ink_color,
                                    code_ink_color,
                                    code_bg_color,
                                )
                            }),
                        ));
                    body_children.push(row.into_any_element());
                }
                PageItem::BodyLine {
                    line,
                    avail_w,
                    indent_px,
                    align,
                    is_para_end,
                    para_gap_px,
                    ..
                } => {
                    let mut el = div()
                        .w_full()
                        .when_some(palette.para_bg, |d, bg| d.bg(rgb_to_hsla(bg)))
                        .when(*is_para_end && *para_gap_px > 0.5, |d| {
                            d.mb(px(*para_gap_px))
                        })
                        .child(render_styled_line(
                            line,
                            *avail_w,
                            *indent_px,
                            *align,
                            &metrics,
                            ink_color,
                            code_ink_color,
                            code_bg_color,
                        ));
                    let _ = &mut el;
                    body_children.push(el.into_any_element());
                }
                PageItem::BlockquoteLine {
                    text,
                    is_first,
                    is_last,
                    ..
                } => {
                    body_children.push(
                        div()
                            .w_full()
                            .pl(px(12.))
                            .border_l_2()
                            .border_color(border_color)
                            .when(*is_first, |d| d.mt(px(4.)))
                            .when(*is_last, |d| d.mb(px(8.)))
                            .font_family(metrics.body_family.clone())
                            .italic()
                            .text_size(px(metrics.body_px * 0.95))
                            .line_height(px(metrics.line_step_px))
                            .text_color(muted_color)
                            .child(text.clone())
                            .into_any_element(),
                    );
                }
                PageItem::CodeBlock {
                    lines,
                    code_px,
                    code_lh,
                    ..
                } => {
                    body_children.push(
                        div()
                            .w_full()
                            .my(px(5.))
                            .px(px(10.))
                            .py(px(7.))
                            .rounded(px(4.))
                            .bg(code_bg_color)
                            .when(is_technical, |el| el.border_1().border_color(border_color))
                            .flex()
                            .flex_col()
                            .children(lines.iter().map(|line| {
                                div()
                                    .w_full()
                                    .font_family(metrics.mono_family.clone())
                                    .text_size(px(*code_px))
                                    .line_height(px(*code_lh))
                                    .text_color(code_ink_color)
                                    .truncate()
                                    .child(line.clone())
                            }))
                            .into_any_element(),
                    );
                }
                PageItem::ListItemLine { marker, line, .. } => {
                    let indent = 18.0f32;
                    body_children.push(
                        div()
                            .w_full()
                            .flex()
                            .items_start()
                            .child(
                                div()
                                    .w(px(indent))
                                    .flex_shrink_0()
                                    .font_family(metrics.body_family.clone())
                                    .text_size(px(metrics.body_px))
                                    .line_height(px(metrics.line_step_px))
                                    .text_color(muted_color)
                                    .child(marker.clone().unwrap_or_default()),
                            )
                            .child(render_styled_line(
                                line,
                                (metrics.content_w - indent).max(80.0),
                                0.0,
                                LiveTextAlign::Left,
                                &metrics,
                                ink_color,
                                code_ink_color,
                                code_bg_color,
                            ))
                            .into_any_element(),
                    );
                }
                PageItem::HorizontalRule { .. } => {
                    body_children.push(
                        div()
                            .w_full()
                            .my(px(8.))
                            .flex()
                            .justify_center()
                            .child(div().w(px(80.)).h(px(1.)).bg(border_color))
                            .into_any_element(),
                    );
                }
                PageItem::Image {
                    block_idx,
                    render_w,
                    render_h,
                    alt,
                    ..
                } => {
                    let img_opt = self.inline_images.get(block_idx).cloned();
                    body_children.push(
                        div()
                            .w_full()
                            .my(px(6.))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .w(px(*render_w))
                                    .h(px(*render_h))
                                    .rounded(px(2.))
                                    .overflow_hidden()
                                    .bg(code_bg_color)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when_some(img_opt, |el, image| {
                                        el.child(
                                            img(image).size_full().object_fit(ObjectFit::Contain),
                                        )
                                    })
                                    .when(!self.inline_images.contains_key(block_idx), |el| {
                                        el.child(
                                            div()
                                                .text_size(px(10.))
                                                .text_color(muted_color)
                                                .child("Loading illustration…"),
                                        )
                                    }),
                            )
                            .when(!alt.is_empty(), |col| {
                                col.child(
                                    div()
                                        .max_w(px(*render_w))
                                        .text_size(px(10.))
                                        .text_color(muted_color)
                                        .text_center()
                                        .truncate()
                                        .child(alt.clone()),
                                )
                            })
                            .into_any_element(),
                    );
                }
                PageItem::Table { rows, .. } => {
                    body_children.push(
                        div()
                            .w_full()
                            .my(px(6.))
                            .rounded(px(3.))
                            .border_1()
                            .border_color(border_color)
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .children(rows.iter().enumerate().map(|(r_ix, row)| {
                                div()
                                    .w_full()
                                    .when(r_ix > 0, |d| d.border_t_1().border_color(border_color))
                                    .when(r_ix == 0, |d| d.bg(code_bg_color))
                                    .flex()
                                    .children(row.iter().enumerate().map(|(c_ix, cell)| {
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .px_2()
                                            .py_1()
                                            .when(c_ix > 0, |d| {
                                                d.border_l_1().border_color(border_color)
                                            })
                                            .font_family(metrics.body_family.clone())
                                            .text_size(px((metrics.body_px * 0.82).max(9.5)))
                                            .when(r_ix == 0, |d| {
                                                d.font_weight(FontWeight::SEMIBOLD)
                                            })
                                            .text_color(ink_color)
                                            .truncate()
                                            .child(cell.clone())
                                    }))
                            }))
                            .into_any_element(),
                    );
                }
            }
        }

        if body_children.is_empty() {
            body_children.push(
                div()
                    .w_full()
                    .py_8()
                    .flex()
                    .justify_center()
                    .font_family(metrics.body_family.clone())
                    .text_size(px(12.))
                    .text_color(muted_color)
                    .child("This section has no visible text.")
                    .into_any_element(),
            );
        }

        let header_right = if chapter_title.trim().is_empty()
            || chapter_title.trim().eq_ignore_ascii_case(book_title.trim())
        {
            String::new()
        } else {
            chapter_title.trim().to_owned()
        };

        let footer_left = format!("Page {} of {total_pages_in_sec}", self.page_in_section + 1);
        let pct = if self.total_sections > 0 {
            let sec_frac =
                (self.page_in_section as f32 + 1.0) / (total_pages_in_sec as f32).max(1.0);
            (((self.section_index as f32 + sec_frac) / self.total_sections as f32) * 100.0)
                .round()
                .clamp(1.0, 100.0) as u32
        } else {
            100
        };

        div()
            .w(px(metrics.screen_w))
            .h(px(metrics.screen_h))
            .bg(paper_color)
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                // Running Kindle header
                div()
                    .h(px(metrics.header_h))
                    .w_full()
                    .flex_shrink_0()
                    .pl(px(metrics.pad_left))
                    .pr(px(metrics.pad_right))
                    .border_b_1()
                    .border_color(chrome_rule_color)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(metrics.body_family.clone())
                            .text_size(px(10.0))
                            .text_color(muted_color)
                            .truncate()
                            .child(book_title.to_owned()),
                    )
                    .when(!header_right.is_empty(), |row| {
                        row.child(
                            div()
                                .max_w(px(metrics.content_w * 0.45))
                                .font_family(metrics.body_family.clone())
                                .text_size(px(10.0))
                                .text_color(muted_color)
                                .truncate()
                                .child(header_right),
                        )
                    }),
            )
            .child(
                // Paginated page body
                div()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .pt(px(10.))
                    .pl(px(metrics.pad_left))
                    .pr(px(metrics.pad_right))
                    .flex()
                    .flex_col()
                    .children(body_children),
            )
            .child(
                // Running Kindle footer
                div()
                    .h(px(metrics.footer_h))
                    .w_full()
                    .flex_shrink_0()
                    .pl(px(metrics.pad_left))
                    .pr(px(metrics.pad_right))
                    .border_t_1()
                    .border_color(chrome_rule_color)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_family(metrics.body_family.clone())
                            .text_size(px(10.0))
                            .text_color(muted_color)
                            .child(footer_left),
                    )
                    .child(
                        div()
                            .font_family(metrics.body_family)
                            .text_size(px(10.0))
                            .text_color(muted_color)
                            .child(format!("{pct}%")),
                    ),
            )
            .into_any_element()
    }

    fn wrap_in_hardware_bezel(&self, screen: AnyElement) -> AnyElement {
        let chassis_border = rgba(0xFFFFFF18);
        let wordmark_color = rgba(0xFFFFFF55);
        match self.viewport {
            PreviewViewport::Paperwhite => div()
                .rounded(px(20.))
                .border_1()
                .border_color(chassis_border)
                .bg(rgb(0x16181B))
                .shadow_lg()
                .pt(px(14.))
                .px(px(14.))
                .pb(px(0.))
                .flex()
                .flex_col()
                .items_center()
                .child(div().rounded(px(3.)).overflow_hidden().child(screen))
                .child(
                    div()
                        .h(px(30.))
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(wordmark_color)
                                .child("kindle"),
                        ),
                )
                .into_any_element(),
            PreviewViewport::Scribe => div()
                .rounded(px(18.))
                .border_1()
                .border_color(chassis_border)
                .bg(rgb(0x2B2F34))
                .shadow_lg()
                .p(px(12.))
                .pl(px(28.))
                .flex()
                .items_center()
                .child(div().rounded(px(3.)).overflow_hidden().child(screen))
                .into_any_element(),
            PreviewViewport::Basic => div()
                .rounded(px(18.))
                .border_1()
                .border_color(chassis_border)
                .bg(rgb(0x1D1F22))
                .shadow_lg()
                .pt(px(14.))
                .px(px(14.))
                .pb(px(0.))
                .flex()
                .flex_col()
                .items_center()
                .child(
                    div()
                        .p(px(2.))
                        .rounded(px(4.))
                        .bg(rgb(0x0D0E10))
                        .border_1()
                        .border_color(rgb(0x2B2D32))
                        .child(div().rounded(px(2.)).overflow_hidden().child(screen)),
                )
                .child(
                    div()
                        .h(px(28.))
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(wordmark_color)
                                .child("kindle"),
                        ),
                )
                .into_any_element(),
        }
    }
}

impl Render for BookPreviewWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_paginated(window, cx);

        let colors = cx.theme().colors;
        let loading = self.loading;
        let status_hint = self.status_hint.clone();
        let badges: Vec<String> = self
            .loaded_output
            .as_ref()
            .map(|o| o.processing_badges.clone())
            .unwrap_or_default();

        let screen = self.render_device_screen(cx);
        let framed = self.wrap_in_hardware_bezel(screen);

        div()
            .size_full()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .bg(colors.background)
            .text_color(colors.foreground)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let key = ev.keystroke.key.as_str();
                match key {
                    "escape" => {
                        this.clear_resources(cx);
                        this.notify_parent_closed(cx);
                        window.remove_window();
                    }
                    "left" => {
                        if ev.keystroke.modifiers.shift {
                            this.go_prev_section(cx);
                        } else {
                            this.go_prev_page(cx);
                        }
                    }
                    "right" => {
                        if ev.keystroke.modifiers.shift {
                            this.go_next_section(cx);
                        } else {
                            this.go_next_page(cx);
                        }
                    }
                    "space" => {
                        if ev.keystroke.modifiers.shift {
                            this.go_prev_page(cx);
                        } else {
                            this.go_next_page(cx);
                        }
                    }
                    _ => {}
                }
            }))
            .child(
                self.title_bar_view
                    .clone()
                    .cached(CachedWindowTitleBar::cache_style()),
            )
            .child(self.render_nav_bar(cx))
            .child(self.render_tools_bar(cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .bg(colors.muted)
                    .px_6()
                    .py_4()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(framed)
                    .when(!badges.is_empty() || status_hint.is_some(), |canvas| {
                        canvas.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_center()
                                .gap_2()
                                .children(badges.into_iter().map(|badge| {
                                    div()
                                        .px_2p5()
                                        .py_0p5()
                                        .rounded_full()
                                        .border_1()
                                        .border_color(colors.border)
                                        .bg(colors.background)
                                        .text_xs()
                                        .text_color(colors.muted_foreground)
                                        .child(badge)
                                }))
                                .when_some(status_hint, |row, hint| {
                                    row.child(
                                        div()
                                            .px_2p5()
                                            .py_0p5()
                                            .rounded_full()
                                            .border_1()
                                            .border_color(colors.ring)
                                            .bg(colors.background)
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(colors.foreground)
                                            .child(hint),
                                    )
                                }),
                        )
                    })
                    .when(loading, |canvas| {
                        canvas.child(
                            div()
                                .absolute()
                                .top_4()
                                .right_5()
                                .px_3()
                                .py_1p5()
                                .rounded_full()
                                .border_1()
                                .border_color(colors.border)
                                .bg(colors.background)
                                .shadow_sm()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(colors.muted_foreground)
                                .child("Loading section…"),
                        )
                    }),
            )
    }
}

// ============================================================================
// Per-Chapter Real-Font Pagination Helpers
// ============================================================================

fn font_for_word(word: &StyledWord, metrics: &ReflowMetrics) -> (Font, Pixels) {
    if word.code {
        (
            Font {
                family: metrics.mono_family.clone(),
                weight: if word.bold {
                    FontWeight::BOLD
                } else {
                    FontWeight::NORMAL
                },
                style: if word.italic {
                    FontStyle::Italic
                } else {
                    FontStyle::Normal
                },
                ..Default::default()
            },
            px(metrics.code_px),
        )
    } else {
        (
            Font {
                family: metrics.body_family.clone(),
                weight: if word.bold {
                    FontWeight::BOLD
                } else {
                    FontWeight::NORMAL
                },
                style: if word.italic {
                    FontStyle::Italic
                } else {
                    FontStyle::Normal
                },
                ..Default::default()
            },
            px(metrics.body_px),
        )
    }
}

fn spans_to_styled_words(spans: &[BookPreviewSpan]) -> Vec<StyledWord> {
    let mut words = Vec::new();
    for span in spans {
        for raw in span.text.split_whitespace() {
            words.push(StyledWord {
                text: raw.to_owned(),
                bold: span.bold,
                italic: span.italic,
                code: span.code,
                strike: span.strike,
                underline: span.underline,
            });
        }
    }
    words
}

fn wrap_styled_words(
    words: &[StyledWord],
    first_w: f32,
    body_w: f32,
    narrow_rows: usize,
    metrics: &ReflowMetrics,
    window: &Window,
) -> Vec<StyledLine> {
    let base_font = Font {
        family: metrics.body_family.clone(),
        weight: FontWeight::NORMAL,
        ..Default::default()
    };
    let space_w = (measure_text_px(" ", &base_font, px(metrics.body_px), window)
        + metrics.tracking_px.max(0.0))
    .max(2.5);

    let mut lines: Vec<Vec<StyledWord>> = Vec::new();
    let mut cur: Vec<StyledWord> = Vec::new();
    let mut cur_w = 0.0f32;

    let limit_for = |row: usize| if row < narrow_rows { first_w } else { body_w };

    for word in words {
        let (font, size_px) = font_for_word(word, metrics);
        let word_w =
            measure_tracked_word_px(&word.text, &font, size_px, metrics.tracking_px, window);
        let limit = limit_for(lines.len());
        if cur.is_empty() {
            cur.push(word.clone());
            cur_w = word_w;
        } else if cur_w + space_w + word_w <= limit + 0.5 {
            cur.push(word.clone());
            cur_w += space_w + word_w;
        } else {
            lines.push(std::mem::take(&mut cur));
            cur.push(word.clone());
            cur_w = word_w;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }

    let total = lines.len();
    lines
        .into_iter()
        .enumerate()
        .map(|(i, w)| StyledLine {
            words: w,
            is_last: i + 1 == total,
        })
        .collect()
}

fn wrap_plain_lines(
    text: &str,
    max_w: f32,
    font: &Font,
    font_size: Pixels,
    tracking_px: f32,
    window: &Window,
) -> Vec<String> {
    let space_w = (measure_text_px(" ", font, font_size, window) + tracking_px.max(0.0)).max(2.5);
    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0.0f32;
    for word in text.split_whitespace() {
        let ww = measure_tracked_word_px(word, font, font_size, tracking_px, window);
        if cur.is_empty() {
            cur.push_str(word);
            cur_w = ww;
        } else if cur_w + space_w + ww <= max_w + 0.5 {
            cur.push(' ');
            cur.push_str(word);
            cur_w += space_w + ww;
        } else {
            lines.push(std::mem::take(&mut cur));
            cur.push_str(word);
            cur_w = ww;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

fn strip_leading_drop_cap_from_spans(
    spans: &[BookPreviewSpan],
) -> Option<(char, Vec<BookPreviewSpan>)> {
    let mut out = Vec::with_capacity(spans.len());
    let mut extracted: Option<char> = None;
    for span in spans {
        if extracted.is_none() {
            let trimmed = span.text.trim_start();
            let (dc, rest) = split_drop_cap_char(trimmed);
            if let Some(ch) = dc {
                extracted = Some(ch);
                if !rest.is_empty() {
                    let mut next = span.clone();
                    next.text = rest.to_owned();
                    out.push(next);
                }
                continue;
            }
        }
        out.push(span.clone());
    }
    extracted.map(|ch| (ch, out))
}

fn paginate_chapter_blocks(
    chapter_title: &str,
    blocks: &[BookPreviewBlock],
    effective_css: &CustomCssOverrides,
    allow_drop_caps: bool,
    preset: ReadingPreset,
    metrics: &ReflowMetrics,
    window: &Window,
) -> Vec<PaginatedPage> {
    let mut all_items: Vec<PageItem> = Vec::new();

    let heading_font = Font {
        family: metrics.body_family.clone(),
        weight: FontWeight::BOLD,
        ..Default::default()
    };
    let italic_font = Font {
        family: metrics.body_family.clone(),
        style: FontStyle::Italic,
        ..Default::default()
    };

    let has_leading_heading = matches!(blocks.first(), Some(BookPreviewBlock::Heading { .. }));
    if !has_leading_heading && !chapter_title.trim().is_empty() {
        let font_px = (metrics.body_px * 1.32).clamp(15.0, 24.0);
        let line_h = font_px * 1.25;
        let align = effective_css.heading_align.unwrap_or(
            if matches!(
                preset,
                ReadingPreset::Publisher | ReadingPreset::Novel | ReadingPreset::Compact
            ) {
                LiveTextAlign::Center
            } else {
                LiveTextAlign::Left
            },
        );
        let lines = wrap_plain_lines(
            chapter_title.trim(),
            metrics.content_w,
            &heading_font,
            px(font_px),
            metrics.tracking_px * 0.4,
            window,
        );
        if !lines.is_empty() {
            let height_px = lines.len() as f32 * line_h + 13.0;
            all_items.push(PageItem::Heading {
                lines,
                font_px,
                line_h,
                align,
                show_rule: true,
                height_px,
            });
        }
    }

    let mut is_first_para = true;
    for (block_idx, block) in blocks.iter().enumerate() {
        match block {
            BookPreviewBlock::Heading { level, text, align } => {
                let scale = match level {
                    1 => 1.34,
                    2 => 1.20,
                    3 => 1.10,
                    _ => 1.04,
                };
                let font_px = (metrics.body_px * scale).clamp(13.0, 25.0);
                let line_h = font_px * 1.25;
                let resolved_align = align.or(effective_css.heading_align).unwrap_or(
                    if *level == 1
                        && matches!(
                            preset,
                            ReadingPreset::Publisher
                                | ReadingPreset::Novel
                                | ReadingPreset::Compact
                        )
                    {
                        LiveTextAlign::Center
                    } else {
                        LiveTextAlign::Left
                    },
                );
                let lines = wrap_plain_lines(
                    text,
                    metrics.content_w,
                    &heading_font,
                    px(font_px),
                    metrics.tracking_px * 0.4,
                    window,
                );
                if !lines.is_empty() {
                    let show_rule = *level == 1;
                    let height_px =
                        lines.len() as f32 * line_h + if show_rule { 13.0 } else { 8.0 };
                    all_items.push(PageItem::Heading {
                        lines,
                        font_px,
                        line_h,
                        align: resolved_align,
                        show_rule,
                        height_px,
                    });
                }
            }
            BookPreviewBlock::Paragraph {
                spans,
                align,
                is_chapter_lead,
            } => {
                let resolved_align = align.unwrap_or(metrics.text_align);
                let use_dc = allow_drop_caps && *is_chapter_lead;
                if use_dc && let Some((dc, rest_spans)) = strip_leading_drop_cap_from_spans(spans) {
                    let drop_lines = 3usize;
                    let drop_h = (drop_lines as f32 * metrics.line_step_px - 3.0).clamp(36.0, 72.0);
                    let drop_w = (drop_h * 0.86).clamp(32.0, metrics.content_w * 0.24);
                    let narrow_w = (metrics.content_w - drop_w - 8.0).max(80.0);
                    let words = spans_to_styled_words(&rest_spans);
                    let mut lines = wrap_styled_words(
                        &words,
                        narrow_w,
                        metrics.content_w,
                        drop_lines,
                        metrics,
                        window,
                    );
                    let top_count = lines.len().min(drop_lines);
                    let tail = lines.split_off(top_count);
                    let top_h = (top_count as f32 * metrics.line_step_px).max(drop_h + 2.0);
                    let tail_empty = tail.is_empty();
                    all_items.push(PageItem::DropCapLead {
                        drop_char: dc,
                        drop_w,
                        drop_h,
                        top_lines: lines,
                        narrow_w,
                        align: resolved_align,
                        height_px: top_h + if tail_empty { metrics.para_gap_px } else { 0.0 },
                    });
                    let tail_len = tail.len();
                    for (idx, line) in tail.into_iter().enumerate() {
                        let is_end = idx + 1 == tail_len;
                        all_items.push(PageItem::BodyLine {
                            line,
                            avail_w: metrics.content_w,
                            indent_px: 0.0,
                            align: resolved_align,
                            is_para_end: is_end,
                            para_gap_px: if is_end { metrics.para_gap_px } else { 0.0 },
                            height_px: metrics.line_step_px
                                + if is_end { metrics.para_gap_px } else { 0.0 },
                        });
                    }
                    is_first_para = false;
                    continue;
                }

                let first_indent = if !is_first_para
                    && matches!(resolved_align, LiveTextAlign::Left | LiveTextAlign::Justify)
                {
                    metrics.indent_px
                } else {
                    0.0
                };
                let words = spans_to_styled_words(spans);
                let lines = wrap_styled_words(
                    &words,
                    (metrics.content_w - first_indent).max(80.0),
                    metrics.content_w,
                    usize::from(first_indent > 0.5),
                    metrics,
                    window,
                );
                let total_lines = lines.len();
                for (idx, line) in lines.into_iter().enumerate() {
                    let is_end = idx + 1 == total_lines;
                    let ind = if idx == 0 { first_indent } else { 0.0 };
                    all_items.push(PageItem::BodyLine {
                        line,
                        avail_w: (metrics.content_w - ind).max(80.0),
                        indent_px: ind,
                        align: resolved_align,
                        is_para_end: is_end,
                        para_gap_px: if is_end { metrics.para_gap_px } else { 0.0 },
                        height_px: metrics.line_step_px
                            + if is_end { metrics.para_gap_px } else { 0.0 },
                    });
                }
                is_first_para = false;
            }
            BookPreviewBlock::Blockquote { text } => {
                let lines = wrap_plain_lines(
                    text,
                    (metrics.content_w - 16.0).max(80.0),
                    &italic_font,
                    px(metrics.body_px * 0.95),
                    metrics.tracking_px,
                    window,
                );
                let total = lines.len();
                for (i, line) in lines.into_iter().enumerate() {
                    let is_first = i == 0;
                    let is_last = i + 1 == total;
                    all_items.push(PageItem::BlockquoteLine {
                        text: line,
                        is_first,
                        is_last,
                        height_px: metrics.line_step_px
                            + if is_first { 4.0 } else { 0.0 }
                            + if is_last { 8.0 } else { 0.0 },
                    });
                }
            }
            BookPreviewBlock::CodeBlock { lines } => {
                // Split very long code blocks into <= 14-line chunks so they paginate smoothly
                for chunk in lines.chunks(14) {
                    let height_px = chunk.len() as f32 * metrics.code_lh + 24.0;
                    all_items.push(PageItem::CodeBlock {
                        lines: chunk.to_vec(),
                        code_px: metrics.code_px,
                        code_lh: metrics.code_lh,
                        height_px: height_px.min(metrics.body_avail_h),
                    });
                }
            }
            BookPreviewBlock::ListItem { marker, spans } => {
                let words = spans_to_styled_words(spans);
                let avail = (metrics.content_w - 18.0).max(80.0);
                let lines = wrap_styled_words(&words, avail, avail, 0, metrics, window);
                let total = lines.len();
                for (i, line) in lines.into_iter().enumerate() {
                    let is_end = i + 1 == total;
                    all_items.push(PageItem::ListItemLine {
                        marker: (i == 0).then(|| marker.clone()),
                        line,
                        height_px: metrics.line_step_px + if is_end { 3.0 } else { 0.0 },
                    });
                }
            }
            BookPreviewBlock::HorizontalRule => {
                all_items.push(PageItem::HorizontalRule { height_px: 18.0 });
            }
            BookPreviewBlock::Image {
                width, height, alt, ..
            } => {
                let nat_w = (*width).max(1) as f32;
                let nat_h = (*height).max(1) as f32;
                let max_w = metrics.content_w;
                let max_h = (metrics.body_avail_h * 0.62).max(120.0);
                let scale = (max_w / nat_w).min(max_h / nat_h).min(1.0);
                let render_w = (nat_w * scale).max(40.0);
                let render_h = (nat_h * scale).max(40.0);
                let caption_h = if alt.is_empty() { 0.0 } else { 18.0 };
                all_items.push(PageItem::Image {
                    block_idx,
                    render_w,
                    render_h,
                    alt: alt.clone(),
                    height_px: (render_h + caption_h + 14.0).min(metrics.body_avail_h),
                });
            }
            BookPreviewBlock::Table { rows } => {
                let row_h = (metrics.body_px * 1.45 + 8.0).max(22.0);
                for chunk in rows.chunks(10) {
                    let height_px = (chunk.len() as f32 * row_h + 14.0).min(metrics.body_avail_h);
                    all_items.push(PageItem::Table {
                        rows: chunk.to_vec(),
                        height_px,
                    });
                }
            }
        }
    }

    // Greedily pack PageItems into screen-sized pages with orphan-heading protection
    let mut pages: Vec<PaginatedPage> = Vec::new();
    let mut current: Vec<PageItem> = Vec::new();
    let mut used_h = 0.0f32;

    let item_count = all_items.len();
    for (idx, item) in all_items.into_iter().enumerate() {
        let item_h = item.height_px();
        let is_heading = matches!(item, PageItem::Heading { .. });
        let next_h = if is_heading && idx + 1 < item_count {
            metrics.line_step_px * 2.0
        } else {
            0.0
        };

        if !current.is_empty() && used_h + item_h + next_h > metrics.body_avail_h {
            pages.push(PaginatedPage {
                items: std::mem::take(&mut current),
            });
            used_h = 0.0;
        }
        used_h += item_h;
        current.push(item);
    }

    if !current.is_empty() || pages.is_empty() {
        pages.push(PaginatedPage { items: current });
    }
    pages
}

#[allow(clippy::too_many_arguments)]
fn render_styled_line(
    line: &StyledLine,
    avail_w: f32,
    pad_l: f32,
    align: LiveTextAlign,
    metrics: &ReflowMetrics,
    ink_color: Hsla,
    code_ink_color: Hsla,
    code_bg_color: Hsla,
) -> AnyElement {
    let justified = align == LiveTextAlign::Justify && !line.is_last && line.words.len() > 1;
    let mut row = div()
        .w(px(avail_w))
        .when(pad_l > 0.1, |el| el.ml(px(pad_l)))
        .h(px(metrics.line_step_px))
        .flex()
        .items_center()
        .overflow_hidden();

    let render_word = |w: &StyledWord| -> AnyElement {
        let family = if w.code {
            &metrics.mono_family
        } else {
            &metrics.body_family
        };
        let font_px = if w.code {
            metrics.code_px
        } else {
            metrics.body_px
        };
        let color = if w.code { code_ink_color } else { ink_color };

        let mut el = div()
            .flex_shrink_0()
            .font_family(family.clone())
            .text_size(px(font_px))
            .line_height(px(metrics.line_step_px))
            .text_color(color)
            .whitespace_nowrap()
            .when(w.bold, |d| d.font_weight(FontWeight::BOLD))
            .when(w.italic, |d| d.italic())
            .when(w.underline, |d| d.underline())
            .when(w.strike, |d| d.line_through())
            .when(w.code, |d| d.px(px(2.5)).rounded(px(2.)).bg(code_bg_color));

        if metrics.tracking_px > 0.08 && !w.code {
            el = el
                .flex()
                .items_baseline()
                .gap(px(metrics.tracking_px))
                .children(w.text.chars().map(|ch| div().child(ch.to_string())));
        } else {
            el = el.child(w.text.clone());
        }
        el.into_any_element()
    };

    if justified {
        row = row
            .justify_between()
            .children(line.words.iter().map(render_word));
    } else {
        let space_gap = (metrics.body_px * 0.27 + metrics.tracking_px).max(3.0);
        row = row
            .gap(px(space_gap))
            .when(align == LiveTextAlign::Center, |el| el.justify_center())
            .when(align == LiveTextAlign::Right, |el| el.justify_end())
            .children(line.words.iter().map(render_word));
    }
    row.into_any_element()
}
