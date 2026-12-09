mod actions;
mod metrics;
mod page_items;
mod pagination;
mod reflow_render;
mod select_items;
mod toolbar;
mod view;

use super::KindleThing;
use super::components::{CachedWindowTitleBar, decode_render_image_from_bytes};
use super::preview_window::shared;
use crate::{
    engine::{
        book_preview::{BookPreviewContent, BookPreviewOutput, BookPreviewSectionSummary},
        typography::{PreviewTheme, PreviewViewport, TypographyConfig},
    },
    settings::{KindleModel, PdfMode, SavedTypographyPreset},
};
use gpui_kit::{
    component::{
        IndexPath,
        select::{SearchableVec, SelectEvent, SelectState},
    },
    *,
};
use metrics::{PaginatedPage, PaginationKey};
use select_items::{
    ChapterSelectItem, PresetSelectItem, build_preset_select_items, viewport_for_kindle_model,
};
use std::{collections::HashMap, sync::Arc};

const DEFAULT_FONT_SCALE_PCT: u16 = 100;
const MIN_FONT_SCALE_PCT: u16 = 75;
const MAX_FONT_SCALE_PCT: u16 = 150;
const FONT_SCALE_STEP: u16 = 10;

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
    loaded_css_hash: u64,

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
        let initial_title = shared::format_preview_title(&init.book_title, "Book");
        let (title_bar_view, focus, appearance_sub) = shared::setup_preview_window_chrome(
            initial_title.clone(),
            |this: &mut Self, cx| {
                this.clear_resources(cx);
                this.notify_parent_closed(cx);
            },
            |this: &Self| &this.title_bar_view,
            window,
            cx,
        );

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

        let mut subscriptions = vec![appearance_sub];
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
            loaded_css_hash: 0,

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

    pub(super) fn notify_parent_closed(&self, cx: &mut Context<Self>) {
        let _ = self.parent.update(cx, |app, _| {
            app.on_book_preview_window_closed();
        });
    }

    pub fn begin_request(&mut self, cx: &mut Context<Self>) -> u64 {
        shared::begin_request(&mut self.request_gen, &mut self.loading, cx)
    }

    fn sync_window_title(&mut self, title: &str, window: &mut Window, cx: &mut Context<Self>) {
        shared::sync_window_title(
            &mut self.last_window_title,
            &self.title_bar_view,
            title,
            "Book",
            window,
            cx,
        );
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
        mut output: BookPreviewOutput,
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
        if sections_changed {
            self.sections = std::mem::take(&mut output.sections);
        }
        if sections_changed
            || self.chapter_select.read(cx).selected_value() != Some(&self.section_index)
        {
            self.sync_chapter_select(window, cx);
        }

        // Invalidate previous chapter's pagination & inline image textures
        self.paginated_key = None;
        self.paginated_pages.clear();
        self.clear_inline_images(cx);

        match &mut output.content {
            BookPreviewContent::RasterPage { jpeg_bytes, .. } => {
                self.page_in_section = 0;
                self.pending_open_at_last_page = false;
                self.loaded_css_hash = 0;
                let bytes = std::mem::take(jpeg_bytes);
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
            BookPreviewContent::Reflow { effective_css, .. } => {
                use std::hash::{Hash as _, Hasher as _};
                let mut css_hasher = std::collections::hash_map::DefaultHasher::new();
                format!("{effective_css:?}").hash(&mut css_hasher);
                self.loaded_css_hash = css_hasher.finish();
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
        if shared::apply_preview_error(
            &self.book_id,
            self.request_gen,
            &mut self.loading,
            &mut self.status_hint,
            book_id,
            request_id,
            message,
            cx,
        ) {
            self.pending_open_at_last_page = false;
        }
    }

    pub fn set_loading_failed(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            self.loading = false;
            cx.notify();
        }
    }
}
